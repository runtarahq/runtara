// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct lowering from Runtara DSL 4.0 [`LispWorkflow`] into
//! [`DirectWorkflowManifest`] + [`DirectRunPlan`] with zero DSL 3.9
//! (`ExecutionGraph` / `Step` / `MappingValue` / `ConditionExpression`) involvement.
//!
//! Because `LispWorkflow` is already a structured lexical expression tree, this
//! module lowers it in a single recursive pass directly into the integer-indexed
//! manifest tables and `DirectRunPlan` tree consumed by `direct_wasm/compile/*`:
//!
//! - All pure expressions and pure `let` bindings stay in `PureExprIr` (zero steps emitted).
//! - All conditions (`if`, `cond`, `case`, `while`, `catch`) emit `{"type": "pureExpr", ...}`
//!   using exact truthiness (`nil` and `false` only are falsy).
//! - Compound effectful `let` bindings use `DirectRunPlan::BindExpr` (`stdlib.bind-mapping`)
//!   to join branch values cleanly without DSL 3.9 `Switch`/`Filter`/`GroupBy`/`Edge` tables.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use runtara_dsl::agent_meta::{AgentCatalog, canonical_agent_id};
use runtara_dsl::lisp_steps::WORKFLOW_NAMESPACE_PREFIX;
use runtara_dsl::lisp_steps::kernel::{Await, Control, Effect, KExpr, Lit, expand, render};
use runtara_dsl::lisp_steps::model::{
    JournalKind, LispAiTool, LispChildVersion, LispCompactionStrategy, LispLogLevel,
};
use runtara_dsl::lisp_steps::settings::read_settings;
use runtara_dsl::{ErrorCategory, ErrorSeverity};
use runtara_lisp::ast::{
    CtxParam, DataParam, LetBinding, LetPattern, LispSchemaField, LispWorkflow, ParallelBinding,
    Parallelism, PathExpr,
};
use runtara_lisp::pure_expr::{PureExprIr, PureExprOp};
use serde_json::{Map, Value, json};

use crate::compile::TEMPLATE_MAJOR_VERSION;
use crate::workflow_features::{ChildWorkflowReference, WorkflowFeature, WorkflowFeatureSummary};

use super::child_workflows::DirectChildWorkflowDependencyMetadata;
use super::error::DirectCompileError;
use super::manifest::{
    DIRECT_WORKFLOW_MANIFEST_VERSION, DirectAgentManifest, DirectChildWorkflowGraphManifest,
    DirectConditionManifest, DirectDelayManifest, DirectErrorManifest, DirectGraphManifest,
    DirectLogManifest, DirectMappingManifest, DirectNestedGraphManifest, DirectSplitManifest,
    DirectStateMode, DirectStepManifest, DirectWhileManifest, DirectWorkflowManifest,
    agent_capability_child_run, agent_capability_rate_limited, agent_capability_workflow_agent,
    required_agent_inputs, sha256_hex, sort_json,
};
use super::plan::{
    DirectAiMemoryPlan, DirectAiSummarizePlan, DirectAiToolPlan, DirectErrorRoutePlan,
    DirectRunPlan,
};
use super::support::{
    DirectWorkflowSupportReport, WorkflowAgentSafetyReport, WorkflowAgentSafetyViolation,
};

/// One preloaded child Lisp workflow supplied for static `EmbedWorkflow` inlining.
#[derive(Debug, Clone)]
pub struct DirectLispChildWorkflowInput {
    /// Referenced child workflow id (matching `workflow.<id>` require).
    pub workflow_id: String,
    /// Optional specific call-site step id this entry is pinned to.
    pub step_id: Option<String>,
    /// Requested version string (`"latest"` or positive integer string).
    pub version_requested: String,
    /// Resolved version number.
    pub version_resolved: i32,
    /// Parsed child workflow AST.
    pub workflow: LispWorkflow,
}

/// Complete lowered output of a [`LispWorkflow`] ready for `direct_wasm/compile/*`.
pub(super) struct DirectLispLowered {
    pub manifest: DirectWorkflowManifest,
    pub run_plan: DirectRunPlan,
    pub support_report: DirectWorkflowSupportReport,
    pub workflow_agent_safety: WorkflowAgentSafetyReport,
    pub child_workflow_metadata: Vec<DirectChildWorkflowDependencyMetadata>,
}

/// Input to direct Lisp-to-WASM compilation (zero `ExecutionGraph` involvement).
#[derive(Clone)]
pub struct DirectLispCompilationInput {
    /// Unique workflow identifier.
    pub workflow_id: String,
    /// Workflow version number.
    pub version: u32,
    /// Optional checksum of the original `.rt` workflow source.
    pub source_checksum: Option<String>,
    /// Parsed root Lisp workflow AST.
    pub workflow: LispWorkflow,
    /// Preloaded child Lisp workflows (for embedded child calls at any depth).
    pub child_workflows: Vec<DirectLispChildWorkflowInput>,
    /// Mapping from hierarchical Lisp namespace (e.g. `common.utils`) to canonical
    /// component id (e.g. `utils`).
    pub agent_id_map: HashMap<String, String>,
    /// Directory where the direct artifact directory should be created.
    pub output_dir: std::path::PathBuf,
    /// Whether to emit step-debug events.
    pub track_events: bool,
    /// Runtime agent metadata catalog.
    pub agent_catalog: Option<Arc<AgentCatalog>>,
    /// Workflow slug for `WorkflowRole::PublishedAgent`.
    pub agent_slug: Option<String>,
}

/// Runtara's settings of a workflow, or why its header cannot be read.
fn settings_of(
    wf: &LispWorkflow,
) -> Result<runtara_dsl::lisp_steps::settings::WorkflowSettings, DirectCompileError> {
    read_settings(wf).map_err(|refusal| DirectCompileError::Component(refusal.to_string()))
}

/// Lower a parsed [`LispWorkflow`] (and its preloaded child Lisp workflows) directly
/// into [`DirectWorkflowManifest`] + [`DirectRunPlan`] + metadata reports.
pub(super) fn lower_lisp_workflow(
    wf: &LispWorkflow,
    child_workflows: &[DirectLispChildWorkflowInput],
    agent_id_map: &HashMap<String, String>,
    agent_catalog: Option<&AgentCatalog>,
    track_events: bool,
    abi: super::component::WorkflowRole,
    omit_runtime_requested: bool,
) -> Result<(DirectLispLowered, bool), DirectCompileError> {
    let mut state = AllocState::default();
    let mut feature_summary = analyze_lisp_workflow_features(wf, agent_id_map);
    let workflow_agent_safety =
        analyze_lisp_workflow_agent_safety(wf, child_workflows, agent_id_map, agent_catalog);
    let requires_agent_runtime =
        lisp_workflow_agent_requires_runtime(wf, child_workflows, agent_id_map, track_events);

    let root_settings = settings_of(wf)?;
    let root_durable = root_settings.durable.unwrap_or(true);

    // Lower root workflow + transitively any embedded child workflows.
    let mut lowered_children: Vec<DirectChildWorkflowGraphManifest> = Vec::new();
    let mut child_metadata: Vec<DirectChildWorkflowDependencyMetadata> = Vec::new();
    let mut child_stack: Vec<String> = Vec::new();

    let (root_graph, mut root_plan) = lower_workflow_graph(
        wf,
        root_durable,
        root_settings.rate_limit_budget_ms,
        agent_id_map,
        agent_catalog,
        child_workflows,
        &mut state,
        &mut lowered_children,
        &mut child_metadata,
        &mut child_stack,
    )?;

    // Merge child feature summaries (agents, features, connections) up into root
    // so component composition imports everything embedded children call.
    let mut merged_agents: BTreeSet<String> = feature_summary.agent_ids.iter().cloned().collect();
    let mut merged_conns: BTreeSet<String> =
        feature_summary.connection_ids.iter().cloned().collect();
    let mut merged_features = feature_summary.features.clone();
    for child in &lowered_children {
        merged_agents.extend(child.feature_summary.agent_ids.iter().cloned());
        merged_conns.extend(child.feature_summary.connection_ids.iter().cloned());
        merged_features.extend(child.feature_summary.features.iter().copied());
    }
    if merged_features.contains(&WorkflowFeature::AiAgent) {
        merged_agents.insert("ai-tools".to_string());
    }
    feature_summary.agent_ids = merged_agents.into_iter().collect();
    feature_summary.connection_ids = merged_conns.into_iter().collect();
    feature_summary.features = merged_features;

    lowered_children.sort_by(|l, r| {
        (
            l.step_id.as_str(),
            l.workflow_id.as_str(),
            l.version_resolved,
        )
            .cmp(&(
                r.step_id.as_str(),
                r.workflow_id.as_str(),
                r.version_resolved,
            ))
    });
    child_metadata.sort_by(|l, r| {
        (
            l.step_id.as_str(),
            l.workflow_id.as_str(),
            l.version_resolved,
        )
            .cmp(&(
                r.step_id.as_str(),
                r.workflow_id.as_str(),
                r.version_resolved,
            ))
    });

    let mut manifest = DirectWorkflowManifest {
        version: DIRECT_WORKFLOW_MANIFEST_VERSION,
        template_major_version: TEMPLATE_MAJOR_VERSION.to_string(),
        checksum: None,
        graph: root_graph,
        child_workflows: lowered_children,
        feature_summary: feature_summary.clone(),
    };

    let needs_runtime = manifest.feature_summary.needs_runtime(track_events);
    let omit_runtime = match abi {
        super::component::WorkflowRole::PublishedAgent => {
            !needs_runtime
                || (!workflow_agent_safety.may_suspend_or_sleep
                    && !manifest.has_operation_scoped_sites()
                    && !manifest.has_wait_for_instances()
                    && !requires_agent_runtime)
        }
        super::component::WorkflowRole::Root => omit_runtime_requested && !needs_runtime,
    };

    manifest.configure_run_state(abi == super::component::WorkflowRole::Root, !omit_runtime);
    patch_run_plan_state_modes(&mut root_plan, manifest.graph.state_mode, &manifest);

    // Compute canonical manifest checksum (with checksum: None).
    let canonical_bytes = serde_json::to_vec(&manifest).map_err(DirectCompileError::Serialize)?;
    manifest.checksum = Some(sha256_hex(&canonical_bytes));

    let support_report = DirectWorkflowSupportReport {
        supported: true,
        unsupported: Vec::new(),
        feature_summary,
    };

    Ok((
        DirectLispLowered {
            manifest,
            run_plan: root_plan,
            support_report,
            workflow_agent_safety,
            child_workflow_metadata: child_metadata,
        },
        omit_runtime,
    ))
}

/// Extract default variable values (`{name: value}`) directly from a [`LispWorkflow`].
pub fn default_lisp_variables(wf: &LispWorkflow) -> Value {
    let mut map = Map::new();
    for (k, v) in &wf.variables {
        map.insert(k.clone(), v.value.clone());
    }
    Value::Object(map)
}

/// Recursively resolve child Lisp workflows required by `root_wf` from `provided_by_id`.
pub fn resolve_lisp_child_workflows(
    root_wf: &LispWorkflow,
    provided_by_id: &HashMap<String, LispWorkflow>,
) -> Result<Vec<DirectLispChildWorkflowInput>, String> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();
    collect_required_children(root_wf, provided_by_id, &mut seen, &mut stack, &mut out)?;
    Ok(out)
}

fn collect_required_children(
    wf: &LispWorkflow,
    provided_by_id: &HashMap<String, LispWorkflow>,
    seen: &mut BTreeSet<String>,
    stack: &mut Vec<String>,
    out: &mut Vec<DirectLispChildWorkflowInput>,
) -> Result<(), String> {
    let mut refs: Vec<(String, LispChildVersion)> = Vec::new();
    for req in &wf.requires {
        // A required workflow is a child whether or not it is called.
        if let Some(child) = req.namespace.strip_prefix(WORKFLOW_NAMESPACE_PREFIX) {
            refs.push((child.to_string(), LispChildVersion::Latest));
        }
    }
    collect_embed_refs_in_expr(&expand(&wf.body).node, &mut refs);
    for (child_id, version) in refs {
        if stack.contains(&child_id) {
            return Err(format!(
                "circular child workflow dependency involving `{child_id}`"
            ));
        }
        if !seen.insert(child_id.clone()) {
            continue;
        }
        let child_wf = provided_by_id
            .get(&child_id)
            .ok_or_else(|| format!("missing child Lisp workflow `{child_id}`"))?;
        let (version_requested, version_resolved) = match version {
            LispChildVersion::Latest => ("latest".to_string(), 1),
            LispChildVersion::Specific(v) => (v.get().to_string(), v.get() as i32),
        };
        stack.push(child_id.clone());
        collect_required_children(child_wf, provided_by_id, seen, stack, out)?;
        stack.pop();
        out.push(DirectLispChildWorkflowInput {
            workflow_id: child_id,
            step_id: None,
            version_requested,
            version_resolved,
            workflow: child_wf.clone(),
        });
    }
    Ok(())
}

fn collect_embed_refs_in_expr(expr: &KExpr, out: &mut Vec<(String, LispChildVersion)>) {
    match expr {
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            out.push((e.child_workflow_id.clone(), e.child_version));
            for v in e.input.values() {
                collect_embed_refs_in_expr(&v.node, out);
            }
        }
        KExpr::Effect(Effect::AiAgent(a)) => {
            for tool in a.tools.values() {
                if let LispAiTool::EmbedWorkflow {
                    child_workflow_id,
                    child_version,
                    ..
                } = tool
                {
                    out.push((child_workflow_id.clone(), *child_version));
                }
            }
        }
        KExpr::Let { bindings, body } => {
            for b in bindings {
                collect_embed_refs_in_expr(&b.value.node, out);
            }
            collect_embed_refs_in_expr(&body.node, out);
        }
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_embed_refs_in_expr(&cond.node, out);
            collect_embed_refs_in_expr(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_embed_refs_in_expr(&el.node, out);
            }
        }
        KExpr::Control(Control::Parallel(branches)) => {
            for b in branches {
                collect_embed_refs_in_expr(&b.value.node, out);
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            collect_embed_refs_in_expr(&body.node, out);
            collect_embed_refs_in_expr(&handler.node, out);
        }
        KExpr::Control(Control::Split(s)) => collect_embed_refs_in_expr(&s.body.node, out),
        KExpr::Control(Control::While(w)) => collect_embed_refs_in_expr(&w.body.node, out),
        KExpr::Await(Await::WaitForSignal(w)) => {
            if let Some(ow) = &w.on_wait {
                collect_embed_refs_in_expr(&ow.body.node, out);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Allocation & Graph Builder State
// ============================================================================

#[derive(Default)]
struct AllocState {
    next_mapping_id: u32,
    next_condition_id: u32,
    next_split_id: u32,
    next_while_id: u32,
    next_delay_id: u32,
    next_log_id: u32,
    next_error_id: u32,
    next_agent_id: u32,
}

impl AllocState {
    fn alloc_mapping(&mut self) -> u32 {
        let id = self.next_mapping_id;
        self.next_mapping_id += 1;
        id
    }
    fn alloc_condition(&mut self) -> u32 {
        let id = self.next_condition_id;
        self.next_condition_id += 1;
        id
    }
    fn alloc_split(&mut self) -> u32 {
        let id = self.next_split_id;
        self.next_split_id += 1;
        id
    }
    fn alloc_while(&mut self) -> u32 {
        let id = self.next_while_id;
        self.next_while_id += 1;
        id
    }
    fn alloc_delay(&mut self) -> u32 {
        let id = self.next_delay_id;
        self.next_delay_id += 1;
        id
    }
    fn alloc_log(&mut self) -> u32 {
        let id = self.next_log_id;
        self.next_log_id += 1;
        id
    }
    fn alloc_error(&mut self) -> u32 {
        let id = self.next_error_id;
        self.next_error_id += 1;
        id
    }
    fn alloc_agent(&mut self) -> u32 {
        let id = self.next_agent_id;
        self.next_agent_id += 1;
        id
    }
}

/// Lexical environment mapping Lisp identifiers to their `PureExprIr` representation.
#[derive(Debug, Clone, Default)]
struct LispLowerEnv {
    pure_irs: HashMap<String, PureExprIr>,
}

/// Where an expression's evaluated value should go once it finishes.
#[derive(Debug, Clone)]
enum ReturnTarget {
    /// Workflow / subgraph / on-wait return: emit `DirectRunPlan::Finish`.
    Finish,
    /// Compound branch arm whose result is captured into `steps.<step_id>.outputs`
    /// via `DirectRunPlan::BindExpr` and then joins (`DirectRunPlan::Join`).
    BindAndJoin { step_id: String },
    /// Branch arm whose result is discarded and falls through to `DirectRunPlan::Join`.
    Join,
}

struct GraphBuilder<'a> {
    durable: bool,
    rate_limit_budget_ms: u64,
    agent_id_map: &'a HashMap<String, String>,
    agent_catalog: Option<&'a AgentCatalog>,
    child_workflows: &'a [DirectLispChildWorkflowInput],
    alloc: &'a mut AllocState,
    lowered_children: &'a mut Vec<DirectChildWorkflowGraphManifest>,
    child_metadata: &'a mut Vec<DirectChildWorkflowDependencyMetadata>,
    child_stack: &'a mut Vec<String>,

    steps: BTreeMap<String, DirectStepManifest>,
    mappings: Vec<DirectMappingManifest>,
    conditions: Vec<DirectConditionManifest>,
    splits: Vec<DirectSplitManifest>,
    whiles: Vec<DirectWhileManifest>,
    delays: Vec<DirectDelayManifest>,
    logs: Vec<DirectLogManifest>,
    errors: Vec<DirectErrorManifest>,
    agents: Vec<DirectAgentManifest>,
    first_step_id: Option<String>,
    counter: usize,
}

impl<'a> GraphBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        durable: bool,
        rate_limit_budget_ms: u64,
        agent_id_map: &'a HashMap<String, String>,
        agent_catalog: Option<&'a AgentCatalog>,
        child_workflows: &'a [DirectLispChildWorkflowInput],
        alloc: &'a mut AllocState,
        lowered_children: &'a mut Vec<DirectChildWorkflowGraphManifest>,
        child_metadata: &'a mut Vec<DirectChildWorkflowDependencyMetadata>,
        child_stack: &'a mut Vec<String>,
    ) -> Self {
        Self {
            durable,
            rate_limit_budget_ms,
            agent_id_map,
            agent_catalog,
            child_workflows,
            alloc,
            lowered_children,
            child_metadata,
            child_stack,
            steps: BTreeMap::new(),
            mappings: Vec::new(),
            conditions: Vec::new(),
            splits: Vec::new(),
            whiles: Vec::new(),
            delays: Vec::new(),
            logs: Vec::new(),
            errors: Vec::new(),
            agents: Vec::new(),
            first_step_id: None,
            counter: 0,
        }
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        loop {
            self.counter += 1;
            let candidate = format!("{prefix}_{}", self.counter);
            if !self.steps.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn unique_step_id(&mut self, preferred: Option<&str>, fallback_prefix: &str) -> String {
        if let Some(name) = preferred {
            if !self.steps.contains_key(name) {
                return name.to_string();
            }
            let mut n = 2usize;
            loop {
                let candidate = format!("{name}__{n}");
                if !self.steps.contains_key(&candidate) {
                    return candidate;
                }
                n += 1;
            }
        }
        self.fresh_id(fallback_prefix)
    }

    fn map_agent_id(&self, ns: &str) -> String {
        let mapped = self.agent_id_map.get(ns).map(String::as_str).unwrap_or(ns);
        canonical_agent_id(mapped)
    }

    fn register_step(
        &mut self,
        id: String,
        step_type: &str,
        name: Option<String>,
        body: Value,
        nested_graphs: Vec<DirectNestedGraphManifest>,
    ) {
        if self.first_step_id.is_none() {
            self.first_step_id = Some(id.clone());
        }
        self.steps.insert(
            id.clone(),
            DirectStepManifest {
                id,
                step_type: step_type.to_string(),
                name,
                body: sort_json(body),
                nested_graphs,
            },
        );
    }

    fn emit_finish(&mut self, ir: PureExprIr) -> DirectRunPlan {
        let step_id = self.fresh_id("finish");
        let mapping_id = self.alloc.alloc_mapping();
        let value = sort_json(json!({ "outputs": pure_ir_mapping_value(&ir) }));
        self.mappings.push(DirectMappingManifest {
            id: mapping_id,
            step_id: step_id.clone(),
            step_type: "Finish".to_string(),
            purpose: "finish.inputMapping".to_string(),
            value,
        });
        self.register_step(
            step_id.clone(),
            "Finish",
            None,
            json!({ "id": step_id, "stepType": "Finish" }),
            Vec::new(),
        );
        DirectRunPlan::Finish {
            step_id,
            mapping_id,
            breakpoint: false,
        }
    }

    fn reserve_bind_step(&mut self, bind_step_id: &str) {
        if !self.steps.contains_key(bind_step_id) {
            self.steps.insert(
                bind_step_id.to_string(),
                DirectStepManifest {
                    id: bind_step_id.to_string(),
                    step_type: "BindExpr".to_string(),
                    name: None,
                    body: sort_json(json!({ "id": bind_step_id, "stepType": "BindExpr" })),
                    nested_graphs: Vec::new(),
                },
            );
        }
    }

    fn emit_bind_expr(
        &mut self,
        bind_step_id: &str,
        ir: PureExprIr,
        next_plan: DirectRunPlan,
    ) -> DirectRunPlan {
        let mapping_id = self.alloc.alloc_mapping();
        self.mappings.push(DirectMappingManifest {
            id: mapping_id,
            step_id: bind_step_id.to_string(),
            step_type: "BindExpr".to_string(),
            purpose: "bind.expr".to_string(),
            value: sort_json(pure_ir_mapping_value(&ir)),
        });
        if self.first_step_id.is_none() {
            self.first_step_id = Some(bind_step_id.to_string());
        }
        self.reserve_bind_step(bind_step_id);
        DirectRunPlan::BindExpr {
            step_id: bind_step_id.to_string(),
            mapping_id,
            breakpoint: false,
            next_plan: Box::new(next_plan),
        }
    }

    fn emit_return_value(&mut self, ir: PureExprIr, target: &ReturnTarget) -> DirectRunPlan {
        match target {
            ReturnTarget::Finish => self.emit_finish(ir),
            ReturnTarget::BindAndJoin { step_id } => {
                self.emit_bind_expr(step_id, ir, DirectRunPlan::Join)
            }
            ReturnTarget::Join => DirectRunPlan::Join,
        }
    }

    fn into_graph_manifest(
        mut self,
        name: Option<String>,
        variables: Value,
        input_schema: Value,
        output_schema: Value,
        state_schema: Option<Value>,
    ) -> DirectGraphManifest {
        self.mappings.sort_by_key(|m| m.id);
        self.conditions.sort_by_key(|c| c.id);
        self.splits.sort_by_key(|s| s.id);
        self.whiles.sort_by_key(|w| w.id);
        self.delays.sort_by_key(|d| d.id);
        self.logs.sort_by_key(|l| l.id);
        self.errors.sort_by_key(|e| e.id);
        self.agents.sort_by_key(|a| a.id);

        let entry_point = self
            .first_step_id
            .or_else(|| self.steps.keys().next().cloned())
            .unwrap_or_else(|| "finish_1".to_string());

        DirectGraphManifest {
            name,
            entry_point,
            durable: self.durable,
            rate_limit_budget_ms: self.rate_limit_budget_ms,
            variables: sort_json(variables),
            input_schema: sort_json(input_schema),
            output_schema: sort_json(output_schema),
            steps: self.steps.into_values().collect(),
            mappings: self.mappings,
            conditions: self.conditions,
            splits: self.splits,
            whiles: self.whiles,
            delays: self.delays,
            logs: self.logs,
            errors: self.errors,
            agents: self.agents,
            edges: Vec::new(),
            state_schema: state_schema.map(sort_json),
            state_mode: DirectStateMode::default(),
        }
    }
}

// ============================================================================
// Workflow & Subgraph Lowering
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn lower_workflow_graph(
    wf: &LispWorkflow,
    durable: bool,
    rate_limit_budget_ms: u64,
    agent_id_map: &HashMap<String, String>,
    agent_catalog: Option<&AgentCatalog>,
    child_workflows: &[DirectLispChildWorkflowInput],
    alloc: &mut AllocState,
    lowered_children: &mut Vec<DirectChildWorkflowGraphManifest>,
    child_metadata: &mut Vec<DirectChildWorkflowDependencyMetadata>,
    child_stack: &mut Vec<String>,
) -> Result<(DirectGraphManifest, DirectRunPlan), DirectCompileError> {
    let mut env = LispLowerEnv::default();
    match &wf.run_params.data {
        DataParam::Wildcard => {}
        DataParam::Ident(name) => {
            env.pure_irs.insert(
                name.clone(),
                PureExprIr::Ref {
                    path: "data".to_string(),
                },
            );
        }
        DataParam::Destructured { keys, defaults } => {
            let base = PureExprIr::Ref {
                path: "data".to_string(),
            };
            for k in keys {
                let field_ir = if let Some(def_expr) = defaults.get(k) {
                    let def_ir = expr_to_pure_ir(&expand(def_expr).node, &env, &HashSet::new())?;
                    PureExprIr::If {
                        cond: Box::new(PureExprIr::Call {
                            op: PureExprOp::Contains,
                            args: vec![base.clone(), PureExprIr::Kw { name: k.clone() }],
                        }),
                        then_branch: Box::new(PureExprIr::Ref {
                            path: format!("data.{k}"),
                        }),
                        else_branch: Some(Box::new(def_ir)),
                    }
                } else {
                    PureExprIr::Ref {
                        path: format!("data.{k}"),
                    }
                };
                env.pure_irs.insert(k.clone(), field_ir);
            }
        }
    }
    if let Some(ctx_param) = &wf.run_params.ctx {
        match ctx_param {
            CtxParam::Ident(ctx_name) => {
                let mut entries = BTreeMap::new();
                entries.insert(
                    "variables".to_string(),
                    PureExprIr::Ref {
                        path: "variables".to_string(),
                    },
                );
                entries.insert(
                    "run".to_string(),
                    PureExprIr::Ref {
                        path: "run".to_string(),
                    },
                );
                env.pure_irs
                    .insert(ctx_name.clone(), PureExprIr::Map { entries });
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    env.pure_irs
                        .insert(k.clone(), PureExprIr::Ref { path: k.clone() });
                }
            }
        }
    }

    let mut builder = GraphBuilder::new(
        durable,
        rate_limit_budget_ms,
        agent_id_map,
        agent_catalog,
        child_workflows,
        alloc,
        lowered_children,
        child_metadata,
        child_stack,
    );

    let body = expand(&wf.body);
    let plan = lower_expr_to_target(&mut builder, &body.node, None, &env, &ReturnTarget::Finish)?;

    let mut vars_obj = Map::new();
    for (k, v) in &wf.variables {
        let mut entry = Map::new();
        entry.insert(
            "type".to_string(),
            Value::String(v.var_type.as_str().to_string()),
        );
        entry.insert("value".to_string(), v.value.clone());
        if let Some(desc) = &v.description {
            entry.insert("description".to_string(), Value::String(desc.clone()));
        }
        vars_obj.insert(k.clone(), Value::Object(entry));
    }

    let manifest = builder.into_graph_manifest(
        Some(wf.name.clone()),
        Value::Object(vars_obj),
        serialize_schema_map(&wf.inputs),
        serialize_schema_map(&wf.outputs),
        {
            let state = settings_of(wf)?.state;
            (!state.is_empty()).then(|| serialize_schema_map(&state))
        },
    );

    Ok((manifest, plan))
}

/// Prefix of the iteration variables through which a Split or While body reads
/// the enclosing `let` bindings.
const CAPTURE_PREFIX: &str = "lisp_capture_";

/// The env a loop body lowers under: `inner`'s own bindings (item, index,
/// previous result), and every enclosing binding read through the iteration
/// variable `lisp_capture_<name>`. A body runs in a nested scope whose `steps`
/// and `data` are not the parent's, so an enclosing value (an agent's output,
/// a `wf/now`, a field of the input) must be computed in the parent scope and
/// handed in; [`captured_variables`] builds that mapping for the loop config.
fn capturing_env(outer: &LispLowerEnv, mut inner: LispLowerEnv) -> LispLowerEnv {
    for (name, ir) in &outer.pure_irs {
        // The run's `variables`/`run` (and a `ctx` map of them) are read in
        // the body's own scope, where `variables` also holds the iteration's
        // runtime variables (`_index`, `_item`, `_loop_indices`); a captured
        // copy would hold the parent's only.
        let reads_scope = is_scope_root(ir);
        inner.pure_irs.entry(name.clone()).or_insert_with(|| {
            if reads_scope {
                ir.clone()
            } else {
                PureExprIr::Ref {
                    path: format!("variables.{CAPTURE_PREFIX}{name}"),
                }
            }
        });
    }
    inner
}

/// Whether `ir` is the run's `variables` or `run` root, or a map of them
/// (the `ctx` parameter).
fn is_scope_root(ir: &PureExprIr) -> bool {
    match ir {
        PureExprIr::Ref { path } => path == "variables" || path == "run",
        PureExprIr::Map { entries } => !entries.is_empty() && entries.values().all(is_scope_root),
        _ => false,
    }
}

/// The loop config's `variables` mapping: each enclosing binding the lowered
/// body reads, evaluated in the parent scope. `None` when it reads none.
fn captured_variables(outer: &LispLowerEnv, body: &DirectGraphManifest) -> Option<Value> {
    let text = serde_json::to_string(body).unwrap_or_default();
    let mut captured = Map::new();
    for (name, ir) in &outer.pure_irs {
        let needle = format!("variables.{CAPTURE_PREFIX}{name}");
        let used = text.match_indices(&needle).any(|(at, _)| {
            matches!(
                text[at + needle.len()..].chars().next(),
                Some('"' | '.' | '[')
            )
        });
        if used {
            captured.insert(format!("{CAPTURE_PREFIX}{name}"), pure_ir_mapping_value(ir));
        }
    }
    (!captured.is_empty()).then_some(Value::Object(captured))
}

#[allow(clippy::too_many_arguments)]
fn lower_nested_subgraph(
    body: &KExpr,
    env: &LispLowerEnv,
    durable: bool,
    rate_limit_budget_ms: u64,
    agent_id_map: &HashMap<String, String>,
    agent_catalog: Option<&AgentCatalog>,
    child_workflows: &[DirectLispChildWorkflowInput],
    alloc: &mut AllocState,
    lowered_children: &mut Vec<DirectChildWorkflowGraphManifest>,
    child_metadata: &mut Vec<DirectChildWorkflowDependencyMetadata>,
    child_stack: &mut Vec<String>,
) -> Result<(DirectGraphManifest, DirectRunPlan), DirectCompileError> {
    let mut sub = GraphBuilder::new(
        durable,
        rate_limit_budget_ms,
        agent_id_map,
        agent_catalog,
        child_workflows,
        alloc,
        lowered_children,
        child_metadata,
        child_stack,
    );
    let plan = lower_expr_to_target(&mut sub, body, None, env, &ReturnTarget::Finish)?;
    let manifest = sub.into_graph_manifest(
        None,
        Value::Object(Map::new()),
        Value::Object(Map::new()),
        Value::Object(Map::new()),
        None,
    );
    Ok((manifest, plan))
}

/// Lower an expression whose result flows into `target` (`Finish`, `BindAndJoin`, or `Join`).
fn lower_expr_to_target(
    b: &mut GraphBuilder<'_>,
    expr: &KExpr,
    binding_name: Option<&str>,
    env: &LispLowerEnv,
    target: &ReturnTarget,
) -> Result<DirectRunPlan, DirectCompileError> {
    if !expr.is_effectful() {
        let ir = expr_to_pure_ir(expr, env, &HashSet::new())?;
        return Ok(b.emit_return_value(ir, target));
    }

    match expr {
        KExpr::Let { bindings, body } => lower_let_chain(b, bindings, &body.node, env, target),
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let cond_id = b.unique_step_id(binding_name, "cond");
            let cond_ir = expr_to_pure_ir(&cond.node, env, &HashSet::new())?;
            let condition_id = b.alloc.alloc_condition();
            b.conditions.push(DirectConditionManifest {
                id: condition_id,
                owner_id: cond_id.clone(),
                owner_type: "Conditional".to_string(),
                purpose: "conditional.condition".to_string(),
                value: pure_expr_condition_json(&cond_ir),
            });
            b.register_step(
                cond_id.clone(),
                "Conditional",
                None,
                json!({ "id": cond_id, "stepType": "Conditional" }),
                Vec::new(),
            );
            let true_plan = lower_expr_to_target(b, &then_branch.node, None, env, target)?;
            let false_plan = match else_branch {
                Some(el) => lower_expr_to_target(b, &el.node, None, env, target)?,
                None => b.emit_return_value(PureExprIr::Lit { value: Value::Null }, target),
            };
            Ok(DirectRunPlan::Conditional {
                step_id: cond_id,
                condition_id,
                breakpoint: false,
                true_plan: Box::new(true_plan),
                false_plan: Box::new(false_plan),
                merge_plan: None,
            })
        }
        KExpr::Control(Control::Parallel(branches)) => {
            let (branch_plans, result_obj) = lower_parallel_block(b, branches, env)?;
            let tail = b.emit_return_value(result_obj, target);
            Ok(combine_parallel_or_seq(branch_plans, tail))
        }
        KExpr::Control(Control::Try {
            body,
            error_var,
            handler,
        }) => {
            let error_route = lower_catch_route(b, &error_var.node, &handler.node, env, target)?;
            let mut body_plan = lower_expr_to_target(b, &body.node, binding_name, env, target)?;
            attach_error_route(&mut body_plan, &error_route);
            Ok(body_plan)
        }
        KExpr::Effect(Effect::Fail(e)) => lower_error_step(b, e, binding_name, env),
        // Single effectful step in tail position: run step, then deliver its output to `target`.
        _ => {
            let mut out_ir = PureExprIr::Lit { value: Value::Null };
            let plan = lower_direct_step_with_cont(b, expr, binding_name, env, |b_inner, ir| {
                out_ir = ir.clone();
                Ok(b_inner.emit_return_value(ir, target))
            })?;
            let _ = out_ir;
            Ok(plan)
        }
    }
}

fn lower_let_chain(
    b: &mut GraphBuilder<'_>,
    bindings: &[LetBinding<KExpr>],
    body: &KExpr,
    env: &LispLowerEnv,
    target: &ReturnTarget,
) -> Result<DirectRunPlan, DirectCompileError> {
    let Some((first, rest)) = bindings.split_first() else {
        return lower_expr_to_target(b, body, None, env, target);
    };

    let rhs = &first.value.node;

    // 1. Pure RHS: bind directly in lexical PureExprIr environment (ZERO steps emitted!).
    if !rhs.is_effectful() {
        let mut child_env = env.clone();
        let rhs_ir = expr_to_pure_ir(rhs, &child_env, &HashSet::new())?;
        bind_pattern_in_env(&first.pattern, rhs_ir, &mut child_env)?;
        return lower_let_chain(b, rest, body, &child_env, target);
    }

    // 2. Parallel RHS: lower concurrent branches, bind output map, continue in merge_plan.
    if let KExpr::Control(Control::Parallel(branches)) = rhs {
        let (branch_plans, result_obj) = lower_parallel_block(b, branches, env)?;
        let mut child_env = env.clone();
        bind_pattern_in_env(&first.pattern, result_obj, &mut child_env)?;
        let cont_plan = lower_let_chain(b, rest, body, &child_env, target)?;
        return Ok(combine_parallel_or_seq(branch_plans, cont_plan));
    }

    // 3. Direct single effectful step (Agent, AiAgent, Split, While, EmbedWorkflow,
    //    Delay, WaitForSignal, WaitForInstances, SetState, GetState, Log, Error):
    if rhs.is_effect_step() {
        if matches!(rhs, KExpr::Effect(Effect::Fail(_))) {
            return lower_expr_to_target(b, rhs, first.pattern.step_name(), env, target);
        }
        return lower_direct_step_with_cont(
            b,
            rhs,
            first.pattern.step_name(),
            env,
            |b_inner, step_ir| {
                let mut child_env = env.clone();
                bind_pattern_in_env(&first.pattern, step_ir, &mut child_env)?;
                lower_let_chain(b_inner, rest, body, &child_env, target)
            },
        );
    }

    // 4. Effectful `try` bound in `let`:
    //    Because `DirectErrorRoutePlan` terminates via `emit_terminal_run_plan_mapping`,
    //    catch arms must execute the continuation `rest + body` with the caught value bound!
    if let KExpr::Control(Control::Try {
        body: try_body,
        error_var,
        handler,
    }) = rhs
    {
        let bind_step_id = b.unique_step_id(
            runtara_dsl::lisp_steps::kernel::try_value_name(&first.pattern, &error_var.node),
            "try_val",
        );
        b.reserve_bind_step(&bind_step_id);
        let mut after_env = env.clone();
        bind_pattern_in_env(
            &first.pattern,
            PureExprIr::Ref {
                path: format!("steps.{bind_step_id}.outputs"),
            },
            &mut after_env,
        )?;
        let bind_target = ReturnTarget::BindAndJoin {
            step_id: bind_step_id,
        };
        // A body that takes the binding's name (a wait's `:on-timeout`) is lowered first, so
        // the name is its own and not taken by the handler's binding.
        let body_name =
            runtara_dsl::lisp_steps::kernel::try_body_name(&first.pattern, &error_var.node);
        let early_try_plan = match body_name {
            Some(_) => Some(lower_expr_to_target(
                b,
                &try_body.node,
                body_name,
                env,
                &bind_target,
            )?),
            None => None,
        };
        // Build continuation for normal path (after try_body binds `bind_step_id`).
        let normal_cont = lower_let_chain(b, rest, body, &after_env, target)?;
        // Build the error route: the handler binds its value to `bind_step_id`, then
        // `rest + body` runs into `target`.
        let error_route = lower_catch_route_with_cont(
            b,
            &error_var.node,
            handler,
            env,
            &first.pattern,
            rest,
            body,
            target,
        )?;
        let mut try_plan = match early_try_plan {
            Some(plan) => plan,
            None => lower_expr_to_target(b, &try_body.node, None, env, &bind_target)?,
        };
        attach_error_route(&mut try_plan, &error_route);
        return Ok(append_continuation(try_plan, normal_cont));
    }

    // 5. Compound effectful RHS (`if` and nested `let`, which is what `cond`, `case` and
    //    `do` expand to):
    //    Every arm ends in `BindExpr` -> `Join`, and `rest + body` runs once as the
    //    shared `merge_plan` / continuation!
    let bind_step_id = b.unique_step_id(first.pattern.step_name(), "bind");
    let arm_target = if matches!(first.pattern, LetPattern::Wildcard) {
        ReturnTarget::Join
    } else {
        b.reserve_bind_step(&bind_step_id);
        ReturnTarget::BindAndJoin {
            step_id: bind_step_id.clone(),
        }
    };
    let prefix_plan = lower_expr_to_target(b, rhs, None, env, &arm_target)?;
    let mut child_env = env.clone();
    if !matches!(first.pattern, LetPattern::Wildcard) {
        bind_pattern_in_env(
            &first.pattern,
            PureExprIr::Ref {
                path: format!("steps.{bind_step_id}.outputs"),
            },
            &mut child_env,
        )?;
    }
    let cont_plan = lower_let_chain(b, rest, body, &child_env, target)?;
    Ok(append_continuation(prefix_plan, cont_plan))
}

/// `route` with `cont` appended to its handlers' `Join` exits, unless it runs what follows
/// itself (`complete`).
fn extend_route(
    route: Option<DirectErrorRoutePlan>,
    cont: &DirectRunPlan,
) -> Option<DirectErrorRoutePlan> {
    let mut route = route?;
    if !route.complete {
        for br in &mut route.branches {
            let plan = std::mem::replace(&mut *br.plan, DirectRunPlan::Join);
            *br.plan = append_continuation(plan, cont.clone());
        }
        if let Some(d) = route.default_plan.take() {
            route.default_plan = Some(Box::new(append_continuation(*d, cont.clone())));
        }
    }
    Some(route)
}

/// Attach a shared continuation `cont` onto the `Join` / `merge_plan` exit of a
/// structured plan tree (`Conditional`, `BindExpr`, `Agent`, `ParallelBranches`, etc.).
fn append_continuation(plan: DirectRunPlan, cont: DirectRunPlan) -> DirectRunPlan {
    match plan {
        DirectRunPlan::Join => cont,
        DirectRunPlan::Error {
            step_id,
            error_id,
            breakpoint,
            error_plan,
        } => DirectRunPlan::Error {
            step_id,
            error_id,
            breakpoint,
            error_plan: extend_route(error_plan, &cont),
        },
        DirectRunPlan::Finish { .. } => plan,
        DirectRunPlan::Conditional {
            step_id,
            condition_id,
            breakpoint,
            true_plan,
            false_plan,
            merge_plan,
        } => {
            let new_merge = match merge_plan {
                Some(m) => Some(Box::new(append_continuation(*m, cont))),
                None => Some(Box::new(cont)),
            };
            DirectRunPlan::Conditional {
                step_id,
                condition_id,
                breakpoint,
                true_plan,
                false_plan,
                merge_plan: new_merge,
            }
        }
        DirectRunPlan::BindExpr {
            step_id,
            mapping_id,
            breakpoint,
            next_plan,
        } => DirectRunPlan::BindExpr {
            step_id,
            mapping_id,
            breakpoint,
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::Agent {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            operation_scoped,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            next_plan,
            error_plan,
        } => DirectRunPlan::Agent {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            operation_scoped,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::AiAgent {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            next_plan,
            error_plan,
        } => DirectRunPlan::AiAgent {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::AiAgentLoop {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_iterations,
            tools,
            memory,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            next_plan,
            error_plan,
        } => DirectRunPlan::AiAgentLoop {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_iterations,
            tools,
            memory,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::Split {
            step_id,
            split_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            dont_stop_on_failed,
            parallel_window,
            nested_plan,
            next_plan,
            error_plan,
            timeout_ms,
        } => DirectRunPlan::Split {
            step_id,
            split_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            dont_stop_on_failed,
            parallel_window,
            nested_plan,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
            timeout_ms,
        },
        DirectRunPlan::While {
            step_id,
            while_id,
            durable,
            breakpoint,
            nested_plan,
            next_plan,
            error_plan,
            timeout_ms,
        } => DirectRunPlan::While {
            step_id,
            while_id,
            durable,
            breakpoint,
            nested_plan,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
            timeout_ms,
        },
        DirectRunPlan::EmbedWorkflow {
            step_id,
            input_mapping_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            child_plan,
            next_plan,
            error_plan,
        } => DirectRunPlan::EmbedWorkflow {
            step_id,
            input_mapping_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            child_plan,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::Journal {
            step_id,
            random,
            checkpoint,
            breakpoint,
            next_plan,
        } => DirectRunPlan::Journal {
            step_id,
            random,
            checkpoint,
            breakpoint,
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::Delay {
            step_id,
            delay_id,
            durable,
            breakpoint,
            next_plan,
        } => DirectRunPlan::Delay {
            step_id,
            delay_id,
            durable,
            breakpoint,
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::WaitForSignal {
            step_id,
            breakpoint,
            on_wait_plan,
            next_plan,
            error_plan,
        } => DirectRunPlan::WaitForSignal {
            step_id,
            breakpoint,
            on_wait_plan,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::WaitForInstances {
            step_id,
            breakpoint,
            next_plan,
            error_plan,
        } => DirectRunPlan::WaitForInstances {
            step_id,
            breakpoint,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::Log {
            step_id,
            log_id,
            breakpoint,
            next_plan,
        } => DirectRunPlan::Log {
            step_id,
            log_id,
            breakpoint,
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::SetState {
            step_id,
            breakpoint,
            mode,
            next_plan,
            error_plan,
        } => DirectRunPlan::SetState {
            step_id,
            breakpoint,
            mode,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::GetState {
            step_id,
            breakpoint,
            mode,
            next_plan,
            error_plan,
        } => DirectRunPlan::GetState {
            step_id,
            breakpoint,
            mode,
            error_plan: extend_route(error_plan, &cont),
            next_plan: Box::new(append_continuation(*next_plan, cont)),
        },
        DirectRunPlan::ParallelBranches {
            branches,
            merge_plan,
        } => DirectRunPlan::ParallelBranches {
            branches,
            merge_plan: Box::new(append_continuation(*merge_plan, cont)),
        },
    }
}

fn lower_parallel_block(
    b: &mut GraphBuilder<'_>,
    branches: &[ParallelBinding<KExpr>],
    env: &LispLowerEnv,
) -> Result<(Vec<DirectRunPlan>, PureExprIr), DirectCompileError> {
    let mut branch_plans = Vec::with_capacity(branches.len());
    let mut entries = BTreeMap::new();
    for br in branches {
        let name = br.name.node.clone();
        if !br.value.node.is_effectful() {
            let ir = expr_to_pure_ir(&br.value.node, env, &HashSet::new())?;
            entries.insert(name, ir);
        } else if let Some(step) = runtara_dsl::lisp_steps::kernel::single_step_future(br) {
            // A future that calls one step: the step is the branch, so the branch runs with
            // the others; its error is kept as the future's value by a route of its own.
            let failed = b.unique_step_id(None, "future_error");
            b.reserve_bind_step(&failed);
            let mut keep = BTreeMap::new();
            keep.insert(
                runtara_dsl::lisp_steps::kernel::FUTURE_ERROR_KEY.to_string(),
                PureExprIr::Ref {
                    path: "steps.__error".to_string(),
                },
            );
            let route = DirectErrorRoutePlan {
                branches: Vec::new(),
                default_plan: Some(Box::new(b.emit_bind_expr(
                    &failed,
                    PureExprIr::Map { entries: keep },
                    DirectRunPlan::Join,
                ))),
                complete: false,
            };
            let mut captured = PureExprIr::Lit { value: Value::Null };
            let mut plan =
                lower_direct_step_with_cont(b, &step.node, Some(&name), env, |_, ir| {
                    captured = ir;
                    Ok(DirectRunPlan::Join)
                })?;
            attach_error_route(&mut plan, &route);
            branch_plans.push(plan);
            let failed_value = PureExprIr::Ref {
                path: format!("steps.{failed}.outputs"),
            };
            entries.insert(
                name,
                PureExprIr::If {
                    cond: Box::new(failed_value.clone()),
                    then_branch: Box::new(failed_value),
                    else_branch: Some(Box::new(captured)),
                },
            );
        } else if br.value.node.is_effect_step()
            && !matches!(br.value.node, KExpr::Effect(Effect::Fail(_)))
        {
            let mut captured = PureExprIr::Lit { value: Value::Null };
            let plan =
                lower_direct_step_with_cont(b, &br.value.node, Some(&name), env, |_, ir| {
                    captured = ir;
                    Ok(DirectRunPlan::Join)
                })?;
            branch_plans.push(plan);
            entries.insert(name, captured);
        } else {
            let bind_id = b.unique_step_id(
                runtara_dsl::lisp_steps::kernel::branch_value_name(br),
                "par",
            );
            b.reserve_bind_step(&bind_id);
            let plan = lower_expr_to_target(
                b,
                &br.value.node,
                None,
                env,
                &ReturnTarget::BindAndJoin {
                    step_id: bind_id.clone(),
                },
            )?;
            branch_plans.push(plan);
            entries.insert(
                name,
                PureExprIr::Ref {
                    path: format!("steps.{bind_id}.outputs"),
                },
            );
        }
    }
    Ok((branch_plans, PureExprIr::Map { entries }))
}

thread_local! {
    /// Whether the compile in progress on this thread runs every Split body
    /// and parallel branch one at a time ([`with_sequential_effects`]).
    static SEQUENTIAL_EFFECTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Lower with every Split body and futures group run one item, one
/// branch at a time, as a dry run is: the sequential lowering is what the
/// concurrent one is identical to by construction, and run one at a time
/// the effect that calls is always the step that started last, which is how
/// a dry run keys its mocks.
pub(super) fn with_sequential_effects<R>(sequential: bool, lower: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SEQUENTIAL_EFFECTS.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(SEQUENTIAL_EFFECTS.with(|flag| flag.replace(sequential)));
    lower()
}

fn sequential_effects() -> bool {
    SEQUENTIAL_EFFECTS.with(std::cell::Cell::get)
}

fn combine_parallel_or_seq(
    branch_plans: Vec<DirectRunPlan>,
    merge_plan: DirectRunPlan,
) -> DirectRunPlan {
    if branch_plans.is_empty() {
        return merge_plan;
    }
    if branch_plans.len() == 1 {
        let only = branch_plans.into_iter().next().unwrap();
        return append_continuation(only, merge_plan);
    }
    // Check if branches are safe for DirectRunPlan::ParallelBranches (no operation-scoped
    // calls, linear chains ending in Join). Otherwise linearize sequentially in deterministic order.
    let all_parallel_safe = !sequential_effects()
        && branch_plans.iter().all(|p| {
            !super::plan::plan_contains_operation_scoped(p)
                && !super::plan::plan_contains_suspension(p)
                && is_simple_parallel_branch(p)
        });
    if all_parallel_safe {
        DirectRunPlan::ParallelBranches {
            branches: branch_plans,
            merge_plan: Box::new(merge_plan),
        }
    } else {
        branch_plans
            .into_iter()
            .rev()
            .fold(merge_plan, |acc, br| append_continuation(br, acc))
    }
}

fn is_simple_parallel_branch(plan: &DirectRunPlan) -> bool {
    let mut node = plan;
    loop {
        match node {
            DirectRunPlan::Agent {
                error_plan,
                next_plan,
                ..
            } => {
                if matches!(**next_plan, DirectRunPlan::Join) {
                    return true;
                }
                if error_plan.is_some() {
                    return false;
                }
                node = next_plan;
            }
            DirectRunPlan::Log { next_plan, .. } | DirectRunPlan::BindExpr { next_plan, .. } => {
                if matches!(**next_plan, DirectRunPlan::Join) {
                    return true;
                }
                node = next_plan;
            }
            _ => return false,
        }
    }
}

fn lower_catch_route(
    b: &mut GraphBuilder<'_>,
    error_var: &str,
    handler: &KExpr,
    env: &LispLowerEnv,
    target: &ReturnTarget,
) -> Result<DirectErrorRoutePlan, DirectCompileError> {
    let mut catch_env = env.clone();
    catch_env.pure_irs.insert(
        error_var.to_string(),
        PureExprIr::Ref {
            path: "steps.__error".to_string(),
        },
    );
    let plan = lower_handler(b, error_var, &catch_env, |b, env| {
        lower_expr_to_target(b, handler, None, env, target)
    })?;
    Ok(DirectErrorRoutePlan {
        branches: Vec::new(),
        default_plan: Some(Box::new(plan)),
        complete: false,
    })
}

/// Lower the error route of a `try` bound in a `let`: the handler's value binds
/// `pattern`, then `rest_bindings` and `body` run into `target`.
#[allow(clippy::too_many_arguments)]
fn lower_catch_route_with_cont(
    b: &mut GraphBuilder<'_>,
    error_var: &str,
    handler: &runtara_lisp::Spanned<KExpr>,
    env: &LispLowerEnv,
    pattern: &LetPattern<KExpr>,
    rest_bindings: &[LetBinding<KExpr>],
    body: &KExpr,
    target: &ReturnTarget,
) -> Result<DirectErrorRoutePlan, DirectCompileError> {
    let mut catch_env = env.clone();
    catch_env.pure_irs.insert(
        error_var.to_string(),
        PureExprIr::Ref {
            path: "steps.__error".to_string(),
        },
    );
    let plan = lower_handler(b, error_var, &catch_env, |b_inner, catch_env| {
        let mut all = Vec::with_capacity(1 + rest_bindings.len());
        all.push(LetBinding {
            pattern: pattern.clone(),
            value: handler.clone(),
        });
        all.extend(rest_bindings.iter().cloned());
        lower_let_chain(b_inner, &all, body, catch_env, target)
    })?;
    Ok(DirectErrorRoutePlan {
        branches: Vec::new(),
        default_plan: Some(Box::new(plan)),
        complete: true,
    })
}

/// Lower a catch handler. The caught error is `steps.__error`, the newest
/// failure, which the next failure anywhere in the run replaces: the handler
/// first keeps the error it caught in a step of its own and reads it from
/// there, so its value (and anything bound from it) stays the error it caught.
fn lower_handler(
    b: &mut GraphBuilder<'_>,
    error_var: &str,
    catch_env: &LispLowerEnv,
    lower: impl FnOnce(
        &mut GraphBuilder<'_>,
        &LispLowerEnv,
    ) -> Result<DirectRunPlan, DirectCompileError>,
) -> Result<DirectRunPlan, DirectCompileError> {
    let snapshot = b.unique_step_id(None, "caught_error");
    let mut env = catch_env.clone();
    env.pure_irs.insert(
        error_var.to_string(),
        PureExprIr::Ref {
            path: format!("steps.{snapshot}.outputs"),
        },
    );
    let plan = lower(b, &env)?;
    Ok(b.emit_bind_expr(
        &snapshot,
        PureExprIr::Ref {
            path: "steps.__error".to_string(),
        },
        plan,
    ))
}

fn attach_error_route(plan: &mut DirectRunPlan, route: &DirectErrorRoutePlan) {
    match plan {
        DirectRunPlan::Agent {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::AiAgent {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::AiAgentLoop {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::Split {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::While {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::EmbedWorkflow {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::WaitForSignal {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::WaitForInstances {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::SetState {
            error_plan,
            next_plan,
            ..
        }
        | DirectRunPlan::GetState {
            error_plan,
            next_plan,
            ..
        } => {
            if error_plan.is_none() {
                *error_plan = Some(route.clone());
            }
            attach_error_route(next_plan, route);
        }
        DirectRunPlan::Error { error_plan, .. } => {
            if error_plan.is_none() {
                *error_plan = Some(route.clone());
            }
        }
        DirectRunPlan::Conditional {
            true_plan,
            false_plan,
            merge_plan,
            ..
        } => {
            attach_error_route(true_plan, route);
            attach_error_route(false_plan, route);
            if let Some(m) = merge_plan {
                attach_error_route(m, route);
            }
        }
        DirectRunPlan::BindExpr { next_plan, .. }
        | DirectRunPlan::Delay { next_plan, .. }
        | DirectRunPlan::Journal { next_plan, .. }
        | DirectRunPlan::Log { next_plan, .. } => {
            attach_error_route(next_plan, route);
        }
        DirectRunPlan::ParallelBranches {
            branches,
            merge_plan,
        } => {
            for br in branches {
                attach_error_route(br, route);
            }
            attach_error_route(merge_plan, route);
        }
        _ => {}
    }
}

// ============================================================================
// Direct Effect Step Lowering
// ============================================================================

fn lower_direct_step_with_cont<F>(
    b: &mut GraphBuilder<'_>,
    expr: &KExpr,
    binding_name: Option<&str>,
    env: &LispLowerEnv,
    cont: F,
) -> Result<DirectRunPlan, DirectCompileError>
where
    F: FnOnce(&mut GraphBuilder<'_>, PureExprIr) -> Result<DirectRunPlan, DirectCompileError>,
{
    match expr {
        KExpr::Effect(Effect::Agent(a)) => {
            let step_id = b.unique_step_id(a.id.as_deref().or(binding_name), "agent");
            let agent_id = b.map_agent_id(&a.agent_id);
            let (connection_id, connection_ref) =
                lower_connection_expr(a.connection.as_deref(), env)?;
            let input_mapping_val = lower_expr_map_to_json(&a.input, env)?;
            let input_mapping_id = b.alloc.alloc_mapping();
            b.mappings.push(DirectMappingManifest {
                id: input_mapping_id,
                step_id: step_id.clone(),
                step_type: "Agent".to_string(),
                purpose: "agent.inputMapping".to_string(),
                value: sort_json(input_mapping_val),
            });
            let timeout = a.timeout_ms.as_deref().and_then(|e| match &e.node {
                KExpr::Lit(Lit::Int(n)) if *n > 0 => Some(*n as u64),
                _ => None,
            });
            let effective_durable = b.durable && a.durable.unwrap_or(true);
            let agent_manifest_id = b.alloc.alloc_agent();
            let suspends = b
                .agent_catalog
                .is_some_and(|c| c.capability_suspends(&agent_id, &a.capability_id));
            let operation_scoped = b
                .agent_catalog
                .is_some_and(|c| c.is_operation_scoped(&agent_id, &a.capability_id));
            // A rate-limited capability retries more and waits longer by
            // default, as the plan's `agent_effective_max_retries` does.
            let rate_limited =
                agent_capability_rate_limited(b.agent_catalog, &agent_id, &a.capability_id);
            b.agents.push(DirectAgentManifest {
                id: agent_manifest_id,
                step_id: step_id.clone(),
                name: a.name.clone(),
                step_type: "Agent".to_string(),
                purpose: "agent.config".to_string(),
                agent_id: agent_id.clone(),
                capability_id: a.capability_id.clone(),
                connection_id,
                connection_ref,
                durable: effective_durable,
                rate_limited: agent_capability_rate_limited(
                    b.agent_catalog,
                    &agent_id,
                    &a.capability_id,
                ),
                is_workflow_agent: agent_capability_workflow_agent(
                    b.agent_catalog,
                    &agent_id,
                    &a.capability_id,
                ),
                child_run: agent_capability_child_run(b.agent_catalog, &agent_id, &a.capability_id),
                suspends,
                operation_scoped,
                input_mapping_id,
                required_inputs: required_agent_inputs(
                    b.agent_catalog,
                    &agent_id,
                    &a.capability_id,
                ),
                max_retries: a.max_retries,
                retry_delay: a.retry_delay_ms,
                timeout,
                timeout_step_id: None,
            });
            b.register_step(
                step_id.clone(),
                "Agent",
                a.name.clone(),
                json!({
                    "id": step_id,
                    "stepType": "Agent",
                    "agentId": agent_id,
                    "capabilityId": a.capability_id,
                }),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::Agent {
                step_id,
                agent_id: agent_manifest_id,
                agent_component_id: agent_id,
                input_mapping_id,
                durable_checkpoint: effective_durable,
                breakpoint: b.durable && a.breakpoint.unwrap_or(false),
                operation_scoped,
                max_retries: a.max_retries.unwrap_or(if rate_limited { 5 } else { 3 }),
                retry_delay_ms: a.retry_delay_ms.unwrap_or(if rate_limited {
                    2_000
                } else {
                    1_000
                }),
                rate_limit_budget_ms: b.rate_limit_budget_ms,
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Effect(Effect::AiAgent(a)) => lower_ai_agent_step(b, a, binding_name, env, cont),
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            let step_id = b.unique_step_id(e.id.as_deref().or(binding_name), "embed");
            let input_mapping_val = lower_expr_map_to_json(&e.input, env)?;
            let input_mapping_id = b.alloc.alloc_mapping();
            b.mappings.push(DirectMappingManifest {
                id: input_mapping_id,
                step_id: step_id.clone(),
                step_type: "EmbedWorkflow".to_string(),
                purpose: "embedWorkflow.inputMapping".to_string(),
                value: sort_json(input_mapping_val),
            });
            let timeout_ms = e.timeout_ms.as_deref().and_then(|t| match &t.node {
                KExpr::Lit(Lit::Int(n)) if *n > 0 => Some(*n as u64),
                _ => None,
            });
            let effective_durable = b.durable && e.durable.unwrap_or(true);
            let version_str = match e.child_version {
                LispChildVersion::Latest => "latest".to_string(),
                LispChildVersion::Specific(v) => v.get().to_string(),
            };
            let child_input = b
                .child_workflows
                .iter()
                .find(|c| c.step_id.as_deref() == Some(step_id.as_str()))
                .or_else(|| {
                    b.child_workflows
                        .iter()
                        .find(|c| c.workflow_id == e.child_workflow_id)
                })
                .ok_or_else(|| {
                    DirectCompileError::Component(format!(
                        "missing preloaded child Lisp workflow '{}' for step '{}'",
                        e.child_workflow_id, step_id
                    ))
                })?
                .clone();

            if b.child_stack.contains(&child_input.workflow_id) {
                return Err(DirectCompileError::Component(format!(
                    "circular child workflow embedding detected for '{}'",
                    child_input.workflow_id
                )));
            }
            b.child_stack.push(child_input.workflow_id.clone());
            let child_settings = settings_of(&child_input.workflow)?;
            let child_durable = child_settings.durable.unwrap_or(true);
            let (child_graph, child_plan) = lower_workflow_graph(
                &child_input.workflow,
                child_durable,
                child_settings.rate_limit_budget_ms,
                b.agent_id_map,
                b.agent_catalog,
                b.child_workflows,
                b.alloc,
                b.lowered_children,
                b.child_metadata,
                b.child_stack,
            )?;
            b.child_stack.pop();

            let child_features =
                analyze_lisp_workflow_features(&child_input.workflow, b.agent_id_map);
            let child_manifest_checksum = {
                let bytes =
                    serde_json::to_vec(&child_graph).map_err(DirectCompileError::Serialize)?;
                sha256_hex(&bytes)
            };
            b.lowered_children.push(DirectChildWorkflowGraphManifest {
                step_id: step_id.clone(),
                workflow_id: child_input.workflow_id.clone(),
                version_requested: version_str.clone(),
                version_resolved: child_input.version_resolved,
                graph: child_graph,
                feature_summary: child_features.clone(),
            });
            b.child_metadata
                .push(DirectChildWorkflowDependencyMetadata {
                    step_id: step_id.clone(),
                    workflow_id: child_input.workflow_id.clone(),
                    version_requested: version_str.clone(),
                    version_resolved: child_input.version_resolved,
                    manifest_checksum: child_manifest_checksum,
                    feature_summary: child_features,
                });

            let mut body = Map::new();
            body.insert("id".to_string(), Value::String(step_id.clone()));
            body.insert(
                "stepType".to_string(),
                Value::String("EmbedWorkflow".to_string()),
            );
            body.insert(
                "childWorkflowId".to_string(),
                Value::String(e.child_workflow_id.clone()),
            );
            body.insert("childVersion".to_string(), Value::String(version_str));
            if let Some(d) = e.durable {
                body.insert("durable".to_string(), Value::Bool(d));
            }
            if let Some(r) = e.max_retries {
                body.insert("maxRetries".to_string(), Value::from(r));
            }
            if let Some(d) = e.retry_delay_ms {
                body.insert("retryDelayMs".to_string(), Value::from(d));
            }
            if let Some(t) = timeout_ms {
                body.insert("timeoutMs".to_string(), Value::from(t));
            }
            b.register_step(
                step_id.clone(),
                "EmbedWorkflow",
                e.name.clone(),
                Value::Object(body),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::EmbedWorkflow {
                step_id,
                input_mapping_id,
                durable: effective_durable,
                breakpoint: b.durable && e.breakpoint.unwrap_or(false),
                max_retries: e.max_retries.unwrap_or(0),
                retry_delay_ms: e.retry_delay_ms.unwrap_or(1_000),
                timeout_ms,
                child_plan: Box::new(child_plan),
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Control(Control::Split(s)) => {
            let step_id = b.unique_step_id(s.id.as_deref().or(binding_name), "split");
            let coll_ir = expr_to_pure_ir(&s.collection.node, env, &HashSet::new())?;
            let split_id = b.alloc.alloc_split();
            let effective_durable = b.durable && s.durable.unwrap_or(true);
            let parallelism = s.parallelism.map(|p| match p {
                Parallelism::Bounded(n) => n.get(),
                Parallelism::Unlimited => 0,
            });
            let timeout_ms = s.timeout_ms.as_deref().and_then(|t| match &t.node {
                KExpr::Lit(Lit::Int(n)) if *n > 0 => Some(*n as u64),
                _ => None,
            });

            let mut cfg = Map::new();
            cfg.insert("value".to_string(), pure_ir_mapping_value(&coll_ir));
            if let Some(p) = parallelism {
                cfg.insert("parallelism".to_string(), Value::from(p));
            }
            if let Some(r) = s.max_retries {
                cfg.insert("maxRetries".to_string(), Value::from(r));
            }
            if let Some(d) = s.retry_delay_ms {
                cfg.insert("retryDelayMs".to_string(), Value::from(d));
            }
            if let Some(t) = timeout_ms {
                cfg.insert("timeoutMs".to_string(), Value::from(t));
            }
            cfg.insert("allowNull".to_string(), Value::Bool(true));
            cfg.insert("convertSingleValue".to_string(), Value::Bool(false));
            if let Some(bs) = s.batch_size {
                cfg.insert("batchSize".to_string(), Value::from(bs.get()));
            }

            b.splits.push(DirectSplitManifest {
                id: split_id,
                step_id: step_id.clone(),
                name: s.name.clone(),
                step_type: "Split".to_string(),
                purpose: "split.config".to_string(),
                durable: effective_durable,
                value: sort_json(Value::Object(cfg)),
                input_schema: sort_json(serialize_schema_map(&s.input_schema)),
                output_schema: sort_json(serialize_schema_map(&s.output_schema)),
            });

            let mut sub_env = LispLowerEnv::default();
            sub_env.pure_irs.insert(
                s.item_var.node.clone(),
                PureExprIr::Ref {
                    path: "data".to_string(),
                },
            );
            if let Some(idx) = &s.index_var {
                sub_env.pure_irs.insert(
                    idx.node.clone(),
                    PureExprIr::Ref {
                        path: "variables._index".to_string(),
                    },
                );
            }
            let sub_env = capturing_env(env, sub_env);
            let (sub_graph, nested_plan) = lower_nested_subgraph(
                &s.body.node,
                &sub_env,
                b.durable,
                b.rate_limit_budget_ms,
                b.agent_id_map,
                b.agent_catalog,
                b.child_workflows,
                b.alloc,
                b.lowered_children,
                b.child_metadata,
                b.child_stack,
            )?;

            if let Some(captured) = captured_variables(env, &sub_graph)
                && let Some(split) = b.splits.iter_mut().find(|split| split.id == split_id)
                && let Value::Object(cfg) = &mut split.value
            {
                cfg.insert("variables".to_string(), captured);
                split.value = sort_json(Value::Object(std::mem::take(cfg)));
            }
            b.register_step(
                step_id.clone(),
                "Split",
                s.name.clone(),
                json!({ "id": step_id, "stepType": "Split" }),
                vec![DirectNestedGraphManifest {
                    role: "split.subgraph".to_string(),
                    graph: Box::new(sub_graph),
                }],
            );
            let results = PureExprIr::Ref {
                path: format!("steps.{step_id}.outputs"),
            };
            let next_plan = cont(b, results)?;
            let parallel_window = match s.parallelism {
                _ if sequential_effects() => None,
                Some(Parallelism::Bounded(n)) if n.get() > 1 => Some(n.get()),
                Some(Parallelism::Unlimited) => Some(16),
                _ => None,
            };
            Ok(DirectRunPlan::Split {
                step_id,
                split_id,
                durable: effective_durable,
                breakpoint: b.durable && s.breakpoint.unwrap_or(false),
                max_retries: s.max_retries.unwrap_or(0),
                retry_delay_ms: s.retry_delay_ms.unwrap_or(1_000),
                dont_stop_on_failed: false,
                parallel_window,
                nested_plan: Box::new(nested_plan),
                next_plan: Box::new(next_plan),
                error_plan: None,
                timeout_ms,
            })
        }
        KExpr::Control(Control::While(w)) => {
            let step_id = b.unique_step_id(w.id.as_deref().or(binding_name), "while");
            let while_id = b.alloc.alloc_while();
            let timeout_ms = w.timeout_ms.as_deref().and_then(|t| match &t.node {
                KExpr::Lit(Lit::Int(n)) if *n > 0 => Some(*n as u64),
                _ => None,
            });
            let mut loop_env = env.clone();
            loop_env.pure_irs.insert(
                w.prev_var.node.clone(),
                PureExprIr::Ref {
                    path: "loop.outputs".to_string(),
                },
            );
            if let Some(idx) = &w.index_var {
                loop_env.pure_irs.insert(
                    idx.node.clone(),
                    PureExprIr::Ref {
                        path: "loop.index".to_string(),
                    },
                );
            }
            let cond_ir = expr_to_pure_ir(&w.condition.node, &loop_env, &HashSet::new())?;
            let mut cfg = Map::new();
            if let Some(m) = w.max_iterations {
                cfg.insert("maxIterations".to_string(), Value::from(m.get()));
            }
            if let Some(t) = timeout_ms {
                cfg.insert("timeoutMs".to_string(), Value::from(t));
            }
            b.whiles.push(DirectWhileManifest {
                id: while_id,
                step_id: step_id.clone(),
                name: w.name.clone(),
                step_type: "While".to_string(),
                purpose: "while.config".to_string(),
                value: sort_json(Value::Object(cfg)),
                condition: pure_expr_condition_json(&cond_ir),
            });
            let mut own = LispLowerEnv::default();
            for name in
                std::iter::once(&w.prev_var.node).chain(w.index_var.as_ref().map(|i| &i.node))
            {
                if let Some(ir) = loop_env.pure_irs.get(name) {
                    own.pure_irs.insert(name.clone(), ir.clone());
                }
            }
            let body_env = capturing_env(env, own);
            let (sub_graph, nested_plan) = lower_nested_subgraph(
                &w.body.node,
                &body_env,
                b.durable,
                b.rate_limit_budget_ms,
                b.agent_id_map,
                b.agent_catalog,
                b.child_workflows,
                b.alloc,
                b.lowered_children,
                b.child_metadata,
                b.child_stack,
            )?;
            if let Some(captured) = captured_variables(env, &sub_graph)
                && let Some(entry) = b.whiles.iter_mut().find(|entry| entry.id == while_id)
                && let Value::Object(cfg) = &mut entry.value
            {
                cfg.insert("variables".to_string(), captured);
                entry.value = sort_json(Value::Object(std::mem::take(cfg)));
            }
            b.register_step(
                step_id.clone(),
                "While",
                w.name.clone(),
                json!({ "id": step_id, "stepType": "While" }),
                vec![DirectNestedGraphManifest {
                    role: "while.subgraph".to_string(),
                    graph: Box::new(sub_graph),
                }],
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs.outputs"),
                },
            )?;
            Ok(DirectRunPlan::While {
                step_id,
                while_id,
                durable: b.durable,
                breakpoint: b.durable && w.breakpoint.unwrap_or(false),
                nested_plan: Box::new(nested_plan),
                next_plan: Box::new(next_plan),
                error_plan: None,
                timeout_ms,
            })
        }
        KExpr::Await(Await::Delay(d)) => {
            let step_id = b.unique_step_id(d.id.as_deref().or(binding_name), "delay");
            let dur_ir = expr_to_pure_ir(&d.duration_ms.node, env, &HashSet::new())?;
            let delay_id = b.alloc.alloc_delay();
            b.delays.push(DirectDelayManifest {
                id: delay_id,
                step_id: step_id.clone(),
                name: d.name.clone(),
                step_type: "Delay".to_string(),
                purpose: "delay.config".to_string(),
                durable: b.durable,
                duration_ms: sort_json(pure_ir_mapping_value(&dur_ir)),
            });
            b.register_step(
                step_id.clone(),
                "Delay",
                d.name.clone(),
                json!({ "id": step_id, "stepType": "Delay" }),
                Vec::new(),
            );
            let next_plan = cont(b, PureExprIr::Lit { value: Value::Null })?;
            Ok(DirectRunPlan::Delay {
                step_id,
                delay_id,
                durable: b.durable,
                breakpoint: b.durable && d.breakpoint.unwrap_or(false),
                next_plan: Box::new(next_plan),
            })
        }
        KExpr::Effect(Effect::Journal(j)) => {
            let step_id = b.unique_step_id(
                j.id.as_deref().or(binding_name),
                match j.kind {
                    JournalKind::Now => "now",
                    _ => "rand",
                },
            );
            b.register_step(
                step_id.clone(),
                "Journal",
                j.name.clone(),
                json!({
                    "id": step_id,
                    "stepType": "Journal",
                    "kind": j.kind.step_kind(),
                }),
                Vec::new(),
            );
            let raw = PureExprIr::Ref {
                path: format!("steps.{step_id}.outputs"),
            };
            let value = match j.kind {
                JournalKind::Now => raw,
                JournalKind::Rand => PureExprIr::Call {
                    op: PureExprOp::JournalRandDouble,
                    args: vec![raw],
                },
                JournalKind::RandomUuid => PureExprIr::Call {
                    op: PureExprOp::JournalRandomUuid,
                    args: vec![raw],
                },
                JournalKind::RandInt => {
                    let bound = j
                        .bound
                        .as_deref()
                        .expect("`wf/rand-int` always carries its bound");
                    PureExprIr::Call {
                        op: PureExprOp::JournalRandInt,
                        args: vec![raw, expr_to_pure_ir(&bound.node, env, &HashSet::new())?],
                    }
                }
            };
            let next_plan = cont(b, value)?;
            Ok(DirectRunPlan::Journal {
                step_id,
                random: j.kind != JournalKind::Now,
                checkpoint: b.durable,
                breakpoint: b.durable && j.breakpoint.unwrap_or(false),
                next_plan: Box::new(next_plan),
            })
        }
        KExpr::Await(Await::WaitForSignal(w)) => {
            let step_id = b.unique_step_id(w.id.as_deref().or(binding_name), "wait_signal");
            let mut body = Map::new();
            body.insert("id".to_string(), Value::String(step_id.clone()));
            body.insert(
                "stepType".to_string(),
                Value::String("WaitForSignal".to_string()),
            );
            if let Some(t) = &w.timeout_ms {
                let ir = expr_to_pure_ir(&t.node, env, &HashSet::new())?;
                body.insert("timeoutMs".to_string(), pure_ir_mapping_value(&ir));
            }
            if !w.response_schema.is_empty() {
                body.insert(
                    "responseSchema".to_string(),
                    serialize_schema_map(&w.response_schema),
                );
            }
            if let Some(act) = &w.action {
                body.insert("action".to_string(), lower_wait_action_json(act, env)?);
            }
            let mut nested_graphs = Vec::new();
            let on_wait_plan = if let Some(ow) = &w.on_wait {
                let mut ow_env = env.clone();
                ow_env.pure_irs.insert(
                    ow.signal_var.node.clone(),
                    PureExprIr::Ref {
                        path: "variables._signal_id".to_string(),
                    },
                );
                let (ow_graph, ow_plan) = lower_nested_subgraph(
                    &ow.body.node,
                    &ow_env,
                    b.durable,
                    b.rate_limit_budget_ms,
                    b.agent_id_map,
                    b.agent_catalog,
                    b.child_workflows,
                    b.alloc,
                    b.lowered_children,
                    b.child_metadata,
                    b.child_stack,
                )?;
                nested_graphs.push(DirectNestedGraphManifest {
                    role: "waitForSignal.onWait".to_string(),
                    graph: Box::new(ow_graph),
                });
                Some(Box::new(ow_plan))
            } else {
                None
            };
            b.register_step(
                step_id.clone(),
                "WaitForSignal",
                w.name.clone(),
                Value::Object(body),
                nested_graphs,
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::WaitForSignal {
                step_id,
                breakpoint: b.durable && w.breakpoint.unwrap_or(false),
                on_wait_plan,
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Await(Await::WaitForInstances(w)) => {
            let step_id = b.unique_step_id(w.id.as_deref().or(binding_name), "wait_instances");
            let ids_ir = expr_to_pure_ir(&w.instance_ids.node, env, &HashSet::new())?;
            let mut body = Map::new();
            body.insert("id".to_string(), Value::String(step_id.clone()));
            body.insert(
                "stepType".to_string(),
                Value::String("WaitForInstances".to_string()),
            );
            body.insert("instanceIds".to_string(), pure_ir_mapping_value(&ids_ir));
            body.insert(
                "mode".to_string(),
                Value::String(w.mode.as_str().to_string()),
            );
            if let Some(d) = &w.deadline_ms {
                let d_ir = expr_to_pure_ir(&d.node, env, &HashSet::new())?;
                body.insert("timeoutMs".to_string(), pure_ir_mapping_value(&d_ir));
            }
            b.register_step(
                step_id.clone(),
                "WaitForInstances",
                w.name.clone(),
                Value::Object(body),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::WaitForInstances {
                step_id,
                breakpoint: b.durable && w.breakpoint.unwrap_or(false),
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Effect(Effect::SetState(s)) => {
            let step_id = b.unique_step_id(s.id.as_deref().or(binding_name), "set_state");
            let values_json = lower_expr_map_to_json(&s.values, env)?;
            b.register_step(
                step_id.clone(),
                "SetState",
                s.name.clone(),
                json!({
                    "id": step_id,
                    "stepType": "SetState",
                    "values": values_json,
                }),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::SetState {
                step_id,
                breakpoint: b.durable && s.breakpoint.unwrap_or(false),
                mode: DirectStateMode::default(),
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Effect(Effect::GetState(g)) => {
            let step_id = b.unique_step_id(g.id.as_deref().or(binding_name), "get_state");
            b.register_step(
                step_id.clone(),
                "GetState",
                g.name.clone(),
                json!({
                    "id": step_id,
                    "stepType": "GetState",
                }),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::GetState {
                step_id,
                breakpoint: b.durable && g.breakpoint.unwrap_or(false),
                mode: DirectStateMode::default(),
                next_plan: Box::new(next_plan),
                error_plan: None,
            })
        }
        KExpr::Effect(Effect::Log(l)) => {
            let step_id = b.unique_step_id(l.id.as_deref().or(binding_name), "log");
            let log_id = b.alloc.alloc_log();
            let message = match &l.message.node {
                KExpr::Lit(Lit::Str(s)) => s.clone(),
                other => render(other),
            };
            let level = match l.level {
                LispLogLevel::Debug => "debug",
                LispLogLevel::Info => "info",
                LispLogLevel::Warning => "warn",
                LispLogLevel::Error => "error",
            };
            let mut val = Map::new();
            val.insert("id".to_string(), Value::String(step_id.clone()));
            val.insert("stepType".to_string(), Value::String("Log".to_string()));
            val.insert("level".to_string(), Value::String(level.to_string()));
            val.insert("message".to_string(), Value::String(message));
            if !l.context.is_empty() {
                val.insert(
                    "context".to_string(),
                    lower_expr_map_to_json(&l.context, env)?,
                );
            }
            b.logs.push(DirectLogManifest {
                id: log_id,
                step_id: step_id.clone(),
                name: l.name.clone(),
                step_type: "Log".to_string(),
                purpose: "log.config".to_string(),
                value: sort_json(Value::Object(val.clone())),
            });
            b.register_step(
                step_id.clone(),
                "Log",
                l.name.clone(),
                Value::Object(val),
                Vec::new(),
            );
            let next_plan = cont(
                b,
                PureExprIr::Ref {
                    path: format!("steps.{step_id}.outputs"),
                },
            )?;
            Ok(DirectRunPlan::Log {
                step_id,
                log_id,
                breakpoint: b.durable && l.breakpoint.unwrap_or(false),
                next_plan: Box::new(next_plan),
            })
        }
        KExpr::Effect(Effect::Fail(e)) => lower_error_step(b, e, binding_name, env),
        other => Err(DirectCompileError::Component(format!(
            "unexpected non-step expression in direct step lowering: {}",
            render(other)
        ))),
    }
}

fn lower_error_step(
    b: &mut GraphBuilder<'_>,
    e: &runtara_dsl::lisp_steps::model::ErrorExpr<KExpr>,
    binding_name: Option<&str>,
    env: &LispLowerEnv,
) -> Result<DirectRunPlan, DirectCompileError> {
    let category = match e.category {
        ErrorCategory::Transient => "transient",
        ErrorCategory::Permanent => "permanent",
    };
    let severity = match e.severity.unwrap_or_default() {
        ErrorSeverity::Info => "info",
        ErrorSeverity::Warning => "warning",
        ErrorSeverity::Error => "error",
        ErrorSeverity::Critical => "critical",
    };

    // Inside an active `try`, `fail` runs the handler directly with `error_var`
    // bound to the structured error map. The handler lowers in the outer env, so a
    // `fail` in it goes to the outer `try`.
    // A future's error re-raised at its deref (`kernel::RETHROW_CODE`): the error map is the
    // one the future failed with.
    let rethrown = if e.code == runtara_dsl::lisp_steps::kernel::RETHROW_CODE {
        let error = e.context.get("error").ok_or_else(|| {
            DirectCompileError::Component(
                "a re-raised future error names the error it re-raises".to_string(),
            )
        })?;
        Some(expr_to_pure_ir(&error.node, env, &HashSet::new())?)
    } else {
        None
    };
    // Inside a `try` the step is routed to the handler (`attach_error_route`), as a
    // failed agent is, so the rest of the try's body does not run.
    let step_id = b.unique_step_id(e.id.as_deref().or(binding_name), "error");
    let error_id = b.alloc.alloc_error();
    let message = match &e.message.node {
        KExpr::Lit(Lit::Str(s)) => s.clone(),
        other => render(other),
    };
    let mut val = Map::new();
    val.insert("id".to_string(), Value::String(step_id.clone()));
    val.insert("stepType".to_string(), Value::String("Error".to_string()));
    val.insert("code".to_string(), Value::String(e.code.clone()));
    val.insert("message".to_string(), Value::String(message));
    val.insert("category".to_string(), Value::String(category.to_string()));
    val.insert("severity".to_string(), Value::String(severity.to_string()));
    if let Some(error) = &rethrown {
        val.insert("rethrow".to_string(), pure_ir_mapping_value(error));
    } else if !e.context.is_empty() {
        val.insert(
            "context".to_string(),
            lower_expr_map_to_json(&e.context, env)?,
        );
    }
    b.errors.push(DirectErrorManifest {
        id: error_id,
        step_id: step_id.clone(),
        name: e.name.clone(),
        step_type: "Error".to_string(),
        purpose: "error.config".to_string(),
        value: sort_json(Value::Object(val.clone())),
    });
    b.register_step(
        step_id.clone(),
        "Error",
        e.name.clone(),
        Value::Object(val),
        Vec::new(),
    );
    Ok(DirectRunPlan::Error {
        step_id,
        error_id,
        breakpoint: b.durable && e.breakpoint.unwrap_or(false),
        error_plan: None,
    })
}

fn lower_ai_agent_step<F>(
    b: &mut GraphBuilder<'_>,
    a: &runtara_dsl::lisp_steps::model::AiAgentExpr<KExpr>,
    binding_name: Option<&str>,
    env: &LispLowerEnv,
    cont: F,
) -> Result<DirectRunPlan, DirectCompileError>
where
    F: FnOnce(&mut GraphBuilder<'_>, PureExprIr) -> Result<DirectRunPlan, DirectCompileError>,
{
    let step_id = b.unique_step_id(a.id.as_deref().or(binding_name), "ai_agent");
    let (connection_id, connection_ref) = lower_connection_expr(a.connection.as_deref(), env)?;
    let effective_durable = b.durable && a.durable.unwrap_or(true);

    let mut mapping = Map::new();
    let sys_ir = expr_to_pure_ir(&a.system.node, env, &HashSet::new())?;
    let user_ir = expr_to_pure_ir(&a.user.node, env, &HashSet::new())?;
    mapping.insert("system_prompt".to_string(), pure_ir_mapping_value(&sys_ir));
    mapping.insert("user_prompt".to_string(), pure_ir_mapping_value(&user_ir));
    if !a.output_schema.is_empty() {
        let json_schema = lisp_schema_to_json_schema(&a.output_schema);
        mapping.insert(
            "output_schema".to_string(),
            json!({ "valueType": "immediate", "value": json_schema }),
        );
    }
    if let Some(model) = &a.model {
        let ir = expr_to_pure_ir(&model.node, env, &HashSet::new())?;
        mapping.insert("model".to_string(), pure_ir_mapping_value(&ir));
    }
    if let Some(temp) = &a.temperature {
        let ir = expr_to_pure_ir(&temp.node, env, &HashSet::new())?;
        mapping.insert("temperature".to_string(), pure_ir_mapping_value(&ir));
    }
    if let Some(mt) = &a.max_tokens {
        let ir = expr_to_pure_ir(&mt.node, env, &HashSet::new())?;
        mapping.insert("max_tokens".to_string(), pure_ir_mapping_value(&ir));
    }
    if let Some(tt) = a.turn_timeout_ms {
        mapping.insert(
            "timeout_ms".to_string(),
            json!({ "valueType": "immediate", "value": tt }),
        );
    }

    // A step whose name does not begin with `_`, and that asks for no shape of
    // answer, says its answer to the run's conversation as it is written.
    let named = a
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&step_id);
    if !named.trim_start().starts_with('_') && a.output_schema.is_empty() {
        mapping.insert(
            "stream".to_string(),
            json!({ "valueType": "immediate", "value": true }),
        );
    }

    let is_loop = !a.tools.is_empty() || a.memory.is_some() || !a.mcp.is_empty();
    let capability_id = if is_loop {
        "chat-turn"
    } else {
        "chat-completion"
    };

    let mut tool_defs: Vec<Value> = Vec::new();
    let mut tool_plans: Vec<DirectAiToolPlan> = Vec::new();

    if is_loop {
        for (tool_name, tool) in &a.tools {
            let tid = b.fresh_id(&format!("{step_id}_tool_{tool_name}"));
            match tool {
                LispAiTool::Agent {
                    description,
                    agent_id,
                    capability_id: tcap,
                    connection,
                    fixed_inputs,
                    max_retries,
                    retry_delay_ms,
                    timeout_ms,
                } => {
                    let comp_id = b.map_agent_id(agent_id);
                    let (tcid, tcref) = lower_connection_expr(connection.as_deref(), env)?;
                    let fixed_mapping_id = if fixed_inputs.is_empty() {
                        None
                    } else {
                        let mid = b.alloc.alloc_mapping();
                        b.mappings.push(DirectMappingManifest {
                            id: mid,
                            step_id: tid.clone(),
                            step_type: "Agent".to_string(),
                            purpose: "agent.inputMapping".to_string(),
                            value: sort_json(lower_expr_map_to_json(fixed_inputs, env)?),
                        });
                        Some(mid)
                    };
                    let tool_timeout = timeout_ms.as_deref().and_then(|t| match t.node {
                        KExpr::Lit(Lit::Int(n)) if n > 0 => Some(n as u64),
                        _ => None,
                    });
                    let tool_agent_id = b.alloc.alloc_agent();
                    b.agents.push(DirectAgentManifest {
                        id: tool_agent_id,
                        step_id: tid.clone(),
                        name: description.clone(),
                        step_type: "Agent".to_string(),
                        purpose: "agent.config".to_string(),
                        agent_id: comp_id.clone(),
                        capability_id: tcap.clone(),
                        connection_id: tcid,
                        connection_ref: tcref,
                        durable: effective_durable,
                        rate_limited: agent_capability_rate_limited(
                            b.agent_catalog,
                            &comp_id,
                            tcap,
                        ),
                        is_workflow_agent: agent_capability_workflow_agent(
                            b.agent_catalog,
                            &comp_id,
                            tcap,
                        ),
                        child_run: agent_capability_child_run(b.agent_catalog, &comp_id, tcap),
                        suspends: b
                            .agent_catalog
                            .is_some_and(|c| c.capability_suspends(&comp_id, tcap)),
                        operation_scoped: b
                            .agent_catalog
                            .is_some_and(|c| c.is_operation_scoped(&comp_id, tcap)),
                        input_mapping_id: fixed_mapping_id.unwrap_or(0),
                        required_inputs: required_agent_inputs(b.agent_catalog, &comp_id, tcap),
                        max_retries: *max_retries,
                        retry_delay: *retry_delay_ms,
                        timeout: tool_timeout,
                        timeout_step_id: None,
                    });
                    b.register_step(
                        tid.clone(),
                        "Agent",
                        description.clone(),
                        json!({ "id": tid, "stepType": "Agent" }),
                        Vec::new(),
                    );
                    tool_defs.push(build_agent_tool_def(
                        tool_name,
                        description.as_deref(),
                        b.agent_catalog,
                        &comp_id,
                        tcap,
                        fixed_inputs.keys().cloned().collect(),
                    ));
                    tool_plans.push(DirectAiToolPlan::Agent {
                        agent_id: tool_agent_id,
                        agent_component_id: comp_id,
                        step_id: tid,
                        durable: effective_durable,
                        label: tool_name.clone(),
                        timeout_ms: tool_timeout,
                        fixed_mapping_id,
                    });
                }
                LispAiTool::EmbedWorkflow {
                    description,
                    child_workflow_id,
                    child_version,
                    fixed_inputs,
                    timeout_ms,
                    ..
                } => {
                    let fixed_mapping_id = if fixed_inputs.is_empty() {
                        None
                    } else {
                        let mid = b.alloc.alloc_mapping();
                        b.mappings.push(DirectMappingManifest {
                            id: mid,
                            step_id: tid.clone(),
                            step_type: "EmbedWorkflow".to_string(),
                            purpose: "embedWorkflow.inputMapping".to_string(),
                            value: sort_json(lower_expr_map_to_json(fixed_inputs, env)?),
                        });
                        Some(mid)
                    };
                    let tool_timeout = timeout_ms.as_deref().and_then(|t| match t.node {
                        KExpr::Lit(Lit::Int(n)) if n > 0 => Some(n as u64),
                        _ => None,
                    });
                    let child_input = b
                        .child_workflows
                        .iter()
                        .find(|c| c.workflow_id == *child_workflow_id)
                        .ok_or_else(|| {
                            DirectCompileError::Component(format!(
                                "missing preloaded child workflow '{child_workflow_id}' for AI tool '{tool_name}'"
                            ))
                        })?
                        .clone();
                    let version_str = match child_version {
                        LispChildVersion::Latest => "latest".to_string(),
                        LispChildVersion::Specific(v) => v.get().to_string(),
                    };
                    let child_settings = settings_of(&child_input.workflow)?;
                    let (child_graph, child_plan) = lower_workflow_graph(
                        &child_input.workflow,
                        child_settings.durable.unwrap_or(true),
                        child_settings.rate_limit_budget_ms,
                        b.agent_id_map,
                        b.agent_catalog,
                        b.child_workflows,
                        b.alloc,
                        b.lowered_children,
                        b.child_metadata,
                        b.child_stack,
                    )?;
                    let child_features =
                        analyze_lisp_workflow_features(&child_input.workflow, b.agent_id_map);
                    let child_checksum = sha256_hex(
                        &serde_json::to_vec(&child_graph).map_err(DirectCompileError::Serialize)?,
                    );
                    b.lowered_children.push(DirectChildWorkflowGraphManifest {
                        step_id: tid.clone(),
                        workflow_id: child_input.workflow_id.clone(),
                        version_requested: version_str.clone(),
                        version_resolved: child_input.version_resolved,
                        graph: child_graph,
                        feature_summary: child_features.clone(),
                    });
                    b.child_metadata
                        .push(DirectChildWorkflowDependencyMetadata {
                            step_id: tid.clone(),
                            workflow_id: child_input.workflow_id.clone(),
                            version_requested: version_str,
                            version_resolved: child_input.version_resolved,
                            manifest_checksum: child_checksum,
                            feature_summary: child_features,
                        });
                    b.register_step(
                        tid.clone(),
                        "EmbedWorkflow",
                        description.clone(),
                        json!({ "id": tid, "stepType": "EmbedWorkflow" }),
                        Vec::new(),
                    );
                    let mut params_schema = child_input.workflow.inputs.clone();
                    for k in fixed_inputs.keys() {
                        params_schema.remove(k);
                    }
                    tool_defs.push(json!({
                        "name": tool_name,
                        "description": description.as_deref()
                            .or(child_input.workflow.description.as_deref())
                            .unwrap_or(&child_input.workflow.name),
                        "parameters": lisp_schema_to_json_schema(&params_schema),
                    }));
                    tool_plans.push(DirectAiToolPlan::Embed {
                        step_id: tid,
                        input_mapping_id: fixed_mapping_id.unwrap_or(0),
                        label: tool_name.clone(),
                        durable: effective_durable,
                        timeout_ms: tool_timeout,
                        fixed_mapping_id,
                        child_plan: Box::new(child_plan),
                    });
                }
                LispAiTool::WaitForSignal {
                    description,
                    timeout_ms,
                    response_schema,
                    action,
                } => {
                    let mut body = Map::new();
                    body.insert("id".to_string(), Value::String(tid.clone()));
                    body.insert(
                        "stepType".to_string(),
                        Value::String("WaitForSignal".to_string()),
                    );
                    if let Some(t) = timeout_ms {
                        let ir = expr_to_pure_ir(&t.node, env, &HashSet::new())?;
                        body.insert("timeoutMs".to_string(), pure_ir_mapping_value(&ir));
                    }
                    if !response_schema.is_empty() {
                        body.insert(
                            "responseSchema".to_string(),
                            serialize_schema_map(response_schema),
                        );
                    }
                    if let Some(act) = action {
                        body.insert("action".to_string(), lower_wait_action_json(act, env)?);
                    }
                    b.register_step(
                        tid.clone(),
                        "WaitForSignal",
                        description.clone(),
                        Value::Object(body),
                        Vec::new(),
                    );
                    tool_defs.push(json!({
                        "name": tool_name,
                        "description": description.as_deref().unwrap_or("Wait for external input"),
                        "parameters": { "type": "object", "properties": {} },
                    }));
                    tool_plans.push(DirectAiToolPlan::Wait {
                        step_id: tid,
                        label: tool_name.clone(),
                    });
                }
            }
        }
        mapping.insert(
            "tools".to_string(),
            json!({ "valueType": "immediate", "value": tool_defs }),
        );
    }

    let input_mapping_id = b.alloc.alloc_mapping();
    b.mappings.push(DirectMappingManifest {
        id: input_mapping_id,
        step_id: step_id.clone(),
        step_type: "AiAgent".to_string(),
        purpose: "agent.inputMapping".to_string(),
        value: sort_json(Value::Object(mapping)),
    });
    let ai_agent_manifest_id = b.alloc.alloc_agent();
    b.agents.push(DirectAgentManifest {
        id: ai_agent_manifest_id,
        step_id: step_id.clone(),
        name: a.name.clone(),
        step_type: "AiAgent".to_string(),
        purpose: "agent.config".to_string(),
        agent_id: "ai-tools".to_string(),
        capability_id: capability_id.to_string(),
        connection_id: connection_id.clone(),
        connection_ref: connection_ref.clone(),
        durable: effective_durable,
        rate_limited: agent_capability_rate_limited(b.agent_catalog, "ai-tools", capability_id),
        is_workflow_agent: false,
        child_run: None,
        suspends: false,
        operation_scoped: false,
        input_mapping_id,
        required_inputs: required_agent_inputs(b.agent_catalog, "ai-tools", capability_id),
        max_retries: a.max_retries,
        retry_delay: a.retry_delay_ms,
        timeout: None,
        timeout_step_id: None,
    });

    let memory_plan = if let Some(mem) = &a.memory {
        let conv_ir = expr_to_pure_ir(&mem.conversation_id.node, env, &HashSet::new())?;
        let conv_mapping_id = b.alloc.alloc_mapping();
        b.mappings.push(DirectMappingManifest {
            id: conv_mapping_id,
            step_id: step_id.clone(),
            step_type: "AiAgent".to_string(),
            purpose: "memory.conversation".to_string(),
            value: sort_json(json!({ "conversation_id": pure_ir_mapping_value(&conv_ir) })),
        });
        let mem_agent = b.map_agent_id(&mem.agent_id);
        let (mcid, mcref) = lower_connection_expr(mem.connection.as_deref(), env)?;
        let load_agent_id = b.alloc.alloc_agent();
        let save_agent_id = b.alloc.alloc_agent();
        for (aid, purpose, cap) in [
            (load_agent_id, "memory.load", "load-memory"),
            (save_agent_id, "memory.save", "save-memory"),
        ] {
            b.agents.push(DirectAgentManifest {
                id: aid,
                step_id: step_id.clone(),
                name: None,
                step_type: "AiAgent".to_string(),
                purpose: purpose.to_string(),
                agent_id: mem_agent.clone(),
                capability_id: cap.to_string(),
                connection_id: mcid.clone(),
                connection_ref: mcref.clone(),
                durable: effective_durable,
                rate_limited: false,
                is_workflow_agent: false,
                child_run: None,
                suspends: b
                    .agent_catalog
                    .is_some_and(|c| c.capability_suspends(&mem_agent, cap)),
                operation_scoped: b
                    .agent_catalog
                    .is_some_and(|c| c.is_operation_scoped(&mem_agent, cap)),
                input_mapping_id: conv_mapping_id,
                required_inputs: Vec::new(),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                timeout_step_id: None,
            });
        }
        let max_messages = mem
            .compaction
            .as_ref()
            .and_then(|c| c.max_messages)
            .map(|n| n.get())
            .unwrap_or(50);
        let summarize = if mem
            .compaction
            .as_ref()
            .and_then(|c| c.strategy)
            .is_some_and(|s| matches!(s, LispCompactionStrategy::Summarize))
        {
            let sum_id = b.alloc.alloc_agent();
            b.agents.push(DirectAgentManifest {
                id: sum_id,
                step_id: step_id.clone(),
                name: None,
                step_type: "AiAgent".to_string(),
                purpose: "memory.summarize".to_string(),
                agent_id: "ai-tools".to_string(),
                capability_id: "summarize-memory".to_string(),
                connection_id,
                connection_ref,
                durable: effective_durable,
                rate_limited: false,
                is_workflow_agent: false,
                child_run: None,
                suspends: false,
                operation_scoped: false,
                input_mapping_id: conv_mapping_id,
                required_inputs: Vec::new(),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                timeout_step_id: None,
            });
            Some(DirectAiSummarizePlan {
                agent_id: sum_id,
                agent_component_id: "ai-tools".to_string(),
            })
        } else {
            None
        };
        Some(DirectAiMemoryPlan {
            step_id: step_id.clone(),
            durable: effective_durable,
            timeout_ms: None,
            load_agent_id,
            save_agent_id,
            agent_component_id: mem_agent,
            conversation_mapping_id: conv_mapping_id,
            max_messages,
            summarize,
        })
    } else {
        None
    };

    b.register_step(
        step_id.clone(),
        "AiAgent",
        a.name.clone(),
        json!({ "id": step_id, "stepType": "AiAgent" }),
        Vec::new(),
    );

    let next_plan = cont(
        b,
        PureExprIr::Ref {
            path: format!("steps.{step_id}.outputs"),
        },
    )?;

    if is_loop {
        Ok(DirectRunPlan::AiAgentLoop {
            step_id,
            agent_id: ai_agent_manifest_id,
            agent_component_id: "ai-tools".to_string(),
            input_mapping_id,
            durable_checkpoint: effective_durable,
            breakpoint: b.durable && a.breakpoint.unwrap_or(false),
            max_iterations: a.max_iterations.map(|n| n.get()).unwrap_or(10),
            tools: tool_plans,
            memory: memory_plan,
            max_retries: a.max_retries.unwrap_or(0),
            retry_delay_ms: a.retry_delay_ms.unwrap_or(1_000),
            rate_limit_budget_ms: b.rate_limit_budget_ms,
            next_plan: Box::new(next_plan),
            error_plan: None,
        })
    } else {
        Ok(DirectRunPlan::AiAgent {
            step_id,
            agent_id: ai_agent_manifest_id,
            agent_component_id: "ai-tools".to_string(),
            input_mapping_id,
            durable_checkpoint: effective_durable,
            breakpoint: b.durable && a.breakpoint.unwrap_or(false),
            max_retries: a.max_retries.unwrap_or(0),
            retry_delay_ms: a.retry_delay_ms.unwrap_or(1_000),
            rate_limit_budget_ms: b.rate_limit_budget_ms,
            next_plan: Box::new(next_plan),
            error_plan: None,
        })
    }
}

pub(crate) fn build_agent_tool_def(
    tool_name: &str,
    description: Option<&str>,
    catalog: Option<&AgentCatalog>,
    agent_id: &str,
    capability_id: &str,
    fixed_keys: HashSet<String>,
) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut desc = description.map(str::to_string);
    if let Some(cap) = catalog.and_then(|c| c.capability(agent_id, capability_id)) {
        if desc.is_none()
            && let Some(cap_desc) = &cap.description
            && !cap_desc.is_empty()
        {
            desc = Some(cap_desc.clone());
        }
        for input in &cap.inputs {
            if input.name == "_connection" || fixed_keys.contains(&input.name) {
                continue;
            }
            let mut prop = Map::new();
            prop.insert(
                "type".to_string(),
                Value::String(match input.type_name.as_str() {
                    "integer" => "integer".to_string(),
                    "number" => "number".to_string(),
                    "boolean" => "boolean".to_string(),
                    "array" => "array".to_string(),
                    "object" => "object".to_string(),
                    _ => "string".to_string(),
                }),
            );
            if let Some(d) = &input.description {
                prop.insert("description".to_string(), Value::String(d.clone()));
            }
            properties.insert(input.name.clone(), Value::Object(prop));
            if input.required {
                required.push(Value::String(input.name.clone()));
            }
        }
    }
    json!({
        "name": tool_name,
        "description": desc.unwrap_or_else(|| format!("{agent_id}/{capability_id}")),
        "parameters": {
            "type": "object",
            "properties": properties,
            "required": required,
        }
    })
}

// ============================================================================
// Pure Expression Lowering (`KExpr` -> `PureExprIr`)
// ============================================================================

fn pure_ir_mapping_value(ir: &PureExprIr) -> Value {
    json!({
        "valueType": "expr",
        "expr": ir,
    })
}

fn pure_expr_condition_json(ir: &PureExprIr) -> Value {
    sort_json(json!({
        "type": "pureExpr",
        "expr": ir,
    }))
}

fn lower_connection_expr(
    conn: Option<&runtara_lisp::Spanned<KExpr>>,
    env: &LispLowerEnv,
) -> Result<(Option<String>, Option<Value>), DirectCompileError> {
    let Some(expr) = conn else {
        return Ok((None, None));
    };
    if let KExpr::Lit(Lit::Str(s)) = &expr.node {
        return Ok((Some(s.clone()), None));
    }
    let ir = expr_to_pure_ir(&expr.node, env, &HashSet::new())?;
    Ok((None, Some(sort_json(pure_ir_mapping_value(&ir)))))
}

fn lower_expr_map_to_json(
    map: &BTreeMap<String, runtara_lisp::Spanned<KExpr>>,
    env: &LispLowerEnv,
) -> Result<Value, DirectCompileError> {
    let mut out = Map::new();
    for (k, v) in map {
        let ir = expr_to_pure_ir(&v.node, env, &HashSet::new())?;
        out.insert(k.clone(), pure_ir_mapping_value(&ir));
    }
    Ok(Value::Object(out))
}

fn lower_wait_action_json(
    act: &runtara_dsl::lisp_steps::model::LispWaitForSignalAction<KExpr>,
    env: &LispLowerEnv,
) -> Result<Value, DirectCompileError> {
    let mut out = Map::new();
    if let Some(key) = &act.key {
        out.insert("key".to_string(), Value::String(key.clone()));
    }
    if !act.correlation.is_empty() {
        out.insert(
            "correlation".to_string(),
            lower_expr_map_to_json(&act.correlation, env)?,
        );
    }
    if !act.context.is_empty() {
        out.insert(
            "context".to_string(),
            lower_expr_map_to_json(&act.context, env)?,
        );
    }
    Ok(Value::Object(out))
}

fn bind_pattern_in_env(
    pattern: &LetPattern<KExpr>,
    rhs_ir: PureExprIr,
    env: &mut LispLowerEnv,
) -> Result<(), DirectCompileError> {
    match pattern {
        LetPattern::Wildcard => Ok(()),
        LetPattern::Ident(name) => {
            env.pure_irs.insert(name.node.clone(), rhs_ir);
            Ok(())
        }
        LetPattern::Keys { keys, defaults } => {
            for k in keys {
                let key = &k.node;
                let get_ir = PureExprIr::Call {
                    op: PureExprOp::Get,
                    args: vec![rhs_ir.clone(), PureExprIr::Kw { name: key.clone() }],
                };
                let bound_ir = if let Some(def_expr) = defaults.get(key) {
                    let def_ir = expr_to_pure_ir(&def_expr.node, env, &HashSet::new())?;
                    PureExprIr::If {
                        cond: Box::new(PureExprIr::Call {
                            op: PureExprOp::Contains,
                            args: vec![rhs_ir.clone(), PureExprIr::Kw { name: key.clone() }],
                        }),
                        then_branch: Box::new(get_ir),
                        else_branch: Some(Box::new(def_ir)),
                    }
                } else {
                    get_ir
                };
                env.pure_irs.insert(key.clone(), bound_ir);
            }
            Ok(())
        }
        LetPattern::Vector { items, rest } => {
            for (idx, item_pat) in items.iter().enumerate() {
                // Destructuring is `nth` with a nil default: it walks seqs too.
                let item_ir = PureExprIr::Call {
                    op: PureExprOp::Nth,
                    args: vec![
                        rhs_ir.clone(),
                        PureExprIr::Lit {
                            value: Value::from(idx as i64),
                        },
                        PureExprIr::Lit { value: Value::Null },
                    ],
                };
                bind_pattern_in_env(item_pat, item_ir, env)?;
            }
            if let Some(rest_pat) = rest {
                let dropped = PureExprIr::Call {
                    op: PureExprOp::Drop,
                    args: vec![
                        PureExprIr::Lit {
                            value: Value::from(items.len() as i64),
                        },
                        rhs_ir,
                    ],
                };
                let rest_ir = PureExprIr::If {
                    cond: Box::new(PureExprIr::Call {
                        op: PureExprOp::Empty,
                        args: vec![dropped.clone()],
                    }),
                    then_branch: Box::new(PureExprIr::Lit { value: Value::Null }),
                    else_branch: Some(Box::new(dropped)),
                };
                bind_pattern_in_env(rest_pat, rest_ir, env)?;
            }
            Ok(())
        }
    }
}

/// Lower a pure expression through the one lowering the client-side evaluator also uses
/// (`runtara_dsl::lisp::pure_ir`); only free names resolve differently here: to a pure
/// `let` binding's IR, a scope root, or a step's outputs.
fn expr_to_pure_ir(
    expr: &KExpr,
    env: &LispLowerEnv,
    locals: &HashSet<String>,
) -> Result<PureExprIr, DirectCompileError> {
    let resolve = |p: &PathExpr| resolve_free_path(p, env);
    runtara_dsl::lisp_steps::pure_ir::kernel_to_pure_ir(expr, &resolve, locals)
        .map_err(effectful_in_pure)
}

fn effectful_in_pure(
    e: runtara_dsl::lisp_steps::pure_ir::EffectfulInPureContext,
) -> DirectCompileError {
    DirectCompileError::Component(format!(
        "effectful expression `{}` cannot appear inside a pure expression",
        e.form
    ))
}

fn resolve_free_path(p: &PathExpr, env: &LispLowerEnv) -> PureExprIr {
    let base = if let Some(ir) = env.pure_irs.get(&p.root) {
        ir.clone()
    } else if matches!(p.root.as_str(), "data" | "variables" | "run" | "loop") {
        PureExprIr::Ref {
            path: p.root.clone(),
        }
    } else {
        PureExprIr::Ref {
            path: format!("steps.{}.outputs", p.root),
        }
    };

    // Fold `Ref { path }` + segments into a single dotted `Ref` when possible.
    if let PureExprIr::Ref { path } = &base {
        let mut full = path.clone();
        for seg in &p.segments {
            if let Ok(idx) = seg.parse::<usize>() {
                full.push('[');
                full.push_str(&idx.to_string());
                full.push(']');
            } else {
                full.push('.');
                full.push_str(seg);
            }
        }
        return PureExprIr::Ref { path: full };
    }
    runtara_dsl::lisp_steps::pure_ir::get_chain(base, &p.segments)
}

// ============================================================================
// Schema Serialization Helpers (Zero DSL 3.9 `SchemaField` dependency!)
// ============================================================================

pub(crate) fn serialize_schema_map(fields: &BTreeMap<String, LispSchemaField>) -> Value {
    let mut map = Map::new();
    for (k, f) in fields {
        map.insert(k.clone(), serialize_schema_field(f));
    }
    Value::Object(map)
}

fn serialize_schema_field(f: &LispSchemaField) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "type".to_string(),
        Value::String(f.field_type.as_str().to_string()),
    );
    if let Some(d) = &f.description {
        obj.insert("description".to_string(), Value::String(d.clone()));
    }
    obj.insert("required".to_string(), Value::Bool(f.required));
    if let Some(d) = &f.default {
        obj.insert("default".to_string(), d.clone());
    }
    if let Some(e) = &f.example {
        obj.insert("example".to_string(), e.clone());
    }
    if let Some(items) = &f.items {
        obj.insert("items".to_string(), serialize_schema_field(items));
    }
    if let Some(ev) = &f.enum_values {
        obj.insert("enum".to_string(), Value::Array(ev.clone()));
    }
    if let Some(int) = &f.integration {
        obj.insert("integration".to_string(), Value::String(int.clone()));
    }
    if let Some(l) = &f.label {
        obj.insert("label".to_string(), Value::String(l.clone()));
    }
    if let Some(p) = &f.placeholder {
        obj.insert("placeholder".to_string(), Value::String(p.clone()));
    }
    if let Some(o) = f.order {
        obj.insert("order".to_string(), Value::from(o));
    }
    if let Some(fmt) = &f.format {
        let normalized = if fmt == "date-time" {
            "datetime"
        } else {
            fmt.as_str()
        };
        obj.insert("format".to_string(), Value::String(normalized.to_string()));
    }
    if let Some(min) = f.min {
        obj.insert("min".to_string(), json!(min));
    }
    if let Some(max) = f.max {
        obj.insert("max".to_string(), json!(max));
    }
    if let Some(pat) = &f.pattern {
        obj.insert("pattern".to_string(), Value::String(pat.clone()));
    }
    if let Some(props) = &f.properties {
        obj.insert("properties".to_string(), serialize_schema_map(props));
    }
    if let Some(n) = f.nullable {
        obj.insert("nullable".to_string(), Value::Bool(n));
    }
    // A field condition the server checks when the value is submitted (the
    // ones `to_field_condition` maps; any other draws L042 at validation).
    for (key, condition) in [
        ("visibleWhen", f.visible_when.as_ref()),
        ("requiredWhen", f.required_when.as_ref()),
    ] {
        if let Some(condition) = condition.and_then(|c| c.to_field_condition()) {
            obj.insert(key.to_string(), condition);
        }
    }
    Value::Object(obj)
}

pub(crate) fn lisp_schema_to_json_schema(fields: &BTreeMap<String, LispSchemaField>) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (name, field) in fields {
        properties.insert(name.clone(), lisp_field_to_json_schema(field));
        if field.required {
            required.push(Value::String(name.clone()));
        }
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn lisp_field_to_json_schema(field: &LispSchemaField) -> Value {
    let mut obj = Map::new();
    let ty = match field.field_type.as_str() {
        "connection" => "string",
        "file" => "object",
        other => other,
    };
    obj.insert("type".to_string(), Value::String(ty.to_string()));
    if let Some(desc) = &field.description {
        obj.insert("description".to_string(), Value::String(desc.clone()));
    }
    if let Some(ev) = &field.enum_values {
        obj.insert("enum".to_string(), Value::Array(ev.clone()));
    }
    if let Some(items) = &field.items {
        obj.insert("items".to_string(), lisp_field_to_json_schema(items));
    }
    if let Some(props) = &field.properties {
        let sub = lisp_schema_to_json_schema(props);
        if let Some(sub_obj) = sub.as_object() {
            for (k, v) in sub_obj {
                if k != "type" {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }
    }
    Value::Object(obj)
}

// ============================================================================
// Lisp-Native Feature Analysis & Workflow-Agent Safety
// ============================================================================

/// Analyze a [`LispWorkflow`] directly into [`WorkflowFeatureSummary`] (zero `ExecutionGraph`).
pub fn analyze_lisp_workflow_features(
    wf: &LispWorkflow,
    agent_id_map: &HashMap<String, String>,
) -> WorkflowFeatureSummary {
    // A setting that cannot be read is refused where the workflow is lowered.
    let root_durable = read_settings(wf)
        .ok()
        .and_then(|settings| settings.durable)
        .unwrap_or(true);
    let mut summary = WorkflowFeatureSummary {
        total_steps: 0,
        graph_count: 1,
        max_graph_depth: 0,
        root_durable,
        step_type_counts: BTreeMap::new(),
        features: BTreeSet::new(),
        agent_ids: Vec::new(),
        connection_ids: Vec::new(),
        child_workflows: Vec::new(),
    };
    if root_durable {
        summary.features.insert(WorkflowFeature::Durability);
    }
    if !wf.variables.is_empty() {
        summary.features.insert(WorkflowFeature::Variables);
    }
    if !wf.inputs.is_empty() {
        summary.features.insert(WorkflowFeature::InputSchema);
    }
    if !wf.outputs.is_empty() {
        summary.features.insert(WorkflowFeature::OutputSchema);
    }

    let mut agents = BTreeSet::new();
    let mut conns = BTreeSet::new();
    let mut children = BTreeSet::new();
    visit_features(
        &expand(&wf.body).node,
        0,
        root_durable,
        agent_id_map,
        &mut summary,
        &mut agents,
        &mut conns,
        &mut children,
    );
    if summary.features.contains(&WorkflowFeature::AiAgent) {
        agents.insert("ai-tools".to_string());
    }
    summary.agent_ids = agents.into_iter().collect();
    summary.connection_ids = conns.into_iter().collect();
    summary.child_workflows = children.into_iter().collect();
    summary
}

#[allow(clippy::too_many_arguments)]
fn visit_features(
    expr: &KExpr,
    depth: usize,
    durable: bool,
    agent_id_map: &HashMap<String, String>,
    summary: &mut WorkflowFeatureSummary,
    agents: &mut BTreeSet<String>,
    conns: &mut BTreeSet<String>,
    children: &mut BTreeSet<ChildWorkflowReference>,
) {
    let map_agent =
        |ns: &str| canonical_agent_id(agent_id_map.get(ns).map(String::as_str).unwrap_or(ns));
    let bump = |summary: &mut WorkflowFeatureSummary, ty: &str| {
        summary.total_steps += 1;
        *summary.step_type_counts.entry(ty.to_string()).or_insert(0) += 1;
    };

    match expr {
        KExpr::Effect(Effect::Agent(a)) => {
            bump(summary, "Agent");
            summary.features.insert(WorkflowFeature::AgentCall);
            agents.insert(map_agent(&a.agent_id));
            if let Some(conn) = &a.connection {
                summary.features.insert(WorkflowFeature::Connection);
                if let KExpr::Lit(Lit::Str(id)) = &conn.node
                    && !id.is_empty()
                {
                    conns.insert(id.clone());
                }
            }
            if a.durable.unwrap_or(durable) {
                summary.features.insert(WorkflowFeature::Durability);
            }
            if a.max_retries.unwrap_or(0) > 0 {
                summary.features.insert(WorkflowFeature::RetryPolicy);
            }
            if a.timeout_ms.is_some() {
                summary.features.insert(WorkflowFeature::Timeout);
            }
            if a.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::AiAgent(a)) => {
            bump(summary, "AiAgent");
            summary.features.insert(WorkflowFeature::AiAgent);
            agents.insert("ai-tools".to_string());
            if let Some(conn) = &a.connection {
                summary.features.insert(WorkflowFeature::Connection);
                if let KExpr::Lit(Lit::Str(id)) = &conn.node
                    && !id.is_empty()
                {
                    conns.insert(id.clone());
                }
            }
            if let Some(mem) = &a.memory {
                agents.insert(map_agent(&mem.agent_id));
                if let Some(conn) = &mem.connection {
                    summary.features.insert(WorkflowFeature::Connection);
                    if let KExpr::Lit(Lit::Str(id)) = &conn.node
                        && !id.is_empty()
                    {
                        conns.insert(id.clone());
                    }
                }
            }
            for tool in a.tools.values() {
                match tool {
                    LispAiTool::Agent {
                        agent_id,
                        connection,
                        ..
                    } => {
                        agents.insert(map_agent(agent_id));
                        if let Some(conn) = connection {
                            summary.features.insert(WorkflowFeature::Connection);
                            if let KExpr::Lit(Lit::Str(id)) = &conn.node
                                && !id.is_empty()
                            {
                                conns.insert(id.clone());
                            }
                        }
                    }
                    LispAiTool::EmbedWorkflow {
                        child_workflow_id,
                        child_version,
                        ..
                    } => {
                        summary.features.insert(WorkflowFeature::ChildWorkflow);
                        children.insert(ChildWorkflowReference {
                            step_id: child_workflow_id.clone(),
                            workflow_id: child_workflow_id.clone(),
                            version: match child_version {
                                LispChildVersion::Latest => "latest".to_string(),
                                LispChildVersion::Specific(v) => v.get().to_string(),
                            },
                        });
                    }
                    LispAiTool::WaitForSignal { .. } => {
                        summary.features.insert(WorkflowFeature::WaitForSignal);
                        summary.features.insert(WorkflowFeature::SuspendResume);
                    }
                }
            }
            if a.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            bump(summary, "EmbedWorkflow");
            summary.features.insert(WorkflowFeature::ChildWorkflow);
            children.insert(ChildWorkflowReference {
                step_id: e.id.clone().unwrap_or_else(|| e.child_workflow_id.clone()),
                workflow_id: e.child_workflow_id.clone(),
                version: match e.child_version {
                    LispChildVersion::Latest => "latest".to_string(),
                    LispChildVersion::Specific(v) => v.get().to_string(),
                },
            });
            if e.max_retries.unwrap_or(0) > 0 {
                summary.features.insert(WorkflowFeature::RetryPolicy);
            }
            if e.timeout_ms.is_some() {
                summary.features.insert(WorkflowFeature::Timeout);
            }
            if e.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Control(Control::Split(s)) => {
            bump(summary, "Split");
            summary.features.insert(WorkflowFeature::SplitSubgraph);
            summary.graph_count += 1;
            summary.max_graph_depth = summary.max_graph_depth.max(depth + 1);
            if s.max_retries.unwrap_or(0) > 0 {
                summary.features.insert(WorkflowFeature::RetryPolicy);
            }
            if s.timeout_ms.is_some() {
                summary.features.insert(WorkflowFeature::Timeout);
            }
            if s.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
            visit_features(
                &s.body.node,
                depth + 1,
                s.durable.unwrap_or(durable),
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
        }
        KExpr::Control(Control::While(w)) => {
            bump(summary, "While");
            summary.features.insert(WorkflowFeature::WhileLoop);
            summary.graph_count += 1;
            summary.max_graph_depth = summary.max_graph_depth.max(depth + 1);
            if w.timeout_ms.is_some() {
                summary.features.insert(WorkflowFeature::Timeout);
            }
            if w.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
            visit_features(
                &w.body.node,
                depth + 1,
                durable,
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
        }
        KExpr::Effect(Effect::Journal(j)) => {
            bump(summary, "Journal");
            // The clock and the checkpoints are run services.
            summary.features.insert(WorkflowFeature::Durability);
            if j.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Await(Await::Delay(d)) => {
            bump(summary, "Delay");
            summary.features.insert(WorkflowFeature::Delay);
            summary.features.insert(WorkflowFeature::SuspendResume);
            if d.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Await(Await::WaitForSignal(w)) => {
            bump(summary, "WaitForSignal");
            summary.features.insert(WorkflowFeature::WaitForSignal);
            summary.features.insert(WorkflowFeature::SuspendResume);
            if w.timeout_ms.is_some() {
                summary.features.insert(WorkflowFeature::Timeout);
            }
            if w.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
            if let Some(ow) = &w.on_wait {
                summary.graph_count += 1;
                summary.max_graph_depth = summary.max_graph_depth.max(depth + 1);
                visit_features(
                    &ow.body.node,
                    depth + 1,
                    durable,
                    agent_id_map,
                    summary,
                    agents,
                    conns,
                    children,
                );
            }
        }
        KExpr::Await(Await::WaitForInstances(w)) => {
            bump(summary, "WaitForInstances");
            summary.features.insert(WorkflowFeature::WaitForInstances);
            summary.features.insert(WorkflowFeature::SuspendResume);
            if w.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::SetState(s)) => {
            bump(summary, "SetState");
            summary.features.insert(WorkflowFeature::RunState);
            if s.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::GetState(g)) => {
            bump(summary, "GetState");
            summary.features.insert(WorkflowFeature::RunState);
            if g.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::Log(l)) => {
            bump(summary, "Log");
            summary.features.insert(WorkflowFeature::LogEvent);
            if l.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Effect(Effect::Fail(e)) => {
            bump(summary, "Error");
            summary.features.insert(WorkflowFeature::ExplicitError);
            if e.breakpoint == Some(true) {
                summary.features.insert(WorkflowFeature::Breakpoint);
            }
        }
        KExpr::Let { bindings, body } => {
            for bind in bindings {
                visit_features(
                    &bind.value.node,
                    depth,
                    durable,
                    agent_id_map,
                    summary,
                    agents,
                    conns,
                    children,
                );
            }
            visit_features(
                &body.node,
                depth,
                durable,
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
        }
        KExpr::If {
            then_branch,
            else_branch,
            ..
        } if expr.is_effectful() => {
            bump(summary, "Conditional");
            summary.features.insert(WorkflowFeature::ConditionalBranch);
            summary
                .features
                .insert(WorkflowFeature::ConditionExpression);
            visit_features(
                &then_branch.node,
                depth,
                durable,
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
            if let Some(el) = else_branch {
                visit_features(
                    &el.node,
                    depth,
                    durable,
                    agent_id_map,
                    summary,
                    agents,
                    conns,
                    children,
                );
            }
        }
        KExpr::Control(Control::Parallel(branches)) => {
            summary.features.insert(WorkflowFeature::ParallelEdges);
            for br in branches {
                visit_features(
                    &br.value.node,
                    depth,
                    durable,
                    agent_id_map,
                    summary,
                    agents,
                    conns,
                    children,
                );
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            summary.features.insert(WorkflowFeature::ErrorHandlerEdge);
            visit_features(
                &body.node,
                depth,
                durable,
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
            visit_features(
                &handler.node,
                depth,
                durable,
                agent_id_map,
                summary,
                agents,
                conns,
                children,
            );
        }
        _ => {}
    }
}

/// Analyze whether a Lisp workflow is safe to publish as a workflow-agent.
pub fn analyze_lisp_workflow_agent_safety(
    wf: &LispWorkflow,
    children: &[DirectLispChildWorkflowInput],
    agent_id_map: &HashMap<String, String>,
    catalog: Option<&AgentCatalog>,
) -> WorkflowAgentSafetyReport {
    let mut parking = Vec::new();
    let mut violations = Vec::new();
    let mut stack = Vec::new();
    collect_lisp_safety(
        &expand(&wf.body).node,
        "root",
        children,
        agent_id_map,
        catalog,
        &mut stack,
        &mut parking,
        &mut violations,
    );
    WorkflowAgentSafetyReport {
        may_suspend_or_sleep: !parking.is_empty(),
        violations,
        parking_sites: parking,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_lisp_safety(
    expr: &KExpr,
    path: &str,
    children: &[DirectLispChildWorkflowInput],
    agent_id_map: &HashMap<String, String>,
    catalog: Option<&AgentCatalog>,
    stack: &mut Vec<String>,
    parking: &mut Vec<WorkflowAgentSafetyViolation>,
    violations: &mut Vec<WorkflowAgentSafetyViolation>,
) {
    let map_agent =
        |ns: &str| canonical_agent_id(agent_id_map.get(ns).map(String::as_str).unwrap_or(ns));
    match expr {
        KExpr::Await(Await::Delay(d)) => {
            parking.push(WorkflowAgentSafetyViolation {
                path: path.to_string(),
                step_id: d.id.clone().unwrap_or_else(|| "delay".to_string()),
                step_type: "Delay".to_string(),
                feature: "delay".to_string(),
                reason: "Delay parks the published workflow-agent".to_string(),
            });
        }
        KExpr::Await(Await::WaitForSignal(w)) => {
            parking.push(WorkflowAgentSafetyViolation {
                path: path.to_string(),
                step_id: w.id.clone().unwrap_or_else(|| "wait_signal".to_string()),
                step_type: "WaitForSignal".to_string(),
                feature: "wait-for-signal".to_string(),
                reason: "WaitForSignal parks the published workflow-agent".to_string(),
            });
            if let Some(ow) = &w.on_wait {
                collect_lisp_safety(
                    &ow.body.node,
                    &format!("{path}/onWait"),
                    children,
                    agent_id_map,
                    catalog,
                    stack,
                    parking,
                    violations,
                );
            }
        }
        KExpr::Await(Await::WaitForInstances(w)) => {
            parking.push(WorkflowAgentSafetyViolation {
                path: path.to_string(),
                step_id: w.id.clone().unwrap_or_else(|| "wait_instances".to_string()),
                step_type: "WaitForInstances".to_string(),
                feature: "wait-for-instances".to_string(),
                reason: "WaitForInstances parks the published workflow-agent".to_string(),
            });
        }
        KExpr::Effect(Effect::Agent(a)) => {
            let cid = map_agent(&a.agent_id);
            if catalog.is_some_and(|c| c.capability_suspends(&cid, &a.capability_id)) {
                parking.push(WorkflowAgentSafetyViolation {
                    path: path.to_string(),
                    step_id: a.id.clone().unwrap_or_else(|| cid.clone()),
                    step_type: "Agent".to_string(),
                    feature: "suspending-capability".to_string(),
                    reason: format!("Agent `{cid}/{}` suspends", a.capability_id),
                });
            }
            if agent_capability_child_run(catalog, &cid, &a.capability_id).is_some() {
                parking.push(WorkflowAgentSafetyViolation {
                    path: path.to_string(),
                    step_id: a.id.clone().unwrap_or_else(|| cid.clone()),
                    step_type: "Agent".to_string(),
                    feature: "child-run".to_string(),
                    reason: format!("Agent `{cid}/{}` runs a parking child run", a.capability_id),
                });
            }
        }
        KExpr::Effect(Effect::AiAgent(a)) => {
            if a.max_retries.unwrap_or(0) > 0 {
                violations.push(WorkflowAgentSafetyViolation {
                    path: path.to_string(),
                    step_id: a.id.clone().unwrap_or_else(|| "ai_agent".to_string()),
                    step_type: "AiAgent".to_string(),
                    feature: "retry-or-rate-limit-backoff".to_string(),
                    reason: "AiAgent retries are not permitted in a published workflow-agent"
                        .to_string(),
                });
            }
        }
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            if let Some(child) = children
                .iter()
                .find(|c| c.workflow_id == e.child_workflow_id)
            {
                if !stack.contains(&child.workflow_id) {
                    stack.push(child.workflow_id.clone());
                    collect_lisp_safety(
                        &expand(&child.workflow.body).node,
                        &format!("{path}/embed/{}", child.workflow_id),
                        children,
                        agent_id_map,
                        catalog,
                        stack,
                        parking,
                        violations,
                    );
                    stack.pop();
                }
            } else {
                violations.push(WorkflowAgentSafetyViolation {
                    path: path.to_string(),
                    step_id: e.id.clone().unwrap_or_else(|| e.child_workflow_id.clone()),
                    step_type: "EmbedWorkflow".to_string(),
                    feature: "unresolved-child".to_string(),
                    reason: format!(
                        "Embedded child workflow `{}` was not preloaded for safety analysis",
                        e.child_workflow_id
                    ),
                });
            }
        }
        KExpr::Control(Control::Split(s)) => collect_lisp_safety(
            &s.body.node,
            &format!("{path}/split"),
            children,
            agent_id_map,
            catalog,
            stack,
            parking,
            violations,
        ),
        KExpr::Control(Control::While(w)) => collect_lisp_safety(
            &w.body.node,
            &format!("{path}/while"),
            children,
            agent_id_map,
            catalog,
            stack,
            parking,
            violations,
        ),
        KExpr::Let { bindings, body } => {
            for bind in bindings {
                collect_lisp_safety(
                    &bind.value.node,
                    path,
                    children,
                    agent_id_map,
                    catalog,
                    stack,
                    parking,
                    violations,
                );
            }
            collect_lisp_safety(
                &body.node,
                path,
                children,
                agent_id_map,
                catalog,
                stack,
                parking,
                violations,
            );
        }
        KExpr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_lisp_safety(
                &then_branch.node,
                path,
                children,
                agent_id_map,
                catalog,
                stack,
                parking,
                violations,
            );
            if let Some(el) = else_branch {
                collect_lisp_safety(
                    &el.node,
                    path,
                    children,
                    agent_id_map,
                    catalog,
                    stack,
                    parking,
                    violations,
                );
            }
        }
        KExpr::Control(Control::Parallel(branches)) => {
            for br in branches {
                collect_lisp_safety(
                    &br.value.node,
                    path,
                    children,
                    agent_id_map,
                    catalog,
                    stack,
                    parking,
                    violations,
                );
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            collect_lisp_safety(
                &body.node,
                path,
                children,
                agent_id_map,
                catalog,
                stack,
                parking,
                violations,
            );
            collect_lisp_safety(
                &handler.node,
                path,
                children,
                agent_id_map,
                catalog,
                stack,
                parking,
                violations,
            );
        }
        _ => {}
    }
}

fn lisp_workflow_agent_requires_runtime(
    wf: &LispWorkflow,
    children: &[DirectLispChildWorkflowInput],
    agent_id_map: &HashMap<String, String>,
    track_events: bool,
) -> bool {
    std::iter::once(wf)
        .chain(children.iter().map(|c| &c.workflow))
        .any(|w| {
            analyze_lisp_workflow_features(w, agent_id_map).needs_agent_runtime(
                track_events,
                lisp_has_runtime_timeout(&expand(&w.body).node),
            )
        })
}

fn lisp_has_runtime_timeout(expr: &KExpr) -> bool {
    match expr {
        KExpr::Control(Control::Split(s)) => {
            s.timeout_ms.is_some() || lisp_has_runtime_timeout(&s.body.node)
        }
        KExpr::Control(Control::While(w)) => {
            w.timeout_ms.is_some() || lisp_has_runtime_timeout(&w.body.node)
        }
        KExpr::Await(Await::WaitForSignal(w)) => {
            w.timeout_ms.is_some()
                || w.on_wait
                    .as_ref()
                    .is_some_and(|ow| lisp_has_runtime_timeout(&ow.body.node))
        }
        KExpr::Let { bindings, body } => {
            bindings
                .iter()
                .any(|b| lisp_has_runtime_timeout(&b.value.node))
                || lisp_has_runtime_timeout(&body.node)
        }
        KExpr::If {
            then_branch,
            else_branch,
            ..
        } => {
            lisp_has_runtime_timeout(&then_branch.node)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| lisp_has_runtime_timeout(&e.node))
        }
        KExpr::Control(Control::Parallel(branches)) => branches
            .iter()
            .any(|b| lisp_has_runtime_timeout(&b.value.node)),
        KExpr::Control(Control::Try { body, handler, .. }) => {
            lisp_has_runtime_timeout(&body.node) || lisp_has_runtime_timeout(&handler.node)
        }
        _ => false,
    }
}

fn patch_run_plan_state_modes(
    plan: &mut DirectRunPlan,
    mode: DirectStateMode,
    manifest: &DirectWorkflowManifest,
) {
    match plan {
        DirectRunPlan::SetState {
            mode: m,
            next_plan,
            error_plan,
            ..
        }
        | DirectRunPlan::GetState {
            mode: m,
            next_plan,
            error_plan,
            ..
        } => {
            *m = mode;
            patch_run_plan_state_modes(next_plan, mode, manifest);
            if let Some(err) = error_plan {
                for br in &mut err.branches {
                    patch_run_plan_state_modes(&mut br.plan, mode, manifest);
                }
                if let Some(d) = &mut err.default_plan {
                    patch_run_plan_state_modes(d, mode, manifest);
                }
            }
        }
        DirectRunPlan::EmbedWorkflow {
            step_id,
            child_plan,
            next_plan,
            error_plan,
            ..
        } => {
            let child_mode = manifest
                .child_workflows
                .iter()
                .find(|c| c.step_id == *step_id)
                .map(|c| c.graph.state_mode)
                .unwrap_or_default();
            patch_run_plan_state_modes(child_plan, child_mode, manifest);
            patch_run_plan_state_modes(next_plan, mode, manifest);
            if let Some(err) = error_plan {
                for br in &mut err.branches {
                    patch_run_plan_state_modes(&mut br.plan, mode, manifest);
                }
                if let Some(d) = &mut err.default_plan {
                    patch_run_plan_state_modes(d, mode, manifest);
                }
            }
        }
        DirectRunPlan::Conditional {
            true_plan,
            false_plan,
            merge_plan,
            ..
        } => {
            patch_run_plan_state_modes(true_plan, mode, manifest);
            patch_run_plan_state_modes(false_plan, mode, manifest);
            if let Some(m) = merge_plan {
                patch_run_plan_state_modes(m, mode, manifest);
            }
        }
        DirectRunPlan::Split {
            nested_plan,
            next_plan,
            error_plan,
            ..
        }
        | DirectRunPlan::While {
            nested_plan,
            next_plan,
            error_plan,
            ..
        } => {
            patch_run_plan_state_modes(nested_plan, mode, manifest);
            patch_run_plan_state_modes(next_plan, mode, manifest);
            if let Some(err) = error_plan {
                for br in &mut err.branches {
                    patch_run_plan_state_modes(&mut br.plan, mode, manifest);
                }
                if let Some(d) = &mut err.default_plan {
                    patch_run_plan_state_modes(d, mode, manifest);
                }
            }
        }
        DirectRunPlan::WaitForSignal {
            on_wait_plan,
            next_plan,
            error_plan,
            ..
        } => {
            if let Some(ow) = on_wait_plan {
                patch_run_plan_state_modes(ow, mode, manifest);
            }
            patch_run_plan_state_modes(next_plan, mode, manifest);
            if let Some(err) = error_plan {
                for br in &mut err.branches {
                    patch_run_plan_state_modes(&mut br.plan, mode, manifest);
                }
                if let Some(d) = &mut err.default_plan {
                    patch_run_plan_state_modes(d, mode, manifest);
                }
            }
        }
        DirectRunPlan::Agent {
            next_plan,
            error_plan,
            ..
        }
        | DirectRunPlan::AiAgent {
            next_plan,
            error_plan,
            ..
        }
        | DirectRunPlan::AiAgentLoop {
            next_plan,
            error_plan,
            ..
        }
        | DirectRunPlan::WaitForInstances {
            next_plan,
            error_plan,
            ..
        } => {
            patch_run_plan_state_modes(next_plan, mode, manifest);
            if let Some(err) = error_plan {
                for br in &mut err.branches {
                    patch_run_plan_state_modes(&mut br.plan, mode, manifest);
                }
                if let Some(d) = &mut err.default_plan {
                    patch_run_plan_state_modes(d, mode, manifest);
                }
            }
        }
        DirectRunPlan::BindExpr { next_plan, .. }
        | DirectRunPlan::Delay { next_plan, .. }
        | DirectRunPlan::Journal { next_plan, .. }
        | DirectRunPlan::Log { next_plan, .. } => {
            patch_run_plan_state_modes(next_plan, mode, manifest);
        }
        DirectRunPlan::ParallelBranches {
            branches,
            merge_plan,
        } => {
            for br in branches {
                patch_run_plan_state_modes(br, mode, manifest);
            }
            patch_run_plan_state_modes(merge_plan, mode, manifest);
        }
        DirectRunPlan::Error {
            error_plan: Some(err),
            ..
        } => {
            for br in &mut err.branches {
                patch_run_plan_state_modes(&mut br.plan, mode, manifest);
            }
            if let Some(d) = &mut err.default_plan {
                patch_run_plan_state_modes(d, mode, manifest);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::lisp_steps::flow_projection::{
        FlowNodeKind, FlowProjectionOptions, project_flow_graph_with_options,
    };
    use runtara_lisp_analysis::{format_workflow, parse_workflow};

    fn lower_source(src: &str) -> DirectLispLowered {
        let wf = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
        lower_lisp_workflow(
            &wf,
            &[],
            &HashMap::new(),
            None,
            false,
            super::super::component::WorkflowRole::Root,
            false,
        )
        .unwrap_or_else(|e| panic!("lowering failed: {e}"))
        .0
    }

    #[test]
    fn a_shown_ai_agent_is_asked_to_say_its_answer_as_it_is_written() {
        let streamed = |agent: &str| {
            let lowered = lower_source(&format!(
                "(ns workflow.t (:require [runtara.core :as wf]))\n(defn run [data]\n  (let [answer (wf/ai-agent {agent})]\n    answer))"
            ));
            serde_json::to_string(&lowered.manifest)
                .unwrap()
                .contains("\"stream\"")
        };
        assert!(streamed(
            r#"{:name "Answer" :connection "c" :system "s" :user "u"}"#
        ));
        assert!(streamed(r#"{:connection "c" :system "s" :user "u"}"#));
        assert!(!streamed(
            r#"{:name "_think" :connection "c" :system "s" :user "u"}"#
        ));
        assert!(!streamed(
            r#"{:name "Answer" :connection "c" :system "s" :user "u" :output-schema {:mood {:type :string}}}"#
        ));
    }

    #[test]
    fn try_handler_is_one_error_route_and_no_match_gives_nil() {
        // A failing step: one error route, into the handler; no per-arm edge conditions.
        let lowered = lower_source(
            r#"(ns workflow.t (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (try (fn [] (http/http-request {:url "x"} {:id "call"}))
          (fn [err] (cond (= (:code err) "X") (wf/log :info "x")))))"#,
        );
        let manifest = serde_json::to_string(&lowered.manifest).unwrap();
        assert!(!manifest.contains("edge.condition"), "{manifest}");
        let plan = format!("{:?}", lowered.run_plan);
        assert!(plan.contains("default_plan: Some"), "{plan}");

        // `fail` in the body is an Error step routed to the handler, as a failed
        // agent is: no catch-arm steps.
        let lowered = lower_source(
            r#"(ns workflow.t (:require [runtara.core :as wf]))
(defn run [data]
  (try (fn [] (fail {:category :permanent :code "X" :message "boom"}))
          (fn [err] (cond (= (:code err) "Y") (wf/log :info "y")))))"#,
        );
        let manifest = serde_json::to_string(&lowered.manifest).unwrap();
        assert!(!manifest.contains("try_catch_cond"), "{manifest}");
        assert!(manifest.contains("\"stepType\":\"Error\""), "{manifest}");
        let plan = format!("{:?}", lowered.run_plan);
        assert!(
            plan.contains("Error {") && plan.contains("error_plan: Some"),
            "{plan}"
        );
    }

    #[test]
    fn zz_print_futures_plan() {
        let lowered = lower_source(
            r#"(ns wf.f (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [a (future (http/http-request {:url "x"})) b (future (http/http-request {:url "y"}))] [@a @b]))"#,
        );
        println!("PLAN {:#?}", lowered.run_plan);
    }

    fn collect_manifest_step_sets(
        graph: &DirectGraphManifest,
        owner_key: &str,
        out: &mut HashMap<String, BTreeMap<String, String>>,
    ) {
        let mut map = BTreeMap::new();
        for s in &graph.steps {
            map.insert(s.id.clone(), s.step_type.clone());
            for nested in &s.nested_graphs {
                collect_manifest_step_sets(&nested.graph, &s.id, out);
            }
        }
        out.insert(owner_key.to_string(), map);
    }

    fn enclosing_subgraph_owner<'a>(
        node: &'a runtara_dsl::lisp_steps::flow_projection::FlowNode,
        by_id: &HashMap<&'a str, &'a runtara_dsl::lisp_steps::flow_projection::FlowNode>,
    ) -> &'a str {
        let mut cur = node.parent_id.as_deref();
        while let Some(pid) = cur {
            if let Some(parent) = by_id.get(pid) {
                if matches!(
                    parent.kind,
                    FlowNodeKind::Split | FlowNodeKind::Loop | FlowNodeKind::WaitForSignal
                ) {
                    return parent
                        .runtime_step_id
                        .as_deref()
                        .unwrap_or(parent.id.as_str());
                }
                cur = parent.parent_id.as_deref();
            } else {
                break;
            }
        }
        "__root__"
    }

    fn assert_flow_lowering_parity(name: &str, src: &str) {
        let wf = parse_workflow(src).unwrap_or_else(|e| panic!("{name} parse failed: {e}"));
        let child_wf = parse_workflow(
            r#"(ns corpus.child-sync-wf
  (:require [runtara.core :as wf]))
(defn run [data] {:ok true :orderId (:orderId data)})"#,
        )
        .unwrap();
        let child_inputs = vec![DirectLispChildWorkflowInput {
            workflow_id: "child-sync-wf".to_string(),
            step_id: None,
            version_requested: "latest".to_string(),
            version_resolved: 1,
            workflow: child_wf,
        }];
        let (lowered, _) = lower_lisp_workflow(
            &wf,
            &child_inputs,
            &HashMap::new(),
            None,
            false,
            super::super::component::WorkflowRole::Root,
            false,
        )
        .unwrap_or_else(|e| panic!("{name} lowering failed: {e}"));

        let view = project_flow_graph_with_options(
            &wf,
            Some(src),
            None,
            &FlowProjectionOptions::default(),
        );

        let mut manifest_steps_by_owner: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        collect_manifest_step_sets(
            &lowered.manifest.graph,
            "__root__",
            &mut manifest_steps_by_owner,
        );

        let by_id: HashMap<&str, &runtara_dsl::lisp_steps::flow_projection::FlowNode> =
            view.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut projected_by_owner: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut canonical_owner_map: HashMap<String, String> = HashMap::new();

        for n in &view.nodes {
            if let Some(rt_id) = &n.runtime_step_id {
                let owner = if n.kind == FlowNodeKind::Finish {
                    "__root__"
                } else {
                    enclosing_subgraph_owner(n, &by_id)
                };
                let steps = manifest_steps_by_owner.get(owner).unwrap_or_else(|| {
                    panic!("{name}: missing manifest subgraph for owner {owner}")
                });
                assert!(
                    steps.contains_key(rt_id),
                    "{name}: FlowNode `{}` runtime_step_id `{rt_id}` (owner `{owner}`) not found in manifest steps {:?}",
                    n.id,
                    steps.keys().collect::<Vec<_>>()
                );
                projected_by_owner
                    .entry(owner.to_string())
                    .or_default()
                    .insert(rt_id.clone());

                for alt_id in &n.alt_runtime_step_ids {
                    assert!(
                        steps.contains_key(alt_id),
                        "{name}: FlowNode `{}` alt_runtime_step_id `{alt_id}` (owner `{owner}`) not found in manifest steps {:?}",
                        n.id,
                        steps.keys().collect::<Vec<_>>()
                    );
                    projected_by_owner
                        .entry(owner.to_string())
                        .or_default()
                        .insert(alt_id.clone());
                    if matches!(
                        n.kind,
                        FlowNodeKind::Split | FlowNodeKind::Loop | FlowNodeKind::WaitForSignal
                    ) {
                        canonical_owner_map.insert(alt_id.clone(), rt_id.clone());
                    }
                }
            }
        }

        const EFFECT_STEP_TYPES: &[&str] = &[
            "Agent",
            "AiAgent",
            "EmbedWorkflow",
            "Split",
            "While",
            "Delay",
            "WaitForSignal",
            "WaitForInstances",
            "SetState",
            "GetState",
            "Log",
        ];
        let ai_tool_prefixes: Vec<String> = view
            .nodes
            .iter()
            .filter_map(|n| {
                if n.kind == FlowNodeKind::AiAgent {
                    n.runtime_step_id.as_ref().map(|sid| format!("{sid}_tool_"))
                } else {
                    None
                }
            })
            .collect();

        for (owner, steps) in &manifest_steps_by_owner {
            let lookup_owner = canonical_owner_map
                .get(owner)
                .map(String::as_str)
                .unwrap_or(owner.as_str());
            let proj = projected_by_owner
                .get(lookup_owner)
                .cloned()
                .unwrap_or_default();
            for (step_id, step_type) in steps {
                if EFFECT_STEP_TYPES.contains(&step_type.as_str())
                    && !ai_tool_prefixes
                        .iter()
                        .any(|prefix| step_id.starts_with(prefix))
                {
                    assert!(
                        proj.contains(step_id),
                        "{name}: lowered {step_type} step `{step_id}` (owner `{owner}`, canonical `{lookup_owner}`) missing from FlowGraphView nodes {proj:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn flow_projection_runtime_step_id_matches_lisp_lower_across_corpus_and_edge_cases() {
        let corpus_sources: &[(&str, &str)] = &[
            (
                "01_linear_agent",
                r#"(ns corpus.fetch-customer
  (:require [runtara.core :as wf]
            [hubspot :as hubspot]))
(def config {:name "Fetch Customer" :execution-timeout-ms 30000
  :inputs {:customerId {:type :string :required true}
           :crm {:type :connection :integration "hubspot" :required true}}})
(defn run [data]
  (let [customer (hubspot/get-order {:id (:customerId data)} {:connection (:crm data) :timeout-ms 5000})]
    {:id (:customerId data) :name (:name customer)}))"#,
            ),
            (
                "02_branching_if_case_cond",
                r#"(ns corpus.tier-pricing (:require [runtara.core :as wf]))
(def config {:name "Tier Pricing" :inputs {:status {:type :string :required true} :amount {:type :number :required true}}})
(defn run [data]
  (let [tier (cond (>= (:amount data) 1000) "enterprise"
                   (and (>= (:amount data) 100) (< (:amount data) 1000)) "pro"
                   :else "starter")]
    (case (:status data)
      "paid" (if (= tier "enterprise") {:tier tier :discount 0.2} {:tier tier :discount 0.05})
      "pending" {:tier tier :discount 0.0}
      (fail {:category :permanent :code "INVALID_STATUS" :message (str "Unknown status: " (:status data)) :id "bad-status"}))))"#,
            ),
            (
                "03_parallel_fanout_join",
                r#"(ns corpus.parallel-enrichment (:require [runtara.core :as wf] [hubspot :as hubspot] [warehouse :as warehouse]))
(def config {:name "Parallel Enrichment" :inputs {:orderId {:type :string :required true}}})
(defn run [data]
  (let [order (future (hubspot/get-order {:id (:orderId data)})) stock (future (warehouse/reserve {:sku (:orderId data)}))]
    {:order @order :stock @stock}))"#,
            ),
            (
                "04_split_nested_and_options",
                r#"(ns corpus.batch-reserve (:require [runtara.core :as wf] [warehouse :as warehouse]))
(def config {:name "Batch Reserve" :inputs {:orders {:type :array :required true}}})
(defn run [data]
  (let [batches ^{:parallelism 4} (map-indexed (fn [i order] ^{:id "reserve-lines"} (map-indexed (fn [j line] (warehouse/reserve {:sku (:sku line) :orderIdx i :lineIdx j} {:id "reserve-sku"})) (:lines order))) (:orders data))]
    {:results (:items batches) :hasFailures (:hasFailures batches)}))"#,
            ),
            (
                "05_while_polling_loop",
                r#"(ns corpus.poll-job (:require [runtara.core :as wf] [http :as http]))
(def config {:name "Poll Job" :inputs {:jobUrl {:type :string :required true}}})
(defn run [data]
  (let [polled ^{:timeout-ms 60000} (loop [prev nil idx 0] (if (and (< idx 5) (and (< idx 5) (not= (:status prev) "done"))) (recur (do (wf/delay 2000 {:id "backoff"}) (http/http-request {:url (:jobUrl data)} {:id "check-job"})) (inc idx)) prev))]
    {:iterations (:iterations polled) :final (:output polled)}))"#,
            ),
            (
                "06_filter_and_group_by",
                r#"(ns corpus.group-active-orders (:require [runtara.core :as wf]))
(def config {:name "Group Active Orders" :inputs {:orders {:type :array :required true}}})
(defn run [data]
  (let [active (filter (fn [o] (= (:active o) true)) (:orders data))
        grouped (group-by (fn [o] (:statusCode o)) active)]
    {:totalGroups (count grouped) :firstOkId (get-in grouped ["200" 0 :id])}))"#,
            ),
            (
                "07_wait_for_signal_with_on_wait",
                r#"(ns corpus.manager-approval (:require [runtara.core :as wf] [http :as http]))
(def config {:name "Manager Approval" :inputs {:caseId {:type :string :required true} :webhookUrl {:type :string :required true}}})
(defn run [data {:keys [run]}]
  (let [decision (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:decision {:type :string :required true :enum ["approve" "reject"]}
                                      :reason {:type :string}}
                    :action {:key "case_review" :correlation {:caseId (:caseId data)} :context {:instanceId (:instanceId run)}}}
                   {:on-wait (fn [sig]
                               (http/http-request {:url (:webhookUrl data) :body {:signalId sig :caseId (:caseId data)}} {:id "notify-approver"}))})]
    decision))"#,
            ),
            (
                "08_wait_for_instances",
                r#"(ns corpus.fanout-children (:require [runtara.core :as wf]))
(def config {:name "Fan-Out Children" :inputs {:childIds {:type :array :required true}}})
(defn run [data]
  (let [settled (wf/wait-for-instances (:childIds data) {:mode :any :deadline-ms 3600000})]
    {:resolution (:resolution settled) :finished (:finished settled)}))"#,
            ),
            (
                "09_try_catch_error_routing",
                r#"(ns corpus.resilient-fetch (:require [runtara.core :as wf] [http :as http]))
(def config {:name "Resilient Fetch" :inputs {:url {:type :string :required true}}})
(defn run [data]
  (try
    (fn []
      (let [resp (http/http-request {:url (:url data)} {:max-retries 3 :retry-delay-ms 500})]
        {:ok true :body (:body resp)}))
    (fn [err]
      (cond
        (= (:category err) "transient")
        (do (wf/log :warning (str "Transient error: " (:message err)) {:id "warn-transient"})
            {:ok false :retryable true :code (:code err)})
        :else
        (fail {:category :permanent :code "FATAL" :message (:message err) :severity :critical :id "fatal-err"})))))"#,
            ),
            (
                "10_ai_agent_full",
                r#"(ns corpus.support-triage (:require [runtara.core :as wf]))
(def config {:name "Support Triage" :inputs {:prompt {:type :string :required true} :sessionId {:type :string :required true} :llm {:type :connection :integration "openai" :required true} :crmMcp {:type :connection :integration "mcp" :required true}}})
(defn run [data]
  (let [reply (wf/ai-agent
                {:connection (:llm data) :model "gpt-4o" :temperature 0.2 :max-iterations 8 :turn-timeout-ms 60000
                 :system "Triage customer requests and ask before refunds." :user (:prompt data)
                 :memory {:agent-id "memory" :conversation-id (:sessionId data) :compaction {:max-messages 40 :strategy :sliding-window}}
                 :mcp {:crm {:connection (:crmMcp data)}}
                 :tools {:lookup-order {:tool-type :agent :description "Look up an order" :agent-id "orders" :capability-id "get-order" :fixed-inputs {:includeItems true}}
                         :ask-human {:tool-type :wait-for-signal :description "Request human approval" :timeout-ms 3600000 :response-schema {:approved {:type :boolean :required true}}}}
                 :output-schema {:decision {:type :string :required true :enum ["resolved" "escalated"]} :summary {:type :string :required true}}})]
    reply))"#,
            ),
            (
                "11_state_and_label_concurrency",
                r#"(ns corpus.stateful-order (:require [runtara.core :as wf]))
(def config {:name "Stateful Order" :label-concurrency :queue :label-required true :keep-latest-per-label true :carry-state-forward true :state {:stage {:type :string :enum ["new" "done"]} :updatedAt {:type :string :format "date-time"}}})
(defn run [_]
  (let [prev (wf/get-state)
        _ (wf/set-state {:stage "done" :updatedAt "2026-11-28T09:00:00Z"} {:id "mark-done"})]
    {:previousStage (:stage prev) :currentStage "done"}))"#,
            ),
            (
                "12_embed_delay_log_error",
                r#"(ns corpus.orchestrate-child (:require [runtara.core :as wf] [workflow.child-sync-wf :as child-sync]))
(def config {:name "Orchestrate Child" :variables {:env {:type :string :value "prod"}} :inputs {:orderId {:type :string :required true}}})
(defn run [data {:keys [variables]}]
  (let [_ (wf/log :info (str "Starting " (:orderId data) " in " (:env variables)) {:id "log-start"})
        _ (wf/delay 1000 {:id "initial-wait"})
        child (child-sync/run {:orderId (:orderId data)} {:timeout-ms 30000})]
    (if (:ok child)
      child
      (fail {:category :permanent :code "CHILD_FAILED" :message "Child sync returned failure" :id "err-child"}))))"#,
            ),
            (
                "edge_try_in_let",
                r#"(ns edge.try-in-let (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [res (try
              (fn [] (http/http-request {:url (:url data)}))
              (fn [err] (wf/log :warning (:code err) {:id "warn-catch"}) {:fallback true}))
        after (http/http-request {:url (:next data)})]
    {:res res :after after}))"#,
            ),
            (
                "edge_try_in_let_with_split",
                r#"(ns edge.try-in-let-split (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [a (try
            (fn [] (http/http-request {:url "https://a"}))
            (fn [err] (wf/log :warning "c" {:id "catch-log"}) {:fb true}))
        b (map-indexed (fn [idx item] (wf/log :info (str item) {:id "in-split"})) (:items data))]
    {:a a :b b}))"#,
            ),
            (
                "edge_colliding_ids_and_do_and_parallel_compound",
                r#"(ns edge.collisions (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [x (http/http-request {:url (:u1 data)})
        x (http/http-request {:url (:u2 data)})
        par (let [a (future (do
                      (wf/log :info "branch a" {:id "log-a"})
                      (http/http-request {:url (:u3 data)} {:id "req-a"}))) b (future (if (:flag data)
                      (http/http-request {:url (:u4 data)} {:id "req-b1"})
                      (http/http-request {:url (:u5 data)} {:id "req-b2"})))] {:a @a :b @b})]
    {:x x :par par}))"#,
            ),
            (
                "edge_helper_calls_round_trip",
                r#"(ns edge.helpers (:require [runtara.core :as wf] [http :as http]))
(defn- is-ok? [x] (= (:ok x) true))
(defn- fmt-url [base id] (str base "/" id))
(defn run [data]
  (let [good (filter is-ok? (:items data))
        u (fmt-url (:base data) (count good))
        resp (http/http-request {:url u})]
    resp))"#,
            ),
        ];

        for (name, src) in corpus_sources {
            assert_flow_lowering_parity(name, src);
            // Also verify formatted round-trip preserves exact parity!
            let wf = parse_workflow(src).unwrap();
            let formatted = format_workflow(&wf);
            assert_flow_lowering_parity(&format!("{name}::formatted"), &formatted);
        }

        // Explicitly assert Finish.runtime_step_id maps to the primary normal-path Finish step
        // (not a cloned catch-arm continuation Finish) for `let`-bound `try`.
        let try_let_wf = parse_workflow(corpus_sources[12].1).unwrap();
        let try_let_view = project_flow_graph_with_options(
            &try_let_wf,
            Some(corpus_sources[12].1),
            None,
            &FlowProjectionOptions::default(),
        );
        let try_let_finish = try_let_view
            .nodes
            .iter()
            .find(|n| n.kind == FlowNodeKind::Finish)
            .unwrap();
        assert_eq!(
            try_let_finish.runtime_step_id.as_deref(),
            Some("finish_1"),
            "edge_try_in_let Finish must match primary normal-path finish_1, not catch clone"
        );
    }
}
