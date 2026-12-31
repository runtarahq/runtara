// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static lexical-scope data-flow analyzer for Runtara Lisp.
//!
//! Computes producer→consumer dependencies (`DataFlowRead`, `DataFlowEdge`) aligned
//! 1:1 with `FlowNode.id`s emitted by the canvas, including:
//! - `(defn run [data ctx])` destructuring -> `"start"` (`WorkflowInput`)
//! - `(let [...])` sequential lexical binding, destructuring, and shadowing
//! - future attribution: `@name` reads the branch of its futures group
//! - Container scope variables (`split` item/index, `loop` bindings, `try` err)
//! - `(defn- ...)` helper call attribution (`calls_helpers`) and argument read tracking
//! - Transitive bridging (`"x → y"`) when pure `Binding` chips are collapsed
//! - State a run keeps across its steps, where the embedder has one: a read of it
//!   depends on each write that may come before ([`StateEffects`])

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use runtara_lisp::ast::*;
use runtara_lisp::node_ids::{NodeIdMap, unnamed_step_id};
use runtara_lisp::span::Spanned;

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
    /// Container-scoped variable (`split` item/index, `loop` bindings, `try` error, a function's parameters).
    ScopeVar,
    /// A key of the state a run keeps across its steps, from a step that writes it to one
    /// that reads the state ([`StateEffects`]).
    State,
}

/// What an effect call does to the state a run keeps across its steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateAccess {
    /// The call writes these keys of the state.
    Writes(Vec<String>),
    /// The call reads the state, all of it.
    Reads,
}

/// The effects of an embedder that keep state across a run's steps. The language has no such
/// state: an embedder with one says which of its effects write it and which read it, and the
/// analysis draws a [`DataFlowKind::State`] read from every write that may come before a read.
pub trait StateEffects {
    /// What `call` does to the state, if anything.
    fn state_access(&self, call: &EffectCallExpr) -> Option<StateAccess>;
}

/// For each key of the state, the steps whose write of it may be the last one so far.
type StateWriters = BTreeMap<String, Vec<String>>;

/// Every writer of `from` joins `into`'s writers of the same key.
fn join_writers(into: &mut StateWriters, from: &StateWriters) {
    for (key, writers) in from {
        let entry = into.entry(key.clone()).or_default();
        for w in writers {
            if !entry.contains(w) {
                entry.push(w.clone());
            }
        }
    }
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
    /// Per-slot pure return reads keyed by `container_node_id -> slot -> reads`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slot_reads_by_node: BTreeMap<String, BTreeMap<String, Vec<DataFlowRead>>>,
    pub writes_by_node: BTreeMap<String, Vec<String>>,
    pub calls_helpers_by_node: BTreeMap<String, Vec<String>>,
    pub edges: Vec<DataFlowEdge>,
    pub pure_binding_nodes: BTreeSet<String>,
}

/// Analyze lexical-scope, container-scope, parallel-branch, and helper data-flow in `wf`.
pub fn analyze_dataflow(wf: &LispWorkflow) -> DataFlowAnalysis {
    let ids = NodeIdMap::build(wf);
    analyze_dataflow_with_ids(wf, &ids)
}

pub fn analyze_dataflow_with_ids(wf: &LispWorkflow, ids: &NodeIdMap) -> DataFlowAnalysis {
    analyze(wf, ids, None)
}

/// [`analyze_dataflow_with_ids`], with the state `state` says the embedder's effects keep:
/// a read of it depends on each write of it that may come before.
pub fn analyze_dataflow_with_state(
    wf: &LispWorkflow,
    ids: &NodeIdMap,
    state: &dyn StateEffects,
) -> DataFlowAnalysis {
    analyze(wf, ids, Some(state))
}

fn analyze(
    wf: &LispWorkflow,
    ids: &NodeIdMap,
    state: Option<&dyn StateEffects>,
) -> DataFlowAnalysis {
    let mut analyzer = Analyzer {
        ids,
        reads_by_node: BTreeMap::new(),
        slot_reads_by_node: BTreeMap::new(),
        writes_by_node: BTreeMap::new(),
        calls_helpers_by_node: BTreeMap::new(),
        pure_binding_nodes: ids.pure_binding_ids.clone(),
        helpers: &wf.helpers,
        state,
        state_writers: StateWriters::new(),
    };

    let mut scope: HashMap<String, Producer> = HashMap::new();
    let mut start_writes = Vec::new();
    let mut ctx_writes = Vec::new();

    if let Some(ctx_param) = &wf.run_params.ctx {
        match ctx_param {
            CtxParam::Ident(name) => {
                if name != "_" {
                    scope.insert(
                        name.clone(),
                        Producer::node("start", DataFlowKind::WorkflowInput),
                    );
                    ctx_writes.push(name.clone());
                }
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    scope.insert(
                        k.clone(),
                        Producer::node("start", DataFlowKind::WorkflowInput),
                    );
                    ctx_writes.push(k.clone());
                }
            }
        }
    }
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
        DataParam::Destructured {
            keys,
            defaults,
            as_name,
        } => {
            for def in defaults.values() {
                analyzer.collect_pure_reads(&def.node, ReadTarget::Node("start"), &scope);
            }
            if let Some(a) = as_name {
                scope.insert(
                    a.clone(),
                    Producer::node("start", DataFlowKind::WorkflowInput),
                );
                start_writes.push(a.clone());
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
    start_writes.extend(ctx_writes);
    if !start_writes.is_empty() {
        analyzer
            .writes_by_node
            .insert("start".to_string(), start_writes);
    }

    analyzer.walk_expr(&wf.body, &mut scope, Some(ReadTarget::Node("finish")));

    let edges = build_direct_edges(&analyzer.reads_by_node);
    DataFlowAnalysis {
        reads_by_node: analyzer.reads_by_node,
        slot_reads_by_node: analyzer.slot_reads_by_node,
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
    type ResolvedRoot = (String, String, DataFlowKind, Vec<String>);
    // Map: hidden_node_id -> Vec<(root_visible_node_id, chain_string, root_kind, path_prefix)>
    let mut resolved: HashMap<String, Vec<ResolvedRoot>> = HashMap::new();
    let max_iters = hidden.len().saturating_add(1);
    for _ in 0..max_iters {
        let mut changed = false;
        for h_id in hidden {
            let mut next_entries: Vec<ResolvedRoot> = Vec::new();
            if let Some(reads) = analysis.reads_by_node.get(h_id) {
                for r in reads {
                    if !hidden.contains(&r.producer_node_id) {
                        let entry = (
                            r.producer_node_id.clone(),
                            r.binding.clone(),
                            r.kind,
                            r.path.clone(),
                        );
                        if !next_entries.contains(&entry) {
                            next_entries.push(entry);
                        }
                    } else if let Some(up) = resolved.get(&r.producer_node_id) {
                        for (root_id, chain, kind, prefix) in up {
                            let bridged = format!("{chain} → {}", r.binding);
                            let mut combined_path = prefix.clone();
                            combined_path.extend_from_slice(&r.path);
                            let entry = (root_id.clone(), bridged, *kind, combined_path);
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
                for (root_id, chain, root_kind, prefix) in roots {
                    if root_id == to_node_id {
                        continue;
                    }
                    let bridged_binding = format!("{chain} → {}", r.binding);
                    let mut combined_path = prefix.clone();
                    combined_path.extend_from_slice(&r.path);
                    push_aggregated_edge(
                        &mut aggregated,
                        &mut index_map,
                        root_id.clone(),
                        to_node_id.clone(),
                        bridged_binding,
                        *root_kind,
                        true,
                        &combined_path,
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
        extra_producers: Vec<String>,
        kind: DataFlowKind,
        parallel_branches: BTreeMap<String, String>,
    },
    LambdaLocal,
}

impl Producer {
    fn node(node_id: impl Into<String>, kind: DataFlowKind) -> Self {
        Self::Node {
            node_id: node_id.into(),
            extra_producers: Vec::new(),
            kind,
            parallel_branches: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ExprOutcome {
    terminal_node_id: Option<String>,
    all_producers: Vec<String>,
    parallel_branches: BTreeMap<String, String>,
}

impl ExprOutcome {
    fn single(node_id: String) -> Self {
        Self {
            all_producers: vec![node_id.clone()],
            terminal_node_id: Some(node_id),
            parallel_branches: BTreeMap::new(),
        }
    }

    fn record_child(&mut self, child: ExprOutcome) {
        for p in child.all_producers {
            if !self.all_producers.contains(&p) {
                self.all_producers.push(p);
            }
        }
        if let Some(id) = child.terminal_node_id {
            if !self.all_producers.contains(&id) {
                self.all_producers.push(id.clone());
            }
            self.terminal_node_id = Some(id);
            self.parallel_branches = child.parallel_branches;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ReadTarget<'a> {
    Node(&'a str),
    Slot { container: &'a str, slot: &'a str },
}

impl<'a> ReadTarget<'a> {
    fn node_id(self) -> &'a str {
        match self {
            Self::Node(id) | Self::Slot { container: id, .. } => id,
        }
    }
}

struct Analyzer<'a> {
    ids: &'a NodeIdMap,
    reads_by_node: BTreeMap<String, Vec<DataFlowRead>>,
    slot_reads_by_node: BTreeMap<String, BTreeMap<String, Vec<DataFlowRead>>>,
    writes_by_node: BTreeMap<String, Vec<String>>,
    calls_helpers_by_node: BTreeMap<String, Vec<String>>,
    pure_binding_nodes: BTreeSet<String>,
    helpers: &'a [LispHelper],
    state: Option<&'a dyn StateEffects>,
    /// The state's writers where the walk is: a branch starts from its entry's, and the
    /// writers after a choice are those of every way through it.
    state_writers: StateWriters,
}

impl<'a> Analyzer<'a> {
    fn is_expanded(&self, expr: &Expr) -> bool {
        if self.ids.options().expand_pure_control_flow {
            expr.has_expandable_control_flow_with(self.helpers)
        } else {
            expr.has_flow_nodes()
        }
    }
    /// What `call` (the step `step_id`) reads of the state, and then writes.
    fn apply_state_access(&mut self, call: &EffectCallExpr, step_id: &str) {
        let Some(access) = self.state.and_then(|s| s.state_access(call)) else {
            return;
        };
        match access {
            StateAccess::Reads => {
                let writers = self.state_writers.clone();
                for (key, ws) in writers {
                    for w in ws {
                        self.record_read(
                            step_id,
                            DataFlowRead {
                                binding: key.clone(),
                                path: Vec::new(),
                                producer_node_id: w,
                                kind: DataFlowKind::State,
                            },
                        );
                    }
                }
            }
            StateAccess::Writes(keys) => {
                for key in keys {
                    self.record_write(step_id, &key);
                    self.state_writers.insert(key, vec![step_id.to_string()]);
                }
            }
        }
    }

    /// Walk each of `ways`, each in its own copy of `scope` and from the state's writers
    /// here, attributing pure return expressions to `(container_id, slot)`. The writers after
    /// are those of every way, and the entry's too when `may_skip` (no way need be taken).
    fn walk_ways(
        &mut self,
        ways: &[(String, &Spanned<Expr>)],
        scope: &HashMap<String, Producer>,
        container_id: &str,
        may_skip: bool,
    ) {
        let entry = self.state_writers.clone();
        let mut after = if may_skip {
            entry.clone()
        } else {
            StateWriters::new()
        };
        for (slot, way) in ways {
            self.state_writers = entry.clone();
            let mut way_scope = scope.clone();
            self.walk_expr(
                way,
                &mut way_scope,
                Some(ReadTarget::Slot {
                    container: container_id,
                    slot: slot.as_str(),
                }),
            );
            join_writers(&mut after, &self.state_writers);
        }
        self.state_writers = after;
    }

    /// Walk a body that may run any number of times (a loop's, a mapping form's, a function's
    /// given to a call): it sees the writes of its own later runs, and may not run at all.
    fn walk_repeated(&mut self, body: &Spanned<Expr>, walk: impl FnOnce(&mut Self)) {
        let entry = self.state_writers.clone();
        let mut seeded = entry.clone();
        self.state_writes_in(body, &mut seeded);
        self.state_writers = seeded;
        walk(self);
        let mut after = entry;
        join_writers(&mut after, &self.state_writers);
        self.state_writers = after;
    }

    /// Every write of the state in `expr`, by key, as `apply_state_access` records it.
    fn state_writes_in(&self, expr: &Spanned<Expr>, out: &mut StateWriters) {
        if let Expr::Call(call) = &expr.node
            && let Some(StateAccess::Writes(keys)) = self.state.and_then(|s| s.state_access(call))
        {
            let step_id = self
                .ids
                .expr_node_ids
                .get(&expr.id)
                .cloned()
                .unwrap_or_else(|| unnamed_step_id(&expr.node));
            let mut writes = StateWriters::new();
            for key in keys {
                writes.insert(key, vec![step_id.clone()]);
            }
            join_writers(out, &writes);
        }
        for_each_child(expr, &mut |child| self.state_writes_in(child, out));
    }

    fn record_target_read(&mut self, target: ReadTarget<'_>, read: DataFlowRead) {
        match target {
            ReadTarget::Node(node_id) => self.record_read(node_id, read),
            ReadTarget::Slot { container, slot } => {
                let slot_entry = self
                    .slot_reads_by_node
                    .entry(container.to_string())
                    .or_default()
                    .entry(slot.to_string())
                    .or_default();
                if !slot_entry.contains(&read) {
                    slot_entry.push(read.clone());
                }
                if read.producer_node_id != container {
                    self.record_read(container, read);
                }
            }
        }
    }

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
        if name.is_empty() || name == "_" || name.starts_with("__") {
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
        spanned: &Spanned<Expr>,
        scope: &mut HashMap<String, Producer>,
        tail_target: Option<ReadTarget<'_>>,
    ) -> ExprOutcome {
        let expr = &spanned.node;
        match expr {
            Expr::Let { bindings, body } => {
                let mut child_scope = scope.clone();
                let mut last_outcome = ExprOutcome::default();
                for b in bindings {
                    if let Some(node_id) = self.ids.let_binding_ids.get(&b.value.id) {
                        let node_id = node_id.clone();
                        self.collect_pure_reads(
                            &b.value.node,
                            ReadTarget::Node(&node_id),
                            &child_scope,
                        );
                        for def in b.pattern.default_exprs() {
                            self.collect_pure_reads(
                                &def.node,
                                ReadTarget::Node(&node_id),
                                &child_scope,
                            );
                        }
                        for name in b.pattern.bound_names() {
                            self.record_write(&node_id, name);
                            child_scope.insert(
                                name.to_string(),
                                Producer::node(node_id.clone(), DataFlowKind::Binding),
                            );
                        }
                        last_outcome = ExprOutcome::single(node_id);
                    } else {
                        let outcome = self.walk_expr(&b.value, &mut child_scope, None);
                        if let Some(prod_id) = outcome.terminal_node_id.clone() {
                            for def in b.pattern.default_exprs() {
                                self.collect_pure_reads(
                                    &def.node,
                                    ReadTarget::Node(&prod_id),
                                    &child_scope,
                                );
                            }
                            let extras: Vec<String> = outcome
                                .all_producers
                                .iter()
                                .filter(|id| *id != &prod_id)
                                .cloned()
                                .collect();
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
                                            extra_producers: extras.clone(),
                                            kind: DataFlowKind::Binding,
                                            parallel_branches: outcome.parallel_branches.clone(),
                                        },
                                    );
                                }
                            }
                        } else {
                            // Even when an expanded RHS has no terminal node (e.g., `recur`),
                            // shadow outer bindings and scan `:or` defaults if a target exists.
                            if let Some(target) = tail_target.or_else(|| {
                                last_outcome
                                    .terminal_node_id
                                    .as_deref()
                                    .map(ReadTarget::Node)
                            }) {
                                for def in b.pattern.default_exprs() {
                                    self.collect_pure_reads(&def.node, target, &child_scope);
                                }
                            }
                            for name in b.pattern.bound_names() {
                                child_scope.remove(name);
                            }
                        }
                        last_outcome = outcome;
                    }
                }
                let effective_tail = tail_target.or_else(|| {
                    last_outcome
                        .terminal_node_id
                        .as_deref()
                        .map(ReadTarget::Node)
                });
                let body_outcome = self.walk_expr(body, &mut child_scope, effective_tail);
                if body_outcome.terminal_node_id.is_some() {
                    body_outcome
                } else {
                    last_outcome
                }
            }
            // A `recur`'s arguments (a step among them) run before the next iteration.
            Expr::Recur(args) => {
                for a in args {
                    self.walk_expr(a, scope, tail_target);
                }
                ExprOutcome::default()
            }
            Expr::Do(exprs) => {
                let mut last = ExprOutcome::default();
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    let target = if is_last {
                        tail_target
                            .or_else(|| last.terminal_node_id.as_deref().map(ReadTarget::Node))
                    } else {
                        last.terminal_node_id
                            .as_deref()
                            .map(ReadTarget::Node)
                            .or(tail_target)
                    };
                    let out = self.walk_expr(e, scope, target);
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
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "parallel".to_string());
                let mut parallel_branches = BTreeMap::new();
                // Every branch runs, each from the writers before the group.
                let entry = self.state_writers.clone();
                let mut after = StateWriters::new();
                for br in branches {
                    if let Some(t) = &br.timeout_ms {
                        if self.is_expanded(&t.node) {
                            let mut t_scope = scope.clone();
                            self.walk_expr(t, &mut t_scope, Some(ReadTarget::Node(&par_id)));
                        } else {
                            self.collect_pure_reads(&t.node, ReadTarget::Node(&par_id), scope);
                        }
                    }
                    self.state_writers = entry.clone();
                    let mut br_scope = scope.clone();
                    let br_slot = format!("branch:{}", br.name.node);
                    let br_out = self.walk_expr(
                        &br.value,
                        &mut br_scope,
                        Some(ReadTarget::Slot {
                            container: &par_id,
                            slot: &br_slot,
                        }),
                    );
                    join_writers(&mut after, &self.state_writers);
                    let branch_producer = br_out
                        .terminal_node_id
                        .or_else(|| self.ids.branch_node_ids.get(&br.name.id).cloned());
                    if let Some(term_id) = branch_producer {
                        self.record_write(&term_id, &br.name.node);
                        parallel_branches.insert(br.name.node.clone(), term_id);
                    } else {
                        self.record_write(&par_id, &br.name.node);
                    }
                }
                if !branches.is_empty() {
                    self.state_writers = after;
                }
                ExprOutcome {
                    terminal_node_id: Some(par_id.clone()),
                    all_producers: vec![par_id],
                    parallel_branches,
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            }
            | Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                if self.is_expanded(&cond.node) {
                    let mut cond_scope = scope.clone();
                    self.walk_expr(cond, &mut cond_scope, Some(ReadTarget::Node(&if_id)));
                } else {
                    self.collect_pure_reads(&cond.node, ReadTarget::Node(&if_id), scope);
                }
                let mut ways = vec![("then".to_string(), then_branch.as_ref())];
                if let Some(el) = else_branch {
                    ways.push(("else".to_string(), el.as_ref()));
                }
                self.walk_ways(&ways, scope, &if_id, else_branch.is_none());
                ExprOutcome::single(if_id)
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                if self.is_expanded(&cond.node) {
                    let mut cond_scope = scope.clone();
                    self.walk_expr(cond, &mut cond_scope, Some(ReadTarget::Node(&if_id)));
                } else {
                    self.collect_pure_reads(&cond.node, ReadTarget::Node(&if_id), scope);
                }
                let ways = vec![("then".to_string(), body.as_ref())];
                self.walk_ways(&ways, scope, &if_id, true);
                ExprOutcome::single(if_id)
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                let mut then_scope = scope.clone();
                for def in binding.pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, ReadTarget::Node(&if_id), scope);
                }
                if self.is_expanded(&binding.value.node) {
                    let out = self.walk_expr(
                        &binding.value,
                        &mut then_scope,
                        Some(ReadTarget::Node(&if_id)),
                    );
                    if let Some(prod_id) = out.terminal_node_id.clone() {
                        let extras: Vec<String> = out
                            .all_producers
                            .iter()
                            .filter(|id| *id != &prod_id)
                            .cloned()
                            .collect();
                        for name in binding.pattern.bound_names() {
                            self.record_write(&prod_id, name);
                            then_scope.insert(
                                name.to_string(),
                                Producer::Node {
                                    node_id: prod_id.clone(),
                                    extra_producers: extras.clone(),
                                    kind: DataFlowKind::Binding,
                                    parallel_branches: out.parallel_branches.clone(),
                                },
                            );
                        }
                    } else {
                        for name in binding.pattern.bound_names() {
                            then_scope.insert(name.to_string(), Producer::LambdaLocal);
                        }
                    }
                } else {
                    self.collect_pure_reads(&binding.value.node, ReadTarget::Node(&if_id), scope);
                    for name in binding.pattern.bound_names() {
                        self.record_write(&if_id, name);
                        then_scope.insert(
                            name.to_string(),
                            Producer::node(if_id.clone(), DataFlowKind::ScopeVar),
                        );
                    }
                }
                let entry = self.state_writers.clone();
                let mut branch_then = then_scope;
                self.walk_expr(
                    then_branch,
                    &mut branch_then,
                    Some(ReadTarget::Slot {
                        container: &if_id,
                        slot: "then",
                    }),
                );
                let after_then = std::mem::replace(&mut self.state_writers, entry.clone());
                if let Some(el) = else_branch {
                    let mut branch_else = scope.clone();
                    self.walk_expr(
                        el,
                        &mut branch_else,
                        Some(ReadTarget::Slot {
                            container: &if_id,
                            slot: "else",
                        }),
                    );
                    join_writers(&mut self.state_writers, &after_then);
                } else {
                    self.state_writers = entry;
                    join_writers(&mut self.state_writers, &after_then);
                }
                ExprOutcome::single(if_id)
            }
            Expr::WhenLet { binding, body } => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                let mut then_scope = scope.clone();
                for def in binding.pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, ReadTarget::Node(&if_id), scope);
                }
                if self.is_expanded(&binding.value.node) {
                    let out = self.walk_expr(
                        &binding.value,
                        &mut then_scope,
                        Some(ReadTarget::Node(&if_id)),
                    );
                    if let Some(prod_id) = out.terminal_node_id.clone() {
                        let extras: Vec<String> = out
                            .all_producers
                            .iter()
                            .filter(|id| *id != &prod_id)
                            .cloned()
                            .collect();
                        for name in binding.pattern.bound_names() {
                            self.record_write(&prod_id, name);
                            then_scope.insert(
                                name.to_string(),
                                Producer::Node {
                                    node_id: prod_id.clone(),
                                    extra_producers: extras.clone(),
                                    kind: DataFlowKind::Binding,
                                    parallel_branches: out.parallel_branches.clone(),
                                },
                            );
                        }
                    } else {
                        for name in binding.pattern.bound_names() {
                            then_scope.insert(name.to_string(), Producer::LambdaLocal);
                        }
                    }
                } else {
                    self.collect_pure_reads(&binding.value.node, ReadTarget::Node(&if_id), scope);
                    for name in binding.pattern.bound_names() {
                        self.record_write(&if_id, name);
                        then_scope.insert(
                            name.to_string(),
                            Producer::node(if_id.clone(), DataFlowKind::ScopeVar),
                        );
                    }
                }
                let ways = vec![("then".to_string(), body.as_ref())];
                self.walk_ways(&ways, &then_scope, &if_id, true);
                ExprOutcome::single(if_id)
            }
            Expr::And(items) | Expr::Or(items) if self.is_expanded(expr) => {
                let if_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                let entry = self.state_writers.clone();
                for (i, item) in items.iter().enumerate() {
                    if self.is_expanded(&item.node) {
                        let mut item_scope = scope.clone();
                        self.walk_expr(item, &mut item_scope, Some(ReadTarget::Node(&if_id)));
                    } else {
                        self.collect_pure_reads(&item.node, ReadTarget::Node(&if_id), scope);
                    }
                    if i > 0 {
                        // Later operands may short-circuit and be skipped.
                        join_writers(&mut self.state_writers, &entry);
                    }
                }
                ExprOutcome::single(if_id)
            }
            Expr::Cond { arms, else_branch } => {
                let cond_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "cond".to_string());
                for (test_expr, _) in arms {
                    if self.is_expanded(&test_expr.node) {
                        let mut test_scope = scope.clone();
                        self.walk_expr(
                            test_expr,
                            &mut test_scope,
                            Some(ReadTarget::Node(&cond_id)),
                        );
                    } else {
                        self.collect_pure_reads(&test_expr.node, ReadTarget::Node(&cond_id), scope);
                    }
                }
                let mut ways: Vec<(String, &Spanned<Expr>)> = arms
                    .iter()
                    .enumerate()
                    .map(|(idx, (_, arm))| (format!("arm:{idx}"), arm))
                    .collect();
                if let Some(el) = else_branch {
                    ways.push(("else".to_string(), el.as_ref()));
                }
                self.walk_ways(&ways, scope, &cond_id, else_branch.is_none());
                ExprOutcome::single(cond_id)
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                let case_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "case".to_string());
                if self.is_expanded(&scrutinee.node) {
                    let mut scrut_scope = scope.clone();
                    self.walk_expr(
                        scrutinee,
                        &mut scrut_scope,
                        Some(ReadTarget::Node(&case_id)),
                    );
                } else {
                    self.collect_pure_reads(&scrutinee.node, ReadTarget::Node(&case_id), scope);
                }
                let mut ways: Vec<(String, &Spanned<Expr>)> = arms
                    .iter()
                    .enumerate()
                    .map(|(idx, (_, arm))| (format!("arm:{idx}"), arm))
                    .collect();
                if let Some(el) = else_branch {
                    ways.push(("else".to_string(), el.as_ref()));
                }
                self.walk_ways(&ways, scope, &case_id, else_branch.is_none());
                ExprOutcome::single(case_id)
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                let try_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "try".to_string());
                let entry = self.state_writers.clone();
                let mut body_scope = scope.clone();
                self.walk_expr(
                    body,
                    &mut body_scope,
                    Some(ReadTarget::Slot {
                        container: &try_id,
                        slot: "body",
                    }),
                );
                // A handler runs after any part of the body: what the body wrote may have
                // been written, or not.
                let after_body = std::mem::replace(&mut self.state_writers, entry);
                join_writers(&mut self.state_writers, &after_body);

                let mut catch_scope = scope.clone();
                for def in error_pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, ReadTarget::Node(&try_id), &catch_scope);
                }
                for name in error_pattern.bound_names() {
                    catch_scope.insert(
                        name.to_string(),
                        Producer::node(try_id.clone(), DataFlowKind::ScopeVar),
                    );
                    self.record_write(&try_id, name);
                }
                for (cond_expr, _) in catch_arms {
                    if self.is_expanded(&cond_expr.node) {
                        let mut c_scope = catch_scope.clone();
                        self.walk_expr(cond_expr, &mut c_scope, Some(ReadTarget::Node(&try_id)));
                    } else {
                        self.collect_pure_reads(
                            &cond_expr.node,
                            ReadTarget::Node(&try_id),
                            &catch_scope,
                        );
                    }
                }
                let mut handlers: Vec<(String, &Spanned<Expr>)> = catch_arms
                    .iter()
                    .enumerate()
                    .map(|(idx, (_, handler))| (format!("catch:{idx}"), handler))
                    .collect();
                if let Some(el) = else_branch {
                    handlers.push(("catch:else".to_string(), el.as_ref()));
                }
                self.walk_ways(&handlers, &catch_scope, &try_id, else_branch.is_none());
                // After the `try`: the body ran through, or a handler did.
                join_writers(&mut self.state_writers, &after_body);
                ExprOutcome::single(try_id)
            }
            step if step.is_effect_step() => {
                let step_id = self
                    .ids
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| unnamed_step_id(step));
                self.walk_effect_step(step, &step_id, scope);
                if let Some(target) = tail_target {
                    self.record_target_read(
                        target,
                        DataFlowRead {
                            binding: step_id.clone(),
                            path: Vec::new(),
                            producer_node_id: step_id.clone(),
                            kind: DataFlowKind::Binding,
                        },
                    );
                }
                ExprOutcome::single(step_id)
            }
            Expr::PureCall {
                op: PureOp::Fail,
                args,
            } if self.ids.expr_node_ids.contains_key(&spanned.id) => {
                let fail_id = self.ids.expr_node_ids[&spanned.id].clone();
                for a in args {
                    if self.is_expanded(&a.node) {
                        let mut arg_scope = scope.clone();
                        self.walk_expr(a, &mut arg_scope, Some(ReadTarget::Node(&fail_id)));
                    } else {
                        self.collect_pure_reads(&a.node, ReadTarget::Node(&fail_id), scope);
                    }
                }
                ExprOutcome::single(fail_id)
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } if self.ids.expr_node_ids.contains_key(&spanned.id) => {
                let split_id = self.ids.expr_node_ids[&spanned.id].clone();
                if let Some(i) = init {
                    if self.is_expanded(&i.node) {
                        let mut init_scope = scope.clone();
                        self.walk_expr(i, &mut init_scope, Some(ReadTarget::Node(&split_id)));
                    } else {
                        self.collect_pure_reads(&i.node, ReadTarget::Node(&split_id), scope);
                    }
                }
                if self.is_expanded(&collection.node) {
                    let mut coll_scope = scope.clone();
                    self.walk_expr(
                        collection,
                        &mut coll_scope,
                        Some(ReadTarget::Node(&split_id)),
                    );
                } else {
                    self.collect_pure_reads(&collection.node, ReadTarget::Node(&split_id), scope);
                }
                let mut body_scope = scope.clone();
                for p in params {
                    for def in p.default_exprs() {
                        self.collect_pure_reads(
                            &def.node,
                            ReadTarget::Node(&split_id),
                            &body_scope,
                        );
                    }
                    for name in p.bound_names() {
                        body_scope.insert(
                            name.to_string(),
                            Producer::node(split_id.clone(), DataFlowKind::ScopeVar),
                        );
                        self.record_write(&split_id, name);
                    }
                }
                self.walk_repeated(body, |this| {
                    this.walk_expr(
                        body,
                        &mut body_scope,
                        Some(ReadTarget::Slot {
                            container: &split_id,
                            slot: "body",
                        }),
                    );
                });
                ExprOutcome::single(split_id)
            }
            Expr::Vector(items) | Expr::Set(items) if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings = Vec::new();
                for item in items {
                    if self.is_expanded(&item.node) {
                        let out = self.walk_expr(item, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&item.node);
                    }
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                }
                combined
            }
            Expr::Map(entries) if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings = Vec::new();
                for (_, val) in entries {
                    if self.is_expanded(&val.node) {
                        let out = self.walk_expr(val, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&val.node);
                    }
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                }
                combined
            }
            Expr::PureCall { args, .. } if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings = Vec::new();
                for a in args {
                    if self.is_expanded(&a.node) {
                        let out = self.walk_expr(a, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&a.node);
                    }
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                }
                combined
            }
            Expr::HelperCall { name, args } if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings = Vec::new();
                for a in args {
                    if self.is_expanded(&a.node) {
                        let out = self.walk_expr(a, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&a.node);
                    }
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    self.record_helper_call(target.node_id(), name);
                    let mut nested = Vec::new();
                    collect_transitive_helper_calls(name, self.helpers, &mut nested);
                    for h_name in nested {
                        self.record_helper_call(target.node_id(), &h_name);
                    }
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                }
                combined
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings: Vec<&Expr> = Vec::new();
                if let Some(i) = init {
                    if self.is_expanded(&i.node) {
                        let out = self.walk_expr(i, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&i.node);
                    }
                }
                if self.is_expanded(&collection.node) {
                    let out = self.walk_expr(collection, scope, tail_target);
                    combined.record_child(out);
                } else {
                    pure_siblings.push(&collection.node);
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                    let mut inner = scope.clone();
                    for p in params {
                        for def in p.default_exprs() {
                            self.collect_pure_reads(&def.node, target, &inner);
                        }
                        for name in p.bound_names() {
                            inner.insert(name.to_string(), Producer::LambdaLocal);
                        }
                    }
                    self.collect_pure_reads(&body.node, target, &inner);
                }
                combined
            }
            Expr::KeywordLookup {
                target, default, ..
            } if self.is_expanded(expr) => {
                let mut combined = ExprOutcome::default();
                let mut pure_siblings = Vec::new();
                if self.is_expanded(&target.node) {
                    let out = self.walk_expr(target, scope, tail_target);
                    combined.record_child(out);
                } else {
                    pure_siblings.push(&target.node);
                }
                if let Some(def) = default {
                    if self.is_expanded(&def.node) {
                        let out = self.walk_expr(def, scope, tail_target);
                        combined.record_child(out);
                    } else {
                        pure_siblings.push(&def.node);
                    }
                }
                if let Some(target) = tail_target
                    .or_else(|| combined.terminal_node_id.as_deref().map(ReadTarget::Node))
                {
                    for sib in pure_siblings {
                        self.collect_pure_reads(sib, target, scope);
                    }
                }
                combined
            }
            other => {
                if let Some(target) = tail_target {
                    self.collect_pure_reads(other, target, scope);
                }
                ExprOutcome::default()
            }
        }
    }

    fn walk_effect_step(&mut self, step: &Expr, step_id: &str, scope: &HashMap<String, Producer>) {
        match step {
            Expr::Call(call) => {
                let values = call
                    .args
                    .iter()
                    .map(|v| (None, v))
                    .chain(call.options.iter().map(|(k, v)| (Some(k.as_str()), v)));
                for (opt_key, value) in values {
                    match &value.node {
                        // A function given to the call: its parameters are the step's to
                        // bind, and its body is walked like any body.
                        Expr::Fn { params, body } => {
                            let mut body_scope = scope.clone();
                            for param in params {
                                for def in param.default_exprs() {
                                    self.collect_pure_reads(
                                        &def.node,
                                        ReadTarget::Node(step_id),
                                        &body_scope,
                                    );
                                }
                                for name in param.bound_names() {
                                    body_scope.insert(
                                        name.to_string(),
                                        Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                                    );
                                    self.record_write(step_id, name);
                                }
                            }
                            let target = match opt_key {
                                Some(slot) => ReadTarget::Slot {
                                    container: step_id,
                                    slot,
                                },
                                None => ReadTarget::Node(step_id),
                            };
                            self.walk_repeated(body, |this| {
                                this.walk_expr(body, &mut body_scope, Some(target));
                            });
                        }
                        other if self.is_expanded(other) => {
                            let mut arg_scope = scope.clone();
                            self.walk_expr(value, &mut arg_scope, Some(ReadTarget::Node(step_id)));
                        }
                        other => {
                            self.collect_pure_reads(other, ReadTarget::Node(step_id), scope);
                        }
                    }
                }
                self.apply_state_access(call, step_id);
            }
            Expr::Split(s) => {
                if self.is_expanded(&s.collection.node) {
                    let mut coll_scope = scope.clone();
                    self.walk_expr(
                        &s.collection,
                        &mut coll_scope,
                        Some(ReadTarget::Node(step_id)),
                    );
                } else {
                    self.collect_pure_reads(&s.collection.node, ReadTarget::Node(step_id), scope);
                }
                if let Some(t) = &s.timeout_ms {
                    if self.is_expanded(&t.node) {
                        let mut t_scope = scope.clone();
                        self.walk_expr(t, &mut t_scope, Some(ReadTarget::Node(step_id)));
                    } else {
                        self.collect_pure_reads(&t.node, ReadTarget::Node(step_id), scope);
                    }
                }
                let mut body_scope = scope.clone();
                if let Some(idx) = &s.index_pattern {
                    for def in idx.default_exprs() {
                        self.collect_pure_reads(&def.node, ReadTarget::Node(step_id), &body_scope);
                    }
                    for name in idx.bound_names() {
                        body_scope.insert(
                            name.to_string(),
                            Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                        );
                        self.record_write(step_id, name);
                    }
                }
                for def in s.item_pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, ReadTarget::Node(step_id), &body_scope);
                }
                for name in s.item_pattern.bound_names() {
                    body_scope.insert(
                        name.to_string(),
                        Producer::node(step_id.to_string(), DataFlowKind::ScopeVar),
                    );
                    self.record_write(step_id, name);
                }
                self.walk_repeated(&s.body, |this| {
                    this.walk_expr(
                        &s.body,
                        &mut body_scope,
                        Some(ReadTarget::Slot {
                            container: step_id,
                            slot: "body",
                        }),
                    );
                });
            }
            Expr::Loop(l) => {
                if let Some(t) = &l.timeout_ms {
                    if self.is_expanded(&t.node) {
                        let mut t_scope = scope.clone();
                        self.walk_expr(t, &mut t_scope, Some(ReadTarget::Node(step_id)));
                    } else {
                        self.collect_pure_reads(&t.node, ReadTarget::Node(step_id), scope);
                    }
                }
                let mut loop_scope = scope.clone();
                for b in &l.bindings {
                    if self.is_expanded(&b.value.node) {
                        self.walk_expr(&b.value, &mut loop_scope, Some(ReadTarget::Node(step_id)));
                    } else {
                        self.collect_pure_reads(
                            &b.value.node,
                            ReadTarget::Node(step_id),
                            &loop_scope,
                        );
                    }
                    for def in b.pattern.default_exprs() {
                        self.collect_pure_reads(&def.node, ReadTarget::Node(step_id), &loop_scope);
                    }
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
                self.walk_repeated(&l.body, |this| {
                    this.walk_expr(
                        &l.body,
                        &mut loop_scope,
                        Some(ReadTarget::Slot {
                            container: step_id,
                            slot: "body",
                        }),
                    );
                });
            }
            _ => {}
        }
    }

    fn record_producer_reads(
        &mut self,
        target: ReadTarget<'_>,
        root: &str,
        segments: &[String],
        producer: &Producer,
    ) {
        let Producer::Node {
            node_id,
            extra_producers,
            kind,
            parallel_branches,
        } = producer
        else {
            return;
        };
        if root.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
            && let Some((branch, rest)) = segments.split_first()
        {
            let resolved_id = parallel_branches.get(branch).unwrap_or(node_id);
            self.record_target_read(
                target,
                DataFlowRead {
                    binding: branch.clone(),
                    path: rest.to_vec(),
                    producer_node_id: resolved_id.clone(),
                    kind: *kind,
                },
            );
            return;
        }
        let resolved_id = segments
            .first()
            .and_then(|seg| parallel_branches.get(seg))
            .unwrap_or(node_id);
        self.record_target_read(
            target,
            DataFlowRead {
                binding: root.to_string(),
                path: segments.to_vec(),
                producer_node_id: resolved_id.clone(),
                kind: *kind,
            },
        );
        for extra in extra_producers {
            self.record_target_read(
                target,
                DataFlowRead {
                    binding: root.to_string(),
                    path: segments.to_vec(),
                    producer_node_id: extra.clone(),
                    kind: *kind,
                },
            );
        }
    }

    fn collect_pure_reads(
        &mut self,
        expr: &Expr,
        target: ReadTarget<'_>,
        scope: &HashMap<String, Producer>,
    ) {
        if let Some((root, segments, default_exprs)) = extract_static_path_chain(expr) {
            if let Some(producer) = scope.get(&root) {
                self.record_producer_reads(target, &root, &segments, producer);
            }
            for def in default_exprs {
                self.collect_pure_reads(def, target, scope);
            }
            return;
        }

        match expr {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_) => {}
            Expr::Var(name) => {
                if let Some(producer) = scope.get(name) {
                    self.record_producer_reads(target, name, &[], producer);
                }
            }
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
                for item in items {
                    self.collect_pure_reads(&item.node, target, scope);
                }
            }
            Expr::Map(entries) => {
                for (_, val) in entries {
                    self.collect_pure_reads(&val.node, target, scope);
                }
            }
            Expr::KeywordLookup {
                target: lookup_target,
                default,
                ..
            } => {
                self.collect_pure_reads(&lookup_target.node, target, scope);
                if let Some(def) = default {
                    self.collect_pure_reads(&def.node, target, scope);
                }
            }
            Expr::PureCall { args, .. } => {
                for a in args {
                    self.collect_pure_reads(&a.node, target, scope);
                }
            }
            Expr::HelperCall { name, args } => {
                self.record_helper_call(target.node_id(), name);
                let mut nested = Vec::new();
                collect_transitive_helper_calls(name, self.helpers, &mut nested);
                for h_name in nested {
                    self.record_helper_call(target.node_id(), &h_name);
                }
                for a in args {
                    self.collect_pure_reads(&a.node, target, scope);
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
                    self.collect_pure_reads(&i.node, target, scope);
                }
                self.collect_pure_reads(&collection.node, target, scope);
                let mut inner = scope.clone();
                for p in params {
                    for def in p.default_exprs() {
                        self.collect_pure_reads(&def.node, target, &inner);
                    }
                    for name in p.bound_names() {
                        inner.insert(name.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&body.node, target, &inner);
            }
            Expr::Let { bindings, body } => {
                let mut inner = scope.clone();
                for b in bindings {
                    self.collect_pure_reads(&b.value.node, target, &inner);
                    for def in b.pattern.default_exprs() {
                        self.collect_pure_reads(&def.node, target, &inner);
                    }
                    for n in b.pattern.bound_names() {
                        inner.insert(n.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&body.node, target, &inner);
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            }
            | Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                self.collect_pure_reads(&cond.node, target, scope);
                self.collect_pure_reads(&then_branch.node, target, scope);
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, target, scope);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.collect_pure_reads(&cond.node, target, scope);
                self.collect_pure_reads(&body.node, target, scope);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.collect_pure_reads(&binding.value.node, target, scope);
                for def in binding.pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, target, scope);
                }
                let mut inner = scope.clone();
                for n in binding.pattern.bound_names() {
                    inner.insert(n.to_string(), Producer::LambdaLocal);
                }
                self.collect_pure_reads(&then_branch.node, target, &inner);
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, target, scope);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.collect_pure_reads(&binding.value.node, target, scope);
                for def in binding.pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, target, scope);
                }
                let mut inner = scope.clone();
                for n in binding.pattern.bound_names() {
                    inner.insert(n.to_string(), Producer::LambdaLocal);
                }
                self.collect_pure_reads(&body.node, target, &inner);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.collect_pure_reads(&item.node, target, scope);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.collect_pure_reads(&scrutinee.node, target, scope);
                for (_, arm) in arms {
                    self.collect_pure_reads(&arm.node, target, scope);
                }
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, target, scope);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (c, arm) in arms {
                    self.collect_pure_reads(&c.node, target, scope);
                    self.collect_pure_reads(&arm.node, target, scope);
                }
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, target, scope);
                }
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                self.collect_pure_reads(&body.node, target, scope);
                let mut catch_scope = scope.clone();
                for def in error_pattern.default_exprs() {
                    self.collect_pure_reads(&def.node, target, &catch_scope);
                }
                for name in error_pattern.bound_names() {
                    catch_scope.insert(name.to_string(), Producer::LambdaLocal);
                }
                for (c, arm) in catch_arms {
                    self.collect_pure_reads(&c.node, target, &catch_scope);
                    self.collect_pure_reads(&arm.node, target, &catch_scope);
                }
                if let Some(el) = else_branch {
                    self.collect_pure_reads(&el.node, target, &catch_scope);
                }
            }
            Expr::Loop(l) => {
                // The deadline is read before the loop binds anything.
                if let Some(t) = &l.timeout_ms {
                    self.collect_pure_reads(&t.node, target, scope);
                }
                let mut inner = scope.clone();
                for b in &l.bindings {
                    self.collect_pure_reads(&b.value.node, target, &inner);
                    for def in b.pattern.default_exprs() {
                        self.collect_pure_reads(&def.node, target, &inner);
                    }
                    for n in b.pattern.bound_names() {
                        inner.insert(n.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&l.body.node, target, &inner);
            }
            // An expression that holds a step is walked as flow (`walk_expr`), not read here; the
            // forms below are read as well, so that what they read is never dropped.
            Expr::Fn { params, body } => {
                let mut inner = scope.clone();
                for p in params {
                    for def in p.default_exprs() {
                        self.collect_pure_reads(&def.node, target, &inner);
                    }
                    for name in p.bound_names() {
                        inner.insert(name.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&body.node, target, &inner);
            }
            Expr::Call(call) => {
                for a in &call.args {
                    self.collect_pure_reads(&a.node, target, scope);
                }
                for (_, v) in &call.options {
                    self.collect_pure_reads(&v.node, target, scope);
                }
            }
            Expr::Split(s) => {
                self.collect_pure_reads(&s.collection.node, target, scope);
                if let Some(t) = &s.timeout_ms {
                    self.collect_pure_reads(&t.node, target, scope);
                }
                let mut inner = scope.clone();
                for p in std::iter::once(&s.item_pattern).chain(&s.index_pattern) {
                    for def in p.default_exprs() {
                        self.collect_pure_reads(&def.node, target, &inner);
                    }
                    for name in p.bound_names() {
                        inner.insert(name.to_string(), Producer::LambdaLocal);
                    }
                }
                self.collect_pure_reads(&s.body.node, target, &inner);
            }
            Expr::Parallel { branches } => {
                for b in branches {
                    if let Some(t) = &b.timeout_ms {
                        self.collect_pure_reads(&t.node, target, scope);
                    }
                    self.collect_pure_reads(&b.value.node, target, scope);
                }
            }
        }
    }
}

/// Unwrap nested static map lookups (`(:k target)`, `(get target :k)`, `(get-in target [:a :b])`,
/// and `PathExpr` segments) rooted at a `PathExpr`, returning the flattened path plus any default
/// expressions that must also be scanned for reads.
/// Call `f` with each expression directly inside `expr`.
fn for_each_child(expr: &Spanned<Expr>, f: &mut dyn FnMut(&Spanned<Expr>)) {
    let each = |es: &[Spanned<Expr>], f: &mut dyn FnMut(&Spanned<Expr>)| {
        for e in es {
            f(e);
        }
    };
    match &expr.node {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Var(_) => {}
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
            each(items, f)
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                f(v);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            f(target);
            if let Some(d) = default {
                f(d);
            }
        }
        Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => each(args, f),
        Expr::Coll {
            body,
            collection,
            init,
            ..
        } => {
            f(collection);
            if let Some(i) = init {
                f(i);
            }
            f(body);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                for d in b.pattern.default_exprs() {
                    f(d);
                }
                f(&b.value);
            }
            f(body);
        }
        Expr::Parallel { branches } => {
            for br in branches {
                if let Some(t) = &br.timeout_ms {
                    f(t);
                }
                f(&br.value);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        }
        | Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            f(cond);
            f(then_branch);
            if let Some(e) = else_branch {
                f(e);
            }
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            f(cond);
            f(body);
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            f(&binding.value);
            f(then_branch);
            if let Some(e) = else_branch {
                f(e);
            }
        }
        Expr::WhenLet { binding, body } => {
            f(&binding.value);
            f(body);
        }
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                f(item);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            f(scrutinee);
            for (_, a) in arms {
                f(a);
            }
            if let Some(e) = else_branch {
                f(e);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, a) in arms {
                f(c);
                f(a);
            }
            if let Some(e) = else_branch {
                f(e);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            f(body);
            for (c, h) in catch_arms {
                f(c);
                f(h);
            }
            if let Some(e) = else_branch {
                f(e);
            }
        }
        Expr::Call(call) => {
            each(&call.args, f);
            for (_, v) in &call.options {
                f(v);
            }
        }
        Expr::Fn { body, .. } => f(body),
        Expr::Split(s) => {
            f(&s.collection);
            if let Some(t) = &s.timeout_ms {
                f(t);
            }
            f(&s.body);
        }
        Expr::Loop(l) => {
            for b in &l.bindings {
                f(&b.value);
            }
            if let Some(t) = &l.timeout_ms {
                f(t);
            }
            f(&l.body);
        }
    }
}

fn extract_static_path_chain<'a>(expr: &'a Expr) -> Option<(String, Vec<String>, Vec<&'a Expr>)> {
    let mut rev_segments: Vec<String> = Vec::new();
    let mut defaults: Vec<&'a Expr> = Vec::new();
    let mut cur = expr;
    loop {
        match cur {
            Expr::Var(name) => {
                rev_segments.reverse();
                return Some((name.clone(), rev_segments, defaults));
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
                    Expr::Int(i) => i.to_string(),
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
                        Expr::Int(i) => segs.push(i.to_string()),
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

/// Collect helper names transitively called from `helper_name`'s body.
fn collect_transitive_helper_calls(
    helper_name: &str,
    helpers: &[LispHelper],
    out: &mut Vec<String>,
) {
    let mut visited = BTreeSet::new();
    let mut stack = vec![helper_name.to_string()];
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        if let Some(h) = helpers.iter().find(|h| h.name.node == cur) {
            let mut direct = Vec::new();
            for p in &h.params {
                for def in p.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, &mut direct);
                }
            }
            collect_helper_calls_in_expr(&h.body.node, &mut direct);
            for dep in direct {
                if !out.iter().any(|existing| existing == &dep) {
                    out.push(dep.clone());
                }
                stack.push(dep);
            }
        }
    }
}

/// Collect `(defn- ...)` helper names directly called inside an expression.
pub fn collect_helper_calls_in_expr(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::HelperCall { name, args } => {
            if !out.iter().any(|h| h == name) {
                out.push(name.clone());
            }
            for a in args {
                collect_helper_calls_in_expr(&a.node, out);
            }
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
            for item in items {
                collect_helper_calls_in_expr(&item.node, out);
            }
        }
        Expr::Map(entries) => {
            for (_, val) in entries {
                collect_helper_calls_in_expr(&val.node, out);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            collect_helper_calls_in_expr(&target.node, out);
            if let Some(def) = default {
                collect_helper_calls_in_expr(&def.node, out);
            }
        }
        Expr::PureCall { args, .. } => {
            for a in args {
                collect_helper_calls_in_expr(&a.node, out);
            }
        }
        Expr::Coll {
            init,
            collection,
            body,
            ..
        } => {
            if let Some(i) = init {
                collect_helper_calls_in_expr(&i.node, out);
            }
            collect_helper_calls_in_expr(&collection.node, out);
            collect_helper_calls_in_expr(&body.node, out);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_helper_calls_in_expr(&b.value.node, out);
                for def in b.pattern.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, out);
                }
            }
            collect_helper_calls_in_expr(&body.node, out);
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        }
        | Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_helper_calls_in_expr(&cond.node, out);
            collect_helper_calls_in_expr(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, out);
            }
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            collect_helper_calls_in_expr(&cond.node, out);
            collect_helper_calls_in_expr(&body.node, out);
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            collect_helper_calls_in_expr(&binding.value.node, out);
            for def in binding.pattern.default_exprs() {
                collect_helper_calls_in_expr(&def.node, out);
            }
            collect_helper_calls_in_expr(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, out);
            }
        }
        Expr::WhenLet { binding, body } => {
            collect_helper_calls_in_expr(&binding.value.node, out);
            for def in binding.pattern.default_exprs() {
                collect_helper_calls_in_expr(&def.node, out);
            }
            collect_helper_calls_in_expr(&body.node, out);
        }
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_helper_calls_in_expr(&item.node, out);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            collect_helper_calls_in_expr(&scrutinee.node, out);
            for (_, arm) in arms {
                collect_helper_calls_in_expr(&arm.node, out);
            }
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, arm) in arms {
                collect_helper_calls_in_expr(&c.node, out);
                collect_helper_calls_in_expr(&arm.node, out);
            }
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_helper_calls_in_expr(&body.node, out);
            for (c, arm) in catch_arms {
                collect_helper_calls_in_expr(&c.node, out);
                collect_helper_calls_in_expr(&arm.node, out);
            }
            if let Some(el) = else_branch {
                collect_helper_calls_in_expr(&el.node, out);
            }
        }
        Expr::Loop(l) => {
            if let Some(t) = &l.timeout_ms {
                collect_helper_calls_in_expr(&t.node, out);
            }
            for b in &l.bindings {
                collect_helper_calls_in_expr(&b.value.node, out);
                for def in b.pattern.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, out);
                }
            }
            collect_helper_calls_in_expr(&l.body.node, out);
        }
        Expr::Fn { params, body } => {
            for p in params {
                for def in p.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, out);
                }
            }
            collect_helper_calls_in_expr(&body.node, out);
        }
        Expr::Call(call) => {
            for a in &call.args {
                collect_helper_calls_in_expr(&a.node, out);
            }
            for (_, v) in &call.options {
                collect_helper_calls_in_expr(&v.node, out);
            }
        }
        Expr::Split(s) => {
            collect_helper_calls_in_expr(&s.collection.node, out);
            if let Some(t) = &s.timeout_ms {
                collect_helper_calls_in_expr(&t.node, out);
            }
            for p in std::iter::once(&s.item_pattern).chain(&s.index_pattern) {
                for def in p.default_exprs() {
                    collect_helper_calls_in_expr(&def.node, out);
                }
            }
            collect_helper_calls_in_expr(&s.body.node, out);
        }
        Expr::Parallel { branches } => {
            for b in branches {
                if let Some(t) = &b.timeout_ms {
                    collect_helper_calls_in_expr(&t.node, out);
                }
                collect_helper_calls_in_expr(&b.value.node, out);
            }
        }
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Var(_) => {}
    }
}
