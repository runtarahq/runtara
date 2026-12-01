// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static lexical-scope and state-key data-flow analyzer for Runtara DSL 4.0 Lisp.
//!
//! Computes producer→consumer dependencies (`DataFlowRead`, `DataFlowEdge`) aligned
//! 1:1 with `FlowNode.id`s emitted by [`super::flow_projection`], including:
//! - `(defn run [data ctx])` destructuring -> `"start"` (`WorkflowInput`)
//! - `(let [...])` sequential lexical binding, destructuring, and shadowing
//! - future attribution: `@name` reads the branch of its futures group
//! - Container scope variables (`split` item/index, `while` prev/index, `try` err, `on-wait` signal)
//! - Workflow state writes (`wf/set-state`) -> reads (`wf/get-state`) + `:carry-state-forward`
//! - `(defn- ...)` helper call attribution (`calls_helpers`) and argument read tracking
//! - Transitive bridging (`"x → y"`) when pure `Binding` chips are collapsed

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::ast::*;

/// Category of a static data-flow dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum DataFlowKind {
    /// Lexical binding from an upstream `let` step, pure binding chip, or future.
    Binding,
    /// Workflow input parameter (`data`, `variables`, `run`, or destructured input keys).
    WorkflowInput,
    /// Container-scoped variable (`split` item/index, `while` prev/index, `try` error, `on-wait` signal).
    ScopeVar,
    /// Workflow state write->read (`wf/set-state {:k ...}` -> `wf/get-state`).
    State,
}

/// One upstream variable/field read recorded on a `FlowNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DataFlowRead {
    pub binding: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    pub producer_node_id: String,
    pub kind: DataFlowKind,
}

/// Directed producer->consumer data-flow edge for canvas overlay rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DataFlowEdge {
    pub id: String,
    pub from_node_id: String,
    pub to_node_id: String,
    pub binding: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<Vec<String>>,
    pub kind: DataFlowKind,
    /// True when bridged across one or more hidden pure `Binding` chips (`includePureBindings = false`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transitive: bool,
}

/// Complete static data-flow analysis result for a [`LispWorkflow`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DataFlowAnalysis {
    pub reads_by_node: BTreeMap<String, Vec<DataFlowRead>>,
    pub writes_by_node: BTreeMap<String, Vec<String>>,
    pub calls_helpers_by_node: BTreeMap<String, Vec<String>>,
    pub edges: Vec<DataFlowEdge>,
    pub pure_binding_nodes: BTreeSet<String>,
}

/// Deterministic `FlowNode.id` assignment shared between `dataflow.rs` and `flow_projection.rs`.
pub(crate) struct NodeIdMap {
    pub let_binding_ids: HashMap<*const LetBinding, String>,
    pub expr_node_ids: HashMap<*const Expr, String>,
    pub pure_binding_ids: BTreeSet<String>,
    pub pure_binding_order: Vec<String>,
    used_ids: HashSet<String>,
    synthetic_counter: usize,
}

impl NodeIdMap {
    pub(crate) fn build(wf: &LispWorkflow) -> Self {
        let mut map = Self {
            let_binding_ids: HashMap::new(),
            expr_node_ids: HashMap::new(),
            pure_binding_ids: BTreeSet::new(),
            pure_binding_order: Vec::new(),
            used_ids: HashSet::from(["start".to_string(), "finish".to_string()]),
            synthetic_counter: 0,
        };
        map.visit(&wf.body.node, None);
        map
    }

    pub(crate) fn alloc_id(&mut self, preferred: Option<&str>, prefix: &str) -> String {
        if let Some(name) = preferred.filter(|n| !n.is_empty() && *n != "_") {
            if self.used_ids.insert(name.to_string()) {
                return name.to_string();
            }
            let mut n = 2usize;
            loop {
                let cand = format!("{name}:{n}");
                if self.used_ids.insert(cand.clone()) {
                    return cand;
                }
                n += 1;
            }
        }
        loop {
            self.synthetic_counter += 1;
            let cand = format!("{prefix}:{}", self.synthetic_counter);
            if self.used_ids.insert(cand.clone()) {
                return cand;
            }
        }
    }

    fn visit(&mut self, expr: &Expr, binding_name: Option<&str>) {
        match expr {
            Expr::Let { bindings, body } => {
                // A `let` that is only a futures group is named as the group.
                let group_name = if super::ui_edits::is_futures_let(expr) {
                    binding_name
                } else {
                    None
                };
                for b in bindings {
                    let b_name = b.pattern.step_name().or(group_name);
                    if b.value.node.is_effectful() {
                        self.visit(&b.value.node, b_name);
                    } else {
                        let id = self.alloc_id(b_name, "bind");
                        self.let_binding_ids
                            .insert(b as *const LetBinding, id.clone());
                        self.pure_binding_ids.insert(id.clone());
                        self.pure_binding_order.push(id);
                    }
                }
                self.visit(&body.node, binding_name);
            }
            Expr::Do(exprs) => {
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    self.visit(&e.node, if is_last { binding_name } else { None });
                }
            }
            Expr::Recur(args) => {
                for a in args {
                    self.visit(&a.node, None);
                }
            }
            Expr::Parallel { branches } => {
                let id = self.alloc_id(binding_name, "parallel");
                self.expr_node_ids.insert(expr as *const Expr, id);
                for br in branches {
                    self.visit(&br.value.node, Some(&br.name.node));
                }
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                let id = self.alloc_id(binding_name, "if");
                self.expr_node_ids.insert(expr as *const Expr, id);
                self.visit(&then_branch.node, None);
                if let Some(el) = else_branch {
                    self.visit(&el.node, None);
                }
            }
            Expr::Case {
                arms, else_branch, ..
            } => {
                let id = self.alloc_id(binding_name, "case");
                self.expr_node_ids.insert(expr as *const Expr, id);
                for (_, arm) in arms {
                    self.visit(&arm.node, None);
                }
                if let Some(el) = else_branch {
                    self.visit(&el.node, None);
                }
            }
            Expr::Cond { arms, else_branch } => {
                let id = self.alloc_id(binding_name, "cond");
                self.expr_node_ids.insert(expr as *const Expr, id);
                for (_, arm) in arms {
                    self.visit(&arm.node, None);
                }
                if let Some(el) = else_branch {
                    self.visit(&el.node, None);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                let id = self.alloc_id(binding_name, "try");
                self.expr_node_ids.insert(expr as *const Expr, id);
                self.visit(&body.node, None);
                for (_, h) in catch_arms {
                    self.visit(&h.node, None);
                }
                if let Some(el) = else_branch {
                    self.visit(&el.node, None);
                }
            }
            step if step.is_effect_step() => {
                let id = self.alloc_id(step.explicit_id().or(binding_name), step_prefix(step));
                self.expr_node_ids.insert(expr as *const Expr, id);
                match step {
                    Expr::Split(s) => self.visit(&s.body.node, None),
                    Expr::Loop(l) => {
                        for b in &l.bindings {
                            self.visit(&b.value.node, None);
                        }
                        self.visit(&l.body.node, None);
                    }
                    Expr::WaitForSignal(w) => {
                        if let Some(ow) = &w.on_wait {
                            self.visit(&ow.body.node, None);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn step_prefix(expr: &Expr) -> &'static str {
    match expr {
        Expr::Agent(_) => "Agent",
        Expr::AiAgent(_) => "AiAgent",
        Expr::EmbedWorkflow(_) => "EmbedWorkflow",
        Expr::Split(_) => "Split",
        Expr::Loop(_) => "While",
        Expr::Delay(_) => "Delay",
        Expr::Journal(_) => "Journal",
        Expr::WaitForSignal(_) => "WaitForSignal",
        Expr::WaitForInstances(_) => "WaitForInstances",
        Expr::SetState(_) => "SetState",
        Expr::GetState(_) => "GetState",
        Expr::Log(_) => "Log",
        Expr::Error(_) => "Error",
        _ => "Expr",
    }
}

/// Analyze lexical-scope, container-scope, parallel-branch, helper, and state data-flow in `wf`.
pub fn analyze_dataflow(wf: &LispWorkflow) -> DataFlowAnalysis {
    let ids = NodeIdMap::build(wf);
    analyze_dataflow_with_ids(wf, &ids)
}

pub(crate) fn analyze_dataflow_with_ids(wf: &LispWorkflow, ids: &NodeIdMap) -> DataFlowAnalysis {
    let mut analyzer = Analyzer {
        ids,
        reads_by_node: BTreeMap::new(),
        writes_by_node: BTreeMap::new(),
        calls_helpers_by_node: BTreeMap::new(),
        pure_binding_nodes: ids.pure_binding_ids.clone(),
        pure_binding_order: ids.pure_binding_order.clone(),
    };

    let mut scope: HashMap<String, Producer> = HashMap::new();
    let mut start_writes = Vec::new();

    match &wf.run_params.data {
        DataParam::Wildcard => {}
        DataParam::Ident(name) => {
            if name != "_" {
                scope.insert(
                    name.clone(),
                    Producer::node("start", DataFlowKind::WorkflowInput),
                );
                start_writes.push(name.clone());
            }
        }
        DataParam::Destructured { keys, defaults } => {
            for def in defaults.values() {
                analyzer.collect_pure_reads(&def.node, "start", &scope);
            }
            for k in keys {
                scope.insert(
                    k.clone(),
                    Producer::node("start", DataFlowKind::WorkflowInput),
                );
                start_writes.push(k.clone());
            }
        }
    }
    if let Some(ctx_param) = &wf.run_params.ctx {
        match ctx_param {
            CtxParam::Ident(name) => {
                if name != "_" {
                    scope.insert(
                        name.clone(),
                        Producer::node("start", DataFlowKind::WorkflowInput),
                    );
                    start_writes.push(name.clone());
                }
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    scope.insert(
                        k.clone(),
                        Producer::node("start", DataFlowKind::WorkflowInput),
                    );
                    start_writes.push(k.clone());
                }
            }
        }
    }
    if !start_writes.is_empty() {
        analyzer
            .writes_by_node
            .insert("start".to_string(), start_writes);
    }

    let mut state_writers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if wf.carry_state_forward == Some(true) {
        if wf.state.is_empty() {
            state_writers.insert("*".to_string(), vec!["start".to_string()]);
        } else {
            for key in wf.state.keys() {
                state_writers.insert(key.clone(), vec!["start".to_string()]);
            }
        }
    }

    analyzer.walk_expr(
        &wf.body.node,
        &mut scope,
        &mut state_writers,
        Some("finish"),
    );

    let edges = build_direct_edges(&analyzer.reads_by_node);
    DataFlowAnalysis {
        reads_by_node: analyzer.reads_by_node,
        writes_by_node: analyzer.writes_by_node,
        calls_helpers_by_node: analyzer.calls_helpers_by_node,
        edges,
        pure_binding_nodes: analyzer.pure_binding_nodes,
    }
}

/// Project `DataFlowEdge`s for the canvas, bridging across hidden pure `Binding` chips when
/// `include_pure_bindings == false`.
pub fn project_dataflow_edges(
    analysis: &DataFlowAnalysis,
    include_pure_bindings: bool,
) -> Vec<DataFlowEdge> {
    if include_pure_bindings {
        return analysis.edges.clone();
    }

    let hidden = &analysis.pure_binding_nodes;
    // Resolve every hidden pure binding node to its visible root producers (in topological order,
    // using fixed-point iteration in case BTreeMap iteration order differs from lexical order).
    // Map: hidden_node_id -> Vec<(root_visible_node_id, chain_string, root_kind)>
    let mut resolved: HashMap<String, Vec<(String, String, DataFlowKind)>> = HashMap::new();
    let max_iters = hidden.len().saturating_add(1);
    for _ in 0..max_iters {
        let mut changed = false;
        for h_id in hidden {
            let mut next_entries: Vec<(String, String, DataFlowKind)> = Vec::new();
            if let Some(reads) = analysis.reads_by_node.get(h_id) {
                for r in reads {
                    if !hidden.contains(&r.producer_node_id) {
                        let entry = (r.producer_node_id.clone(), r.binding.clone(), r.kind);
                        if !next_entries.contains(&entry) {
                            next_entries.push(entry);
                        }
                    } else if let Some(up) = resolved.get(&r.producer_node_id) {
                        for (root_id, chain, kind) in up {
                            let bridged = format!("{chain} → {}", r.binding);
                            let entry = (root_id.clone(), bridged, *kind);
                            if !next_entries.contains(&entry) {
                                next_entries.push(entry);
                            }
                        }
                    }
                }
            }
            if resolved.get(h_id) != Some(&next_entries) {
                resolved.insert(h_id.clone(), next_entries);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut aggregated: Vec<AggregatedEdge> = Vec::new();
    let mut index_map: HashMap<EdgeKey, usize> = HashMap::new();

    for (to_node_id, reads) in &analysis.reads_by_node {
        if hidden.contains(to_node_id) {
            continue;
        }
        for r in reads {
            if !hidden.contains(&r.producer_node_id) {
                if r.producer_node_id == *to_node_id {
                    continue;
                }
                push_aggregated_edge(
                    &mut aggregated,
                    &mut index_map,
                    r.producer_node_id.clone(),
                    to_node_id.clone(),
                    r.binding.clone(),
                    r.kind,
                    false,
                    &r.path,
                );
            } else if let Some(roots) = resolved.get(&r.producer_node_id) {
                for (root_id, chain, root_kind) in roots {
                    if root_id == to_node_id {
                        continue;
                    }
                    let bridged_binding = format!("{chain} → {}", r.binding);
                    push_aggregated_edge(
                        &mut aggregated,
                        &mut index_map,
                        root_id.clone(),
                        to_node_id.clone(),
                        bridged_binding,
                        *root_kind,
                        true,
                        &r.path,
                    );
                }
            }
        }
    }

    finalize_edges(aggregated)
}

type EdgeKey = (String, String, String, DataFlowKind, bool);
type AggregatedEdge = (EdgeKey, Vec<Vec<String>>);

#[allow(clippy::too_many_arguments)]
fn push_aggregated_edge(
    aggregated: &mut Vec<AggregatedEdge>,
    index_map: &mut HashMap<EdgeKey, usize>,
    from_node_id: String,
    to_node_id: String,
    binding: String,
    kind: DataFlowKind,
    transitive: bool,
    path: &[String],
) {
    let key = (from_node_id, to_node_id, binding, kind, transitive);
    let idx = if let Some(&existing) = index_map.get(&key) {
        existing
    } else {
        let i = aggregated.len();
        index_map.insert(key.clone(), i);
        aggregated.push((key, Vec::new()));
        i
    };
    if !path.is_empty() {
        let paths = &mut aggregated[idx].1;
        if !paths.iter().any(|p| p.as_slice() == path) {
            paths.push(path.to_vec());
        }
    }
}

fn finalize_edges(aggregated: Vec<AggregatedEdge>) -> Vec<DataFlowEdge> {
    aggregated
        .into_iter()
        .enumerate()
        .map(
            |(idx, ((from_node_id, to_node_id, binding, kind, transitive), paths))| DataFlowEdge {
                id: format!("df:{idx}:{from_node_id}->{to_node_id}"),
                from_node_id,
                to_node_id,
                binding,
                paths,
                kind,
                transitive,
            },
        )
        .collect()
}

fn build_direct_edges(reads_by_node: &BTreeMap<String, Vec<DataFlowRead>>) -> Vec<DataFlowEdge> {
    let mut aggregated: Vec<AggregatedEdge> = Vec::new();
    let mut index_map: HashMap<EdgeKey, usize> = HashMap::new();

    for (to_node_id, reads) in reads_by_node {
        for r in reads {
            if r.producer_node_id == *to_node_id {
                continue;
            }
            push_aggregated_edge(
                &mut aggregated,
                &mut index_map,
                r.producer_node_id.clone(),
                to_node_id.clone(),
                r.binding.clone(),
                r.kind,
                false,
                &r.path,
            );
        }
    }

    finalize_edges(aggregated)
}

#[derive(Debug, Clone)]
enum Producer {
    Node {
        node_id: String,
        kind: DataFlowKind,
        parallel_branches: BTreeMap<String, String>,
    },
    LambdaLocal,
}

impl Producer {
    fn node(node_id: impl Into<String>, kind: DataFlowKind) -> Self {
        Self::Node {
            node_id: node_id.into(),
            kind,
            parallel_branches: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ExprOutcome {
    terminal_node_id: Option<String>,
    parallel_branches: BTreeMap<String, String>,
}

struct Analyzer<'a> {
    ids: &'a NodeIdMap,
    reads_by_node: BTreeMap<String, Vec<DataFlowRead>>,
    writes_by_node: BTreeMap<String, Vec<String>>,
    calls_helpers_by_node: BTreeMap<String, Vec<String>>,
    pure_binding_nodes: BTreeSet<String>,
    #[allow(dead_code)]
    pure_binding_order: Vec<String>,
}

impl<'a> Analyzer<'a> {
    fn record_read(&mut self, consumer_node_id: &str, read: DataFlowRead) {
        let entry = self
            .reads_by_node
            .entry(consumer_node_id.to_string())
            .or_default();
        if !entry.contains(&read) {
            entry.push(read);
        }
    }

    fn record_write(&mut self, producer_node_id: &str, name: &str) {
        if name.is_empty() || name == "_" {
            return;
        }
        let entry = self
            .writes_by_node
            .entry(producer_node_id.to_string())
            .or_default();
        if !entry.iter().any(|w| w == name) {
            entry.push(name.to_string());
        }
    }

    fn record_helper_call(&mut self, caller_node_id: &str, helper_name: &str) {
        let entry = self
            .calls_helpers_by_node
            .entry(caller_node_id.to_string())
            .or_default();
        if !entry.iter().any(|h| h == helper_name) {
            entry.push(helper_name.to_string());
        }
    }

    fn walk_expr(
        &mut self,
        expr: &Expr,
        scope: &mut HashMap<String, Producer>,
        state_writers: &mut BTreeMap<String, Vec<String>>,
        tail_consumer: Option<&str>,
    ) -> ExprOutcome {
        match expr {
            Expr::Let { bindings, body } => {
                let mut child_scope = scope.clone();
                let mut last_outcome = ExprOutcome::default();
                for b in bindings {
                    if b.value.node.is_effectful() {
                        let outcome =
                            self.walk_expr(&b.value.node, &mut child_scope, state_writers, None);
                        if let Some(prod_id) = outcome.terminal_node_id.clone() {
                            for def in b.pattern.default_exprs() {
                                self.collect_pure_reads(&def.node, &prod_id, &child_scope);
                            }
                            if let (LetPattern::Keys { keys, .. }, Expr::Parallel { .. }) =
                                (&b.pattern, &b.value.node)
                            {
                                for k in keys {
                                    let target_id = outcome
                                        .parallel_branches
                                        .get(&k.node)
                                        .cloned()
                                        .unwrap_or_else(|| prod_id.clone());
                                    self.record_write(&target_id, &k.node);
                                    child_scope.insert(
                                        k.node.clone(),
                                        Producer::node(target_id, DataFlowKind::Binding),
                                    );
                                }
                            } else {
                                for name in b.pattern.bound_names() {
                                    self.record_write(&prod_id, name);
                                    child_scope.insert(
                                        name.to_string(),
                                        Producer::Node {
                                            node_id: prod_id.clone(),
                                            kind: DataFlowKind::Binding,
                                            parallel_branches: outcome.parallel_branches.clone(),
                                        },
                                    );
                                }
                            }
                        }
                        last_outcome = outcome;
                    } else {
                        let node_id = self
                            .ids
                            .let_binding_ids
                            .get(&(b as *const LetBinding))
                            .cloned()
                            .unwrap_or_else(|| "bind".to_string());
                        self.collect_pure_reads(&b.value.node, &node_id, &child_scope);
                        for def in b.pattern.default_exprs() {
                            self.collect_pure_reads(&def.node, &node_id, &child_scope);
                        }
                        for name in b.pattern.bound_names() {
                            self.record_write(&node_id, name);
                            child_scope.insert(
                                name.to_string(),
                                Producer::node(node_id.clone(), DataFlowKind::Binding),
                            );
                        }
                        last_outcome = ExprOutcome {
                            terminal_node_id: Some(node_id),
                            parallel_branches: BTreeMap::new(),
                        };
                    }
                }
                let body_outcome =
                    self.walk_expr(&body.node, &mut child_scope, state_writers, tail_consumer);
                if body_outcome.terminal_node_id.is_some() {
                    body_outcome
                } else {
                    last_outcome
                }
            }
            // A `recur`'s arguments (a step among them) run before the next iteration.
            Expr::Recur(args) => {
                for a in args {
                    self.walk_expr(&a.node, scope, state_writers, None);
                }
                ExprOutcome::default()
            }
            Expr::Do(exprs) => {
                let mut last = ExprOutcome::default();
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    let out = self.walk_expr(
                        &e.node,
                        scope,
                        state_writers,
                        if is_last { tail_consumer } else { None },
                    );
                    if out.terminal_node_id.is_some() {
                        last = out;
                    }
                }
                last
            }
            Expr::Parallel { branches } => {
                let par_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "parallel".to_string());
                let mut parallel_branches = BTreeMap::new();
                let mut branch_states = Vec::with_capacity(branches.len());
                for br in branches {
                    let mut br_scope = scope.clone();
                    let mut br_state = state_writers.clone();
                    let br_out =
                        self.walk_expr(&br.value.node, &mut br_scope, &mut br_state, Some(&par_id));
                    if let Some(term_id) = br_out.terminal_node_id {
                        parallel_branches.insert(br.name.node.clone(), term_id);
                    }
                    branch_states.push(br_state);
                }
                merge_state_writers(state_writers, &branch_states, false);
                ExprOutcome {
                    terminal_node_id: Some(par_id),
                    parallel_branches,
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                self.collect_pure_reads(&cond.node, &if_id, scope);
                let mut branch_states = Vec::new();
                let mut then_scope = scope.clone();
                let mut then_state = state_writers.clone();
                self.walk_expr(
                    &then_branch.node,
                    &mut then_scope,
                    &mut then_state,
                    tail_consumer.or(Some(&if_id)),
                );
                branch_states.push(then_state);
                if let Some(el) = else_branch {
                    let mut else_scope = scope.clone();
                    let mut else_state = state_writers.clone();
                    self.walk_expr(
                        &el.node,
                        &mut else_scope,
                        &mut else_state,
                        tail_consumer.or(Some(&if_id)),
                    );
                    branch_states.push(else_state);
                }
                merge_state_writers(state_writers, &branch_states, else_branch.is_some());
                ExprOutcome {
                    terminal_node_id: Some(if_id),
                    parallel_branches: BTreeMap::new(),
                }
            }
            Expr::Cond { arms, else_branch } => {
                let cond_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "cond".to_string());
                let mut branch_states = Vec::new();
                for (test_expr, arm_expr) in arms {
                    self.collect_pure_reads(&test_expr.node, &cond_id, scope);
                    let mut arm_scope = scope.clone();
                    let mut arm_state = state_writers.clone();
                    self.walk_expr(
                        &arm_expr.node,
                        &mut arm_scope,
                        &mut arm_state,
                        tail_consumer.or(Some(&cond_id)),
                    );
                    branch_states.push(arm_state);
                }
                if let Some(el) = else_branch {
                    let mut else_scope = scope.clone();
                    let mut else_state = state_writers.clone();
                    self.walk_expr(
                        &el.node,
                        &mut else_scope,
                        &mut else_state,
                        tail_consumer.or(Some(&cond_id)),
                    );
                    branch_states.push(else_state);
                }
                merge_state_writers(state_writers, &branch_states, else_branch.is_some());
                ExprOutcome {
                    terminal_node_id: Some(cond_id),
                    parallel_branches: BTreeMap::new(),
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                let case_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "case".to_string());
                self.collect_pure_reads(&scrutinee.node, &case_id, scope);
                let mut branch_states = Vec::new();
                for (_, arm_expr) in arms {
                    let mut arm_scope = scope.clone();
                    let mut arm_state = state_writers.clone();
                    self.walk_expr(
                        &arm_expr.node,
                        &mut arm_scope,
                        &mut arm_state,
                        tail_consumer.or(Some(&case_id)),
                    );
                    branch_states.push(arm_state);
                }
                if let Some(el) = else_branch {
                    let mut else_scope = scope.clone();
                    let mut else_state = state_writers.clone();
                    self.walk_expr(
                        &el.node,
                        &mut else_scope,
                        &mut else_state,
                        tail_consumer.or(Some(&case_id)),
                    );
                    branch_states.push(else_state);
                }
                merge_state_writers(state_writers, &branch_states, else_branch.is_some());
                ExprOutcome {
                    terminal_node_id: Some(case_id),
                    parallel_branches: BTreeMap::new(),
                }
            }
            Expr::Try {
                body,
                error_var,
                catch_arms,
                else_branch,
            } => {
                let try_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "try".to_string());
                let mut body_scope = scope.clone();
                let mut body_state = state_writers.clone();
                self.walk_expr(
                    &body.node,
                    &mut body_scope,
                    &mut body_state,
                    tail_consumer.or(Some(&try_id)),
                );

                let mut catch_scope = scope.clone();
                if error_var.node != "_" {
                    catch_scope.insert(
                        error_var.node.clone(),
                        Producer::node(try_id.clone(), DataFlowKind::ScopeVar),
                    );
                    self.record_write(&try_id, &error_var.node);
                }
                let mut branch_states = vec![body_state];
                for (cond_expr, handler_expr) in catch_arms {
                    self.collect_pure_reads(&cond_expr.node, &try_id, &catch_scope);
                    let mut h_scope = catch_scope.clone();
                    let mut h_state = state_writers.clone();
                    self.walk_expr(
                        &handler_expr.node,
                        &mut h_scope,
                        &mut h_state,
                        tail_consumer.or(Some(&try_id)),
                    );
                    branch_states.push(h_state);
                }
                if let Some(el) = else_branch {
                    let mut el_scope = catch_scope;
                    let mut el_state = state_writers.clone();
                    self.walk_expr(
                        &el.node,
                        &mut el_scope,
                        &mut el_state,
                        tail_consumer.or(Some(&try_id)),
                    );
                    branch_states.push(el_state);
                }
                merge_state_writers(state_writers, &branch_states, false);
                ExprOutcome {
                    terminal_node_id: Some(try_id),
                    parallel_branches: BTreeMap::new(),
                }
            }
            step if step.is_effect_step() => {
                let step_id = self
                    .ids
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| step_prefix(step).to_string());
                self.walk_effect_step(step, &step_id, scope, state_writers);
                ExprOutcome {
                    terminal_node_id: Some(step_id),
                    parallel_branches: BTreeMap::new(),
                }
            }
            other => {
                if let Some(consumer_id) = tail_consumer {
                    self.collect_pure_reads(other, consumer_id, scope);
                }
                ExprOutcome::default()
            }
        }
    }

    fn walk_effect_step(
        &mut self,
        step: &Expr,
        step_id: &str,
        scope: &HashMap<String, Producer>,
        state_writers: &mut BTreeMap<String, Vec<String>>,
    ) {
        match step {
            Expr::Agent(a) => {
                if let Some(conn) = &a.connection {
                    self.collect_pure_reads(&conn.node, step_id, scope);
                }
                if let Some(t) = &a.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                for val in a.input.values() {
                    self.collect_pure_reads(&val.node, step_id, scope);
                }
            }
            Expr::AiAgent(a) => {
                if let Some(conn) = &a.connection {
                    self.collect_pure_reads(&conn.node, step_id, scope);
                }
                self.collect_pure_reads(&a.system.node, step_id, scope);
                self.collect_pure_reads(&a.user.node, step_id, scope);
                if let Some(m) = &a.model {
                    self.collect_pure_reads(&m.node, step_id, scope);
                }
                if let Some(t) = &a.temperature {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                if let Some(mt) = &a.max_tokens {
                    self.collect_pure_reads(&mt.node, step_id, scope);
                }
                if let Some(t) = &a.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                if let Some(mem) = &a.memory {
                    if let Some(c) = &mem.connection {
                        self.collect_pure_reads(&c.node, step_id, scope);
                    }
                    self.collect_pure_reads(&mem.conversation_id.node, step_id, scope);
                }
                for mcp in a.mcp.values() {
                    self.collect_pure_reads(&mcp.connection.node, step_id, scope);
                }
                for tool in a.tools.values() {
                    match tool {
                        LispAiTool::Agent {
                            connection,
                            fixed_inputs,
                            timeout_ms,
                            ..
                        } => {
                            if let Some(c) = connection {
                                self.collect_pure_reads(&c.node, step_id, scope);
                            }
                            for v in fixed_inputs.values() {
                                self.collect_pure_reads(&v.node, step_id, scope);
                            }
                            if let Some(t) = timeout_ms {
                                self.collect_pure_reads(&t.node, step_id, scope);
                            }
                        }
                        LispAiTool::EmbedWorkflow {
                            fixed_inputs,
                            timeout_ms,
                            ..
                        } => {
                            for v in fixed_inputs.values() {
                                self.collect_pure_reads(&v.node, step_id, scope);
                            }
                            if let Some(t) = timeout_ms {
                                self.collect_pure_reads(&t.node, step_id, scope);
                            }
                        }
                        LispAiTool::WaitForSignal {
                            timeout_ms, action, ..
                        } => {
                            if let Some(t) = timeout_ms {
                                self.collect_pure_reads(&t.node, step_id, scope);
                            }
                            if let Some(act) = action {
                                for v in act.correlation.values() {
                                    self.collect_pure_reads(&v.node, step_id, scope);
                                }
                                for v in act.context.values() {
                                    self.collect_pure_reads(&v.node, step_id, scope);
                                }
                            }
                        }
                    }
                }
            }
            Expr::EmbedWorkflow(e) => {
                for val in e.input.values() {
                    self.collect_pure_reads(&val.node, step_id, scope);
                }
                if let Some(t) = &e.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
            }
            Expr::Split(s) => {
                self.collect_pure_reads(&s.collection.node, step_id, scope);
                if let Some(t) = &s.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                let mut body_scope = scope.clone();
                if s.item_var.node != "_" {
                    body_scope.insert(
                        s.item_var.node.clone(),
                        Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                    );
                    self.record_write(step_id, &s.item_var.node);
                }
                if let Some(idx) = &s.index_var
                    && idx.node != "_"
                {
                    body_scope.insert(
                        idx.node.clone(),
                        Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                    );
                    self.record_write(step_id, &idx.node);
                }
                let mut loop_state = state_writers.clone();
                self.seed_loop_state_writers(&s.body.node, &mut loop_state);
                self.walk_expr(
                    &s.body.node,
                    &mut body_scope,
                    &mut loop_state,
                    Some(step_id),
                );
                merge_state_writers(state_writers, &[loop_state], false);
            }
            Expr::Loop(l) => {
                if let Some(t) = &l.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                let mut loop_scope = scope.clone();
                for b in &l.bindings {
                    self.collect_pure_reads(&b.value.node, step_id, &loop_scope);
                    for name in b.pattern.bound_names() {
                        if name != "_" {
                            loop_scope.insert(
                                name.to_string(),
                                Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                            );
                            self.record_write(step_id, name);
                        }
                    }
                }
                let mut loop_state = state_writers.clone();
                self.seed_loop_state_writers(&l.body.node, &mut loop_state);
                self.walk_expr(
                    &l.body.node,
                    &mut loop_scope,
                    &mut loop_state,
                    Some(step_id),
                );
                merge_state_writers(state_writers, &[loop_state], false);
            }
            Expr::Delay(d) => {
                self.collect_pure_reads(&d.duration_ms.node, step_id, scope);
            }
            Expr::Journal(j) => {
                if let Some(b) = &j.bound {
                    self.collect_pure_reads(&b.node, step_id, scope);
                }
            }
            Expr::WaitForSignal(w) => {
                if let Some(t) = &w.timeout_ms {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                if let Some(t) = &w.on_timeout {
                    self.collect_pure_reads(&t.node, step_id, scope);
                }
                if let Some(act) = &w.action {
                    for v in act.correlation.values() {
                        self.collect_pure_reads(&v.node, step_id, scope);
                    }
                    for v in act.context.values() {
                        self.collect_pure_reads(&v.node, step_id, scope);
                    }
                }
                if let Some(ow) = &w.on_wait {
                    let mut ow_scope = scope.clone();
                    if ow.signal_var.node != "_" {
                        ow_scope.insert(
                            ow.signal_var.node.clone(),
                            Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                        );
                        self.record_write(step_id, &ow.signal_var.node);
                    }
                    let mut ow_state = state_writers.clone();
                    self.walk_expr(&ow.body.node, &mut ow_scope, &mut ow_state, Some(step_id));
                    merge_state_writers(state_writers, &[ow_state], false);
                }
            }
            Expr::WaitForInstances(w) => {
                self.collect_pure_reads(&w.instance_ids.node, step_id, scope);
                if let Some(d) = &w.deadline_ms {
                    self.collect_pure_reads(&d.node, step_id, scope);
                }
            }
            Expr::SetState(s) => {
                for val in s.values.values() {
                    self.collect_pure_reads(&val.node, step_id, scope);
                }
                for key in s.values.keys() {
                    self.record_write(step_id, key);
                    state_writers.insert(key.clone(), vec![step_id.to_string()]);
                }
            }
            Expr::GetState(_) => {
                for (key, writers) in state_writers.iter() {
                    for w_id in writers {
                        self.record_read(
                            step_id,
                            DataFlowRead {
                                binding: key.clone(),
                                path: Vec::new(),
                                producer_node_id: w_id.clone(),
                                kind: DataFlowKind::State,
                            },
                        );
                    }
                }
            }
            Expr::Log(l) => {
                self.collect_pure_reads(&l.message.node, step_id, scope);
                for val in l.context.values() {
                    self.collect_pure_reads(&val.node, step_id, scope);
                }
            }
            Expr::Error(e) => {
                self.collect_pure_reads(&e.message.node, step_id, scope);
                for val in e.context.values() {
                    self.collect_pure_reads(&val.node, step_id, scope);
                }
            }
            _ => {}
        }
    }

    fn seed_loop_state_writers(
        &self,
        expr: &Expr,
        state_writers: &mut BTreeMap<String, Vec<String>>,
    ) {
        match expr {
            Expr::SetState(s) => {
                if let Some(set_id) = self.ids.expr_node_ids.get(&(expr as *const Expr)) {
                    for key in s.values.keys() {
                        let entry = state_writers.entry(key.clone()).or_default();
                        if !entry.contains(set_id) {
                            entry.push(set_id.clone());
                        }
                    }
                }
            }
            Expr::Let { bindings, body } => {
                for b in bindings {
                    self.seed_loop_state_writers(&b.value.node, state_writers);
                }
                self.seed_loop_state_writers(&body.node, state_writers);
            }
            Expr::Do(xs) | Expr::Recur(xs) => {
                for x in xs {
                    self.seed_loop_state_writers(&x.node, state_writers);
                }
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.seed_loop_state_writers(&then_branch.node, state_writers);
                if let Some(el) = else_branch {
                    self.seed_loop_state_writers(&el.node, state_writers);
                }
            }
            Expr::Case {
                arms, else_branch, ..
            } => {
                for (_, a) in arms {
                    self.seed_loop_state_writers(&a.node, state_writers);
                }
                if let Some(el) = else_branch {
                    self.seed_loop_state_writers(&el.node, state_writers);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (_, a) in arms {
                    self.seed_loop_state_writers(&a.node, state_writers);
                }
                if let Some(el) = else_branch {
                    self.seed_loop_state_writers(&el.node, state_writers);
                }
            }
            Expr::Parallel { branches } => {
                for br in branches {
                    self.seed_loop_state_writers(&br.value.node, state_writers);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                self.seed_loop_state_writers(&body.node, state_writers);
                for (_, h) in catch_arms {
                    self.seed_loop_state_writers(&h.node, state_writers);
                }
                if let Some(el) = else_branch {
                    self.seed_loop_state_writers(&el.node, state_writers);
                }
            }
            Expr::Split(s) => {
                self.seed_loop_state_writers(&s.body.node, state_writers);
            }
            Expr::Loop(l) => {
                self.seed_loop_state_writers(&l.body.node, state_writers);
            }
            Expr::WaitForSignal(w) => {
                if let Some(ow) = &w.on_wait {
                    self.seed_loop_state_writers(&ow.body.node, state_writers);
                }
            }
            _ => {}
        }
    }

    fn collect_pure_reads(
        &mut self,
        expr: &Expr,
        consumer_node_id: &str,
        scope: &HashMap<String, Producer>,
    ) {
        if let Some((path_expr, default_exprs)) = extract_static_path_chain(expr) {
            if let Some(Producer::Node {
                node_id,
                kind,
                parallel_branches,
            }) = scope.get(&path_expr.root)
            {
                let resolved_id = path_expr
                    .segments
                    .first()
                    .and_then(|seg| parallel_branches.get(seg))
                    .unwrap_or(node_id);
                self.record_read(
                    consumer_node_id,
                    DataFlowRead {
                        binding: path_expr.root,
                        path: path_expr.segments,
                        producer_node_id: resolved_id.clone(),
                        kind: *kind,
                    },
                );
            }
            for def in default_exprs {
                self.collect_pure_reads(def, consumer_node_id, scope);
            }
            return;
        }

        match expr {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_) => {}
            Expr::Path(p) => {
                if let Some(Producer::Node {
                    node_id,
                    kind,
                    parallel_branches,
                }) = scope.get(&p.root)
                {
                    let resolved_id = p
                        .segments
                        .first()
                        .and_then(|seg| parallel_branches.get(seg))
                        .unwrap_or(node_id);
                    self.record_read(
                        consumer_node_id,
                        DataFlowRead {
                            binding: p.root.clone(),
                            path: p.segments.clone(),
                            producer_node_id: resolved_id.clone(),
                            kind: *kind,
                        },
                    );
                }
            }
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
                for item in items {
                    self.collect_pure_reads(&item.node, consumer_node_id, scope);
                }
            }
            Expr::Map(entries) => {
                for (_, val) in entries {
                    self.collect_pure_reads(&val.node, consumer_node_id, scope);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.collect_pure_reads(&target.node, consumer_node_id, scope);
                if let Some(def) = default {
                    self.collect_pure_reads(&def.node, consumer_node_id, scope);
                }
            }
            Expr::PureCall { args, .. } => {
                for a in args {
                    self.collect_pure_reads(&a.node, consumer_node_id, scope);
                }
            }
            Expr::HelperCall {
                name,
                args,
                inlined,
            } => {
                self.record_helper_call(consumer_node_id, name);
                let mut nested = Vec::new();
                collect_helper_calls_in_expr(&inlined.node, true, &mut nested);
                for h_name in nested {
                    self.record_helper_call(consumer_node_id, &h_name);
                }
                for a in args {
                    self.collect_pure_reads(&a.node, consumer_node_id, scope);
                }
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } => {
                if let Some(i) = init {
                    self.collect_pure_reads(&i.node, consumer_node_id, scope);
                }
                self.collect_pure_reads(&collection.node, consumer_node_id, scope);
                let mut inner = scope.clone();
                for p in params.iter().filter(|p| p.node != "_") {
                    inner.insert(p.node.clone(), Producer::LambdaLocal);
                }
                self.collect_pure_reads(&body.node, consumer_node_id, &inner);
            }
            Expr::Let { bindings, body } => {
                let mut inner = scope.clone();
                for b in bindings {
                    self.collect_pure_reads(&b.value.node, consumer_node_id, &inner);
                    for def in b.pattern.default_exprs() {
                        self.collect_pure_reads(&def.node, consumer_node_id, &inner);
                    }
                    for n in b.pattern.bound_names() {
                        inner.insert(n.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&body.node, consumer_node_id, &inner);
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.collect_pure_reads(&cond.node, consumer_node_id, scope);
                self.collect_pure_reads(&then_branch.node, consumer_node_id, scope);
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, consumer_node_id, scope);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.collect_pure_reads(&scrutinee.node, consumer_node_id, scope);
                for (_, arm) in arms {
                    self.collect_pure_reads(&arm.node, consumer_node_id, scope);
                }
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, consumer_node_id, scope);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (c, arm) in arms {
                    self.collect_pure_reads(&c.node, consumer_node_id, scope);
                    self.collect_pure_reads(&arm.node, consumer_node_id, scope);
                }
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, consumer_node_id, scope);
                }
            }
            _ => {}
        }
    }
}

fn merge_state_writers(
    base: &mut BTreeMap<String, Vec<String>>,
    branches: &[BTreeMap<String, Vec<String>>],
    all_paths_covered: bool,
) {
    if branches.is_empty() {
        return;
    }
    let mut all_keys: BTreeSet<String> = base.keys().cloned().collect();
    for br in branches {
        all_keys.extend(br.keys().cloned());
    }
    let mut merged: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for k in all_keys {
        let mut writers: Vec<String> = Vec::new();
        let overwritten_everywhere = all_paths_covered
            && branches
                .iter()
                .all(|br| br.get(&k) != base.get(&k) && br.contains_key(&k));
        if !overwritten_everywhere && let Some(base_w) = base.get(&k) {
            for w in base_w {
                if !writers.contains(w) {
                    writers.push(w.clone());
                }
            }
        }
        for br in branches {
            if let Some(br_w) = br.get(&k) {
                for w in br_w {
                    if !writers.contains(w) {
                        writers.push(w.clone());
                    }
                }
            }
        }
        if !writers.is_empty() {
            merged.insert(k, writers);
        }
    }
    *base = merged;
}

/// Unwrap nested static map lookups (`(:k target)`, `(get target :k)`, `(get-in target [:a :b])`,
/// and `PathExpr` segments) rooted at a `PathExpr`, returning the flattened path plus any default
/// expressions that must also be scanned for reads.
fn extract_static_path_chain<'a>(expr: &'a Expr) -> Option<(PathExpr, Vec<&'a Expr>)> {
    let mut rev_segments: Vec<String> = Vec::new();
    let mut defaults: Vec<&'a Expr> = Vec::new();
    let mut cur = expr;
    loop {
        match cur {
            Expr::Path(p) => {
                let mut segments = p.segments.clone();
                for s in rev_segments.into_iter().rev() {
                    segments.push(s);
                }
                return Some((
                    PathExpr {
                        root: p.root.clone(),
                        segments,
                    },
                    defaults,
                ));
            }
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                rev_segments.push(key.clone());
                if let Some(def) = default {
                    defaults.push(&def.node);
                }
                cur = &target.node;
            }
            // `@x` reads future `x`'s branch: the path through it is the branch's.
            Expr::PureCall {
                op: PureOp::Deref,
                args,
            } if args.len() == 1 => {
                cur = &args[0].node;
            }
            Expr::PureCall {
                op: PureOp::Get,
                args,
            } if args.len() == 2 || args.len() == 3 => {
                let seg = match &args[1].node {
                    Expr::Keyword(k) | Expr::Str(k) => k.clone(),
                    _ => return None,
                };
                rev_segments.push(seg);
                if let Some(def) = args.get(2) {
                    defaults.push(&def.node);
                }
                cur = &args[0].node;
            }
            Expr::PureCall {
                op: PureOp::GetIn,
                args,
            } if args.len() == 2 || args.len() == 3 => {
                let Expr::Vector(keys) = &args[1].node else {
                    return None;
                };
                let mut segs = Vec::with_capacity(keys.len());
                for k in keys {
                    match &k.node {
                        Expr::Keyword(s) | Expr::Str(s) => segs.push(s.clone()),
                        _ => return None,
                    }
                }
                for s in segs.into_iter().rev() {
                    rev_segments.push(s);
                }
                if let Some(def) = args.get(2) {
                    defaults.push(&def.node);
                }
                cur = &args[0].node;
            }
            _ => return None,
        }
    }
}

/// Collect `(defn- ...)` helper names called inside a pure expression.
/// When `include_inlined` is true, also recurses into `HelperCall.inlined` expansions
/// to surface transitive helper dependencies.
pub(crate) fn collect_helper_calls_in_expr(
    expr: &Expr,
    include_inlined: bool,
    out: &mut Vec<String>,
) {
    match expr {
        Expr::HelperCall {
            name,
            args,
            inlined,
        } => {
            if !out.iter().any(|h| h == name) {
                out.push(name.clone());
            }
            for a in args {
                collect_helper_calls_in_expr(&a.node, include_inlined, out);
            }
            if include_inlined {
                collect_helper_calls_in_expr(&inlined.node, include_inlined, out);
            }
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
            for item in items {
                collect_helper_calls_in_expr(&item.node, include_inlined, out);
            }
        }
        Expr::Map(entries) => {
            for (_, val) in entries {
                collect_helper_calls_in_expr(&val.node, include_inlined, out);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            collect_helper_calls_in_expr(&target.node, include_inlined, out);
            if let Some(def) = default {
                collect_helper_calls_in_expr(&def.node, include_inlined, out);
            }
        }
        Expr::PureCall { args, .. } => {
            for a in args {
                collect_helper_calls_in_expr(&a.node, include_inlined, out);
            }
        }
        Expr::Coll {
            init,
            collection,
            body,
            ..
        } => {
            if let Some(i) = init {
                collect_helper_calls_in_expr(&i.node, include_inlined, out);
            }
            collect_helper_calls_in_expr(&collection.node, include_inlined, out);
            collect_helper_calls_in_expr(&body.node, include_inlined, out);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_helper_calls_in_expr(&b.value.node, include_inlined, out);
                for def in b.pattern.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, include_inlined, out);
                }
            }
            collect_helper_calls_in_expr(&body.node, include_inlined, out);
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_helper_calls_in_expr(&cond.node, include_inlined, out);
            collect_helper_calls_in_expr(&then_branch.node, include_inlined, out);
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, include_inlined, out);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            collect_helper_calls_in_expr(&scrutinee.node, include_inlined, out);
            for (_, arm) in arms {
                collect_helper_calls_in_expr(&arm.node, include_inlined, out);
            }
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, include_inlined, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, arm) in arms {
                collect_helper_calls_in_expr(&c.node, include_inlined, out);
                collect_helper_calls_in_expr(&arm.node, include_inlined, out);
            }
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, include_inlined, out);
            }
        }
        _ => {}
    }
}
