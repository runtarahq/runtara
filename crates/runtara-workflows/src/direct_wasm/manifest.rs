// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned manifest emitted by the production direct WebAssembly compiler.
//!
//! Flattens a parsed DSL `ExecutionGraph` (plus any preloaded child graphs) into
//! the `DirectWorkflowManifest` — the normalized IR the rest of the emitter reads
//! instead of touching raw DSL. Steps are walked in id order and their config
//! pulled into per-kind tables, each assigned a stable manifest-wide integer id,
//! because raw Wasm can only address data by small numeric ids and segment
//! offsets (not by walking a tree). Everything is canonicalized (key-sorted JSON,
//! sorted edges) and SHA-256 checksummed with the checksum field omitted, so
//! identical graphs produce byte-identical artifacts — deterministic,
//! content-addressable caching. It also performs direct-path-only desugaring with
//! no DSL equivalent: lowering an `AiAgent` step into `ai-tools` capability calls
//! (request mapping, tool defs from labelled edges, memory providers) and merging
//! child-graph agent ids up into the parent so composition imports them.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use runtara_dsl::agent_meta::{AgentCatalog, capability_tags};
use runtara_dsl::{AgentStep, ExecutionGraph, ExecutionPlanEdge, MappingValue, Step};
use sha2::{Digest, Sha256};

use crate::compile::TEMPLATE_MAJOR_VERSION;
use crate::graph_identity::{identity_message, identity_mismatches, step_id};
use crate::workflow_features::{
    WorkflowFeature, WorkflowFeatureSummary, analyze_workflow_features,
};

/// Current direct workflow manifest schema version.
/// Version 3 opts into structured durable keys; version 4 adds graph-qualified
/// runtime configuration lookup; version 5 carries each workflow's
/// `stateSchema`.
pub const DIRECT_WORKFLOW_MANIFEST_VERSION: u32 = 5;

/// How a graph's SetState and GetState steps keep their state. Decided per
/// compile ([`DirectWorkflowManifest::configure_run_state`]), never
/// serialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectStateMode {
    /// The outer durable run's published state, through the host's
    /// `runtara:workflow/state`.
    Published,
    /// State local to the invocation, kept by the stdlib. `checkpoint` when
    /// the run can replay (durable, with the runtime): the steps then
    /// checkpoint what they wrote and read.
    Local {
        /// Whether the steps checkpoint what they wrote and read.
        checkpoint: bool,
    },
}

impl Default for DirectStateMode {
    fn default() -> Self {
        Self::Local { checkpoint: false }
    }
}

/// Versioned, deterministic manifest for a workflow graph.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectWorkflowManifest {
    /// Manifest schema version.
    pub version: u32,
    /// Generated workflow template major version used for cache invalidation.
    pub template_major_version: String,
    /// SHA-256 over the manifest with this field omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    /// Root graph manifest.
    pub graph: DirectGraphManifest,
    /// Statically preloaded child workflow graphs available for inline
    /// `EmbedWorkflow` lowering. All graphs share the same manifest-wide id
    /// allocator as the root graph.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_workflows: Vec<DirectChildWorkflowGraphManifest>,
    /// Feature summary used by direct-emitter gating and cache metadata.
    pub feature_summary: WorkflowFeatureSummary,
}

impl DirectWorkflowManifest {
    /// Return the computed manifest checksum.
    pub fn checksum(&self) -> &str {
        self.checksum.as_deref().unwrap_or_default()
    }

    /// Serialize this manifest to stable JSON bytes.
    pub fn to_canonical_json(&self) -> Result<Vec<u8>, DirectManifestError> {
        serde_json::to_vec(self).map_err(DirectManifestError::Serialize)
    }

    /// Agent ids the emitted code treats as workflow-agents anywhere in the
    /// root graph, its nested graphs and its embedded children. Their invokes
    /// forward a `suspended` outcome, so composition requires each of these
    /// agents to resolve as a staged workflow-agent.
    pub fn workflow_agent_ids(&self) -> std::collections::BTreeSet<String> {
        fn collect(graph: &DirectGraphManifest, ids: &mut std::collections::BTreeSet<String>) {
            for agent in &graph.agents {
                if agent.is_workflow_agent && agent.child_run.is_none() {
                    ids.insert(agent.agent_id.clone());
                }
            }
            for step in &graph.steps {
                for nested in &step.nested_graphs {
                    collect(&nested.graph, ids);
                }
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        collect(&self.graph, &mut ids);
        for child in &self.child_workflows {
            collect(&child.graph, &mut ids);
        }
        ids
    }

    /// Every capability each agent is called with, anywhere in the root graph,
    /// its nested graphs or its embedded children, mapped to whether the
    /// compile treated the call as suspending. Composition checks it against
    /// each agent's `.meta.json`.
    pub fn agent_capability_sites(
        &self,
    ) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, bool>> {
        type Sites = std::collections::BTreeMap<String, std::collections::BTreeMap<String, bool>>;
        fn collect(graph: &DirectGraphManifest, sites: &mut Sites) {
            for agent in &graph.agents {
                let suspends = sites
                    .entry(agent.agent_id.clone())
                    .or_default()
                    .entry(agent.capability_id.clone())
                    .or_default();
                *suspends |= agent.suspends;
            }
            for step in &graph.steps {
                for nested in &step.nested_graphs {
                    collect(&nested.graph, sites);
                }
            }
        }
        let mut sites = Sites::new();
        collect(&self.graph, &mut sites);
        for child in &self.child_workflows {
            collect(&child.graph, &mut sites);
        }
        sites
    }

    /// Whether an operation-scoped (suspending or control) call site exists
    /// anywhere in the root graph, its nested graphs or its embedded children.
    /// Only then does the workflow import `runtara:workflow/operation`,
    /// so every other artifact keeps its exact bytes.
    pub fn has_operation_scoped_sites(&self) -> bool {
        fn any(graph: &DirectGraphManifest) -> bool {
            graph.agents.iter().any(|agent| agent.operation_scoped)
                || graph
                    .steps
                    .iter()
                    .any(|step| step.nested_graphs.iter().any(|nested| any(&nested.graph)))
        }
        any(&self.graph) || self.child_workflows.iter().any(|child| any(&child.graph))
    }

    /// Decide how every graph keeps state: the root graph and its bodies
    /// publish when `publish` (a top-level compile of a durable workflow);
    /// everything else, embedded children included, keeps local state,
    /// checkpointed in durable graphs when `runtime` is imported.
    pub fn configure_run_state(&mut self, publish: bool, runtime: bool) {
        fn set(graph: &mut DirectGraphManifest, publish: bool, runtime: bool) {
            graph.state_mode = if publish {
                DirectStateMode::Published
            } else {
                DirectStateMode::Local {
                    checkpoint: runtime && graph.durable,
                }
            };
            for step in &mut graph.steps {
                for nested in &mut step.nested_graphs {
                    set(&mut nested.graph, publish, runtime);
                }
            }
        }
        let publish = publish && self.graph.durable;
        set(&mut self.graph, publish, runtime);
        for child in &mut self.child_workflows {
            set(&mut child.graph, false, runtime);
        }
    }

    /// Whether a Journal step anywhere draws random bits: only then does the
    /// workflow import `wasi:random/random`.
    pub fn draws_random(&self) -> bool {
        fn any(graph: &DirectGraphManifest) -> bool {
            graph.steps.iter().any(|step| {
                (step.step_type == "Journal"
                    && step.body.get("kind").and_then(serde_json::Value::as_str) == Some("random"))
                    || step.nested_graphs.iter().any(|nested| any(&nested.graph))
            })
        }
        any(&self.graph) || self.child_workflows.iter().any(|child| any(&child.graph))
    }

    /// Whether a SetState or GetState step publishes state. Only then does
    /// the workflow import `runtara:workflow/state`.
    pub fn publishes_state(&self) -> bool {
        fn any(graph: &DirectGraphManifest) -> bool {
            graph.steps.iter().any(|step| {
                (graph.state_mode == DirectStateMode::Published
                    && matches!(step.step_type.as_str(), "SetState" | "GetState"))
                    || step.nested_graphs.iter().any(|nested| any(&nested.graph))
            })
        }
        any(&self.graph)
    }

    /// Whether a WaitForInstances step sits anywhere in the root graph, its
    /// nested graphs or its embedded children. Only then does the workflow
    /// import `runtara:workflow/waits`.
    pub fn has_wait_for_instances(&self) -> bool {
        fn any(graph: &DirectGraphManifest) -> bool {
            graph.steps.iter().any(|step| {
                step.step_type == "WaitForInstances"
                    || step.nested_graphs.iter().any(|nested| any(&nested.graph))
            })
        }
        any(&self.graph) || self.child_workflows.iter().any(|child| any(&child.graph))
    }

    /// Whether a call anywhere in the root graph, its nested graphs or its
    /// embedded children runs a workflow-agent as a child run.
    pub fn has_child_runs(&self) -> bool {
        fn any(graph: &DirectGraphManifest) -> bool {
            graph.agents.iter().any(|agent| agent.child_run.is_some())
                || graph
                    .steps
                    .iter()
                    .flat_map(|step| &step.nested_graphs)
                    .any(|nested| any(&nested.graph))
        }
        any(&self.graph) || self.child_workflows.iter().any(|child| any(&child.graph))
    }

    /// Agent ids with a suspending call site anywhere in the root graph, its
    /// nested graphs or its embedded children. Each is handed its continuation
    /// in its input's `_operation`.
    pub fn suspending_agent_ids(&self) -> std::collections::BTreeSet<String> {
        fn collect(graph: &DirectGraphManifest, ids: &mut std::collections::BTreeSet<String>) {
            for agent in &graph.agents {
                if agent.suspends {
                    ids.insert(agent.agent_id.clone());
                }
            }
            for step in &graph.steps {
                for nested in &step.nested_graphs {
                    collect(&nested.graph, ids);
                }
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        collect(&self.graph, &mut ids);
        for child in &self.child_workflows {
            collect(&child.graph, &mut ids);
        }
        ids
    }
}

/// Deterministic manifest for one execution graph.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectGraphManifest {
    /// Human-readable graph name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Graph entry point step id.
    pub entry_point: String,
    /// Effective graph durability. `None` in the DSL inherits from the parent.
    pub durable: bool,
    /// Maximum cumulative rate-limit retry wait budget for this graph.
    pub rate_limit_budget_ms: u64,
    /// Graph-level constant variables as canonical JSON.
    pub variables: serde_json::Value,
    /// Graph input schema as canonical JSON.
    pub input_schema: serde_json::Value,
    /// Graph output schema as canonical JSON.
    pub output_schema: serde_json::Value,
    /// Steps sorted by step id.
    pub steps: Vec<DirectStepManifest>,
    /// Mapping definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mappings: Vec<DirectMappingManifest>,
    /// Condition definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<DirectConditionManifest>,
    /// Split definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<DirectSplitManifest>,
    /// While definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub whiles: Vec<DirectWhileManifest>,
    /// Filter definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<DirectFilterManifest>,
    /// Switch definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub switches: Vec<DirectSwitchManifest>,
    /// GroupBy definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_bys: Vec<DirectGroupByManifest>,
    /// Delay definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delays: Vec<DirectDelayManifest>,
    /// Log definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<DirectLogManifest>,
    /// Error definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<DirectErrorManifest>,
    /// Agent definitions addressable by generated direct Wasm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<DirectAgentManifest>,
    /// Execution-plan edges in deterministic routing order.
    pub edges: Vec<DirectEdgeManifest>,
    /// The workflow's `stateSchema` as canonical JSON; only on a workflow's
    /// own graph (the root and each embedded child), when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_schema: Option<serde_json::Value>,
    /// How this graph's state steps keep state; see
    /// [`DirectWorkflowManifest::configure_run_state`].
    #[serde(skip)]
    pub state_mode: DirectStateMode,
}

/// Deterministic manifest for one DSL step.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectStepManifest {
    /// DSL step id.
    pub id: String,
    /// DSL step type.
    pub step_type: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Canonical JSON serialization of the step.
    pub body: serde_json::Value,
    /// Nested graphs owned by this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested_graphs: Vec<DirectNestedGraphManifest>,
}

/// Nested graph attached to a step.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectNestedGraphManifest {
    /// Role of the nested graph, for example `split.subgraph`.
    pub role: String,
    /// Nested graph manifest.
    pub graph: Box<DirectGraphManifest>,
}

/// Input used to include one statically preloaded child workflow in a direct
/// manifest.
#[derive(Debug, Clone, Copy)]
pub struct DirectManifestChildWorkflowInput<'a> {
    /// `EmbedWorkflow` call-site step id that references this child.
    pub step_id: &'a str,
    /// Referenced child workflow id.
    pub workflow_id: &'a str,
    /// Version requested by the parent DSL, such as `latest` or `2`.
    pub version_requested: &'a str,
    /// Version resolved by the caller before direct compilation.
    pub version_resolved: i32,
    /// Child workflow graph.
    pub execution_graph: &'a ExecutionGraph,
}

/// Statically preloaded child workflow graph serialized into the direct
/// manifest.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectChildWorkflowGraphManifest {
    /// `EmbedWorkflow` call-site step id that references this child.
    pub step_id: String,
    /// Referenced child workflow id.
    pub workflow_id: String,
    /// Version requested by the parent DSL, such as `latest` or `2`.
    pub version_requested: String,
    /// Version resolved by the caller before direct compilation.
    pub version_resolved: i32,
    /// Child graph manifest.
    pub graph: DirectGraphManifest,
    /// Feature summary for this child graph.
    pub feature_summary: WorkflowFeatureSummary,
}

/// Deterministic mapping definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectMappingManifest {
    /// Manifest-wide mapping identifier.
    pub id: u32,
    /// Step that owns this mapping.
    pub step_id: String,
    /// Step type that owns this mapping.
    pub step_type: String,
    /// Mapping role within the step, for example `finish.inputMapping`.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL mapping.
    pub value: serde_json::Value,
}

/// Deterministic condition definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectConditionManifest {
    /// Manifest-wide condition identifier.
    pub id: u32,
    /// Step or edge source that owns this condition.
    pub owner_id: String,
    /// Owner type, for example `Conditional` or `Edge`.
    pub owner_type: String,
    /// Condition role, for example `conditional.condition`.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL condition expression.
    pub value: serde_json::Value,
}

/// Deterministic Split definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSplitManifest {
    /// Manifest-wide Split identifier.
    pub id: u32,
    /// Step that owns this Split config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Split config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Effective Split durability after graph-level inheritance is applied.
    pub durable: bool,
    /// Canonical JSON serialization of the DSL Split config.
    pub value: serde_json::Value,
    /// Canonical JSON serialization of the per-iteration input schema.
    pub input_schema: serde_json::Value,
    /// Canonical JSON serialization of the per-iteration output schema.
    pub output_schema: serde_json::Value,
}

/// Deterministic While definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectWhileManifest {
    /// Manifest-wide While identifier.
    pub id: u32,
    /// Step that owns this While config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this While config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL While config.
    pub value: serde_json::Value,
    /// Canonical JSON serialization of the While condition expression.
    pub condition: serde_json::Value,
}

/// Deterministic Filter definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectFilterManifest {
    /// Manifest-wide Filter identifier.
    pub id: u32,
    /// Step that owns this Filter config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Filter config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL Filter config.
    pub value: serde_json::Value,
}

/// Deterministic Switch definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSwitchManifest {
    /// Manifest-wide Switch identifier.
    pub id: u32,
    /// Step that owns this Switch config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Switch config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL Switch config.
    pub value: serde_json::Value,
}

/// Deterministic GroupBy definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectGroupByManifest {
    /// Manifest-wide GroupBy identifier.
    pub id: u32,
    /// Step that owns this GroupBy config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this GroupBy config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL GroupBy config.
    pub value: serde_json::Value,
}

/// Deterministic Delay definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectDelayManifest {
    /// Manifest-wide Delay identifier.
    pub id: u32,
    /// Step that owns this Delay config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Delay config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Effective Delay durability after graph-level inheritance is applied.
    pub durable: bool,
    /// Canonical JSON serialization of `DelayStep.durationMs`.
    pub duration_ms: serde_json::Value,
}

/// Deterministic Log definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectLogManifest {
    /// Manifest-wide Log identifier.
    pub id: u32,
    /// Step that owns this Log config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Log config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL Log step.
    pub value: serde_json::Value,
}

/// Deterministic Error definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectErrorManifest {
    /// Manifest-wide Error identifier.
    pub id: u32,
    /// Step that owns this Error config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Error config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Canonical JSON serialization of the DSL Error step.
    pub value: serde_json::Value,
}

/// Deterministic Agent definition referenced by direct-emitted Wasm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectAgentManifest {
    /// Manifest-wide Agent identifier.
    pub id: u32,
    /// Step that owns this Agent config.
    pub step_id: String,
    /// Human-readable step name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Step type that owns this Agent config.
    pub step_type: String,
    /// Config role within the step.
    pub purpose: String,
    /// Agent component id.
    pub agent_id: String,
    /// Capability id passed to the agent component.
    pub capability_id: String,
    /// Optional workflow connection id (same-tenant literal binding).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    /// Optional resolvable connection binding (a `MappingValue`), evaluated
    /// against the execution source at runtime by the stdlib
    /// `resolve-connection-id`; wins over `connection_id` when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_ref: Option<serde_json::Value>,
    /// Effective Agent durability after graph-level inheritance is applied.
    pub durable: bool,
    /// Whether the referenced capability is marked rate-limited in the Agent catalog.
    pub rate_limited: bool,
    /// Whether the target is a published workflow-agent (catalog capability
    /// tagged `workflow-agent`). Gates the pre-invoke envelope wrap that
    /// namespaces a composed child's checkpoint ids — native agents must
    /// never receive an envelope-shaped input. Skipped when false so existing
    /// manifests stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_workflow_agent: bool,
    /// A workflow-agent whose version may park runs as a child run of its
    /// own (`runtara:api/tasks`), not composed into this workflow: the
    /// `/v1/tasks` binding of the version it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_run: Option<String>,
    /// Whether the catalog declares the capability `suspends`: the site calls
    /// the agent inside an operation scope. Skipped
    /// when false so existing manifests stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspends: bool,
    /// Whether the call is operation-scoped (catalog: the capability suspends
    /// or belongs to the control agent). Such a site never shares a parallel
    /// window. Skipped when false so existing manifests stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operation_scoped: bool,
    /// Manifest-wide mapping id for Agent inputs.
    pub input_mapping_id: u32,
    /// Required capability inputs validated after runtime references resolve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_inputs: Vec<DirectAgentRequiredInputManifest>,
    /// Maximum retry attempts configured on the Agent step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Base retry delay configured on the Agent step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_delay: Option<u64>,
    /// Total Agent-step budget in milliseconds, lowered as a cooperative
    /// deadline that covers preparation, retries and durable suspension (see
    /// `compile/agent_deadline.rs`). The support gate accepts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Referenced Agent definition for a synthetic invocation's budget. Its
    /// owning `step_id` still identifies the AI caller for configuration lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_step_id: Option<String>,
}

/// Required Agent capability input metadata used by direct runtime validation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectAgentRequiredInputManifest {
    /// Field name.
    pub name: String,
    /// Field type for diagnostics.
    pub field_type: String,
    /// Optional field description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Deterministic manifest for one execution-plan edge.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectEdgeManifest {
    /// Original position in `ExecutionGraph.executionPlan`.
    pub ordinal: usize,
    /// Source step id.
    pub from_step: String,
    /// Target step id.
    pub to_step: String,
    /// Optional edge label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional edge condition as canonical JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<serde_json::Value>,
    /// Manifest-wide condition identifier for this edge condition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_id: Option<u32>,
    /// Optional edge priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

/// Errors returned while building or serializing a direct workflow manifest.
#[derive(Debug)]
pub enum DirectManifestError {
    /// A DSL map key and the step's declared ID disagree.
    StepIdMismatch {
        /// JSON pointer to the graph containing this step; empty for the root.
        graph_path: String,
        /// Key in the graph's step map.
        step_key: String,
        /// Conflicting ID declared inside the step.
        step_id: String,
    },
    /// A DSL value failed to serialize into the manifest.
    Serialize(serde_json::Error),
}

impl fmt::Display for DirectManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirectManifestError::StepIdMismatch {
                graph_path,
                step_key,
                step_id,
            } => {
                write!(f, "{}", identity_message(graph_path, step_key, step_id))
            }
            DirectManifestError::Serialize(err) => {
                write!(f, "failed to serialize direct workflow manifest: {err}")
            }
        }
    }
}

impl std::error::Error for DirectManifestError {}

/// Build a deterministic direct workflow manifest from a parsed DSL graph.
pub fn build_direct_workflow_manifest(
    graph: &ExecutionGraph,
) -> Result<DirectWorkflowManifest, DirectManifestError> {
    build_direct_workflow_manifest_with_agent_catalog(graph, None)
}

/// Build a deterministic direct workflow manifest using an optional Agent catalog.
pub fn build_direct_workflow_manifest_with_agent_catalog(
    graph: &ExecutionGraph,
    agent_catalog: Option<&AgentCatalog>,
) -> Result<DirectWorkflowManifest, DirectManifestError> {
    build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(graph, &[], agent_catalog)
}

/// Build a deterministic direct workflow manifest with statically preloaded
/// child workflow graphs and an optional Agent catalog.
pub fn build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(
    graph: &ExecutionGraph,
    child_workflows: &[DirectManifestChildWorkflowInput<'_>],
    agent_catalog: Option<&AgentCatalog>,
) -> Result<DirectWorkflowManifest, DirectManifestError> {
    let mut mismatches = identity_mismatches(graph, "");
    for (index, child) in child_workflows.iter().enumerate() {
        mismatches.extend(identity_mismatches(
            child.execution_graph,
            &format!("/childWorkflows/{index}/executionGraph"),
        ));
    }
    if let Some(error) = mismatches.into_iter().next() {
        return Err(DirectManifestError::StepIdMismatch {
            graph_path: error.graph_path,
            step_key: error.step_key,
            step_id: error.step_id,
        });
    }
    let mut feature_summary = analyze_workflow_features(graph);
    // An AiAgent step lowers as an invoke of the `ai-tools` `chat-completion`
    // capability, so the workflow must import the ai-tools agent component even
    // though the AiAgent step carries no agent_id of its own. This is
    // direct-emitter-specific (the generated path links provider logic inline),
    // so it is added here rather than in the shared feature analyzer.
    if feature_summary.features.contains(&WorkflowFeature::AiAgent)
        && !feature_summary.agent_ids.iter().any(|id| id == "ai-tools")
    {
        feature_summary.agent_ids.push("ai-tools".to_string());
        feature_summary.agent_ids.sort();
    }
    let root_durable = graph.durable.unwrap_or(true);
    let mut state = DirectManifestBuildState {
        child_tool_inputs: child_workflows
            .iter()
            .map(|child| {
                (
                    child.step_id.to_string(),
                    super::tool_schema::ChildToolInput {
                        name: child.execution_graph.name.clone(),
                        description: child.execution_graph.description.clone(),
                        input_schema: child.execution_graph.input_schema.clone(),
                    },
                )
            })
            .collect(),
        ..DirectManifestBuildState::default()
    };
    let root_graph = graph_manifest(graph, root_durable, None, &mut state, agent_catalog)?;
    let mut child_workflows = child_workflows.to_vec();
    child_workflows.sort_by(|left, right| {
        (
            left.step_id,
            left.workflow_id,
            left.version_resolved,
            left.version_requested,
        )
            .cmp(&(
                right.step_id,
                right.workflow_id,
                right.version_resolved,
                right.version_requested,
            ))
    });
    let child_workflows = child_workflows
        .into_iter()
        .map(|child| {
            let child_durable = child.execution_graph.durable.unwrap_or(true);
            // An embedded child is its own workflow: its own budget applies.
            let graph = graph_manifest(
                child.execution_graph,
                child_durable,
                None,
                &mut state,
                agent_catalog,
            )?;
            Ok(DirectChildWorkflowGraphManifest {
                step_id: child.step_id.to_string(),
                workflow_id: child.workflow_id.to_string(),
                version_requested: child.version_requested.to_string(),
                version_resolved: child.version_resolved,
                graph,
                feature_summary: analyze_workflow_features(child.execution_graph),
            })
        })
        .collect::<Result<Vec<_>, DirectManifestError>>()?;

    // Each EmbedWorkflow child runs inline in the composed parent, so the parent
    // must import every agent component its children reference (and ai-tools if a
    // child uses an AiAgent step). Without this merge a child Agent/AiAgent step
    // would have no matching import and fail composition — the reason embed
    // children were previously restricted to trivial control-flow-only graphs.
    for child in &child_workflows {
        for agent_id in &child.feature_summary.agent_ids {
            if !feature_summary.agent_ids.contains(agent_id) {
                feature_summary.agent_ids.push(agent_id.clone());
            }
        }
        if child
            .feature_summary
            .features
            .contains(&WorkflowFeature::AiAgent)
            && !feature_summary.agent_ids.iter().any(|id| id == "ai-tools")
        {
            feature_summary.agent_ids.push("ai-tools".to_string());
        }
    }
    feature_summary.agent_ids.sort();
    feature_summary.agent_ids.dedup();
    // A workflow-agent that runs as a child run is not composed: nothing
    // imports or links its component.
    feature_summary.agent_ids.retain(|agent_id| {
        !agent_catalog.is_some_and(|catalog| {
            catalog.agent(agent_id).is_some_and(|agent| {
                agent.capabilities.iter().any(|capability| {
                    capability
                        .workflow_run
                        .as_ref()
                        .is_some_and(|target| target.parks)
                })
            })
        })
    });

    let mut manifest = DirectWorkflowManifest {
        version: DIRECT_WORKFLOW_MANIFEST_VERSION,
        template_major_version: TEMPLATE_MAJOR_VERSION.to_string(),
        checksum: None,
        graph: root_graph,
        child_workflows,
        feature_summary,
    };

    let canonical = serde_json::to_vec(&manifest).map_err(DirectManifestError::Serialize)?;
    manifest.checksum = Some(sha256_hex(&canonical));
    Ok(manifest)
}

#[derive(Debug, Default)]
struct DirectManifestBuildState {
    next_mapping_id: u32,
    next_condition_id: u32,
    next_split_id: u32,
    next_while_id: u32,
    next_filter_id: u32,
    next_switch_id: u32,
    next_group_by_id: u32,
    next_delay_id: u32,
    next_log_id: u32,
    next_error_id: u32,
    next_agent_id: u32,
    /// The input each embedded child takes, by EmbedWorkflow step id: an
    /// EmbedWorkflow step used as an AI Agent tool is shown it.
    child_tool_inputs: super::tool_schema::ChildToolInputs,
}

impl DirectManifestBuildState {
    fn allocate_mapping_id(&mut self) -> u32 {
        let id = self.next_mapping_id;
        self.next_mapping_id += 1;
        id
    }

    fn allocate_condition_id(&mut self) -> u32 {
        let id = self.next_condition_id;
        self.next_condition_id += 1;
        id
    }

    fn allocate_split_id(&mut self) -> u32 {
        let id = self.next_split_id;
        self.next_split_id += 1;
        id
    }

    fn allocate_while_id(&mut self) -> u32 {
        let id = self.next_while_id;
        self.next_while_id += 1;
        id
    }

    fn allocate_filter_id(&mut self) -> u32 {
        let id = self.next_filter_id;
        self.next_filter_id += 1;
        id
    }

    fn allocate_switch_id(&mut self) -> u32 {
        let id = self.next_switch_id;
        self.next_switch_id += 1;
        id
    }

    fn allocate_group_by_id(&mut self) -> u32 {
        let id = self.next_group_by_id;
        self.next_group_by_id += 1;
        id
    }

    fn allocate_delay_id(&mut self) -> u32 {
        let id = self.next_delay_id;
        self.next_delay_id += 1;
        id
    }

    fn allocate_log_id(&mut self) -> u32 {
        let id = self.next_log_id;
        self.next_log_id += 1;
        id
    }

    fn allocate_error_id(&mut self) -> u32 {
        let id = self.next_error_id;
        self.next_error_id += 1;
        id
    }

    fn allocate_agent_id(&mut self) -> u32 {
        let id = self.next_agent_id;
        self.next_agent_id += 1;
        id
    }
}

/// `inherited_rate_limit_budget_ms` is `None` for a workflow's own graph and
/// the enclosing graph's budget for a nested graph (Split/While body, onWait):
/// `rateLimitBudgetMs` is a workflow-wide setting, so a nested graph's own
/// value is ignored. Durability instead follows the nearest explicit setting.
fn graph_manifest(
    graph: &ExecutionGraph,
    inherited_durable: bool,
    inherited_rate_limit_budget_ms: Option<u64>,
    state: &mut DirectManifestBuildState,
    agent_catalog: Option<&AgentCatalog>,
) -> Result<DirectGraphManifest, DirectManifestError> {
    let durable = graph.durable.unwrap_or(inherited_durable);
    let rate_limit_budget_ms = inherited_rate_limit_budget_ms.unwrap_or(graph.rate_limit_budget_ms);
    let mut step_values = graph.steps.values().collect::<Vec<_>>();
    step_values.sort_by(|left, right| step_id(left).cmp(step_id(right)));

    let mut collections = DirectGraphManifestCollections::default();
    let steps = step_values
        .into_iter()
        .map(|step| {
            step_manifest(
                step,
                graph,
                durable,
                rate_limit_budget_ms,
                state,
                &mut collections,
                agent_catalog,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    collections.mappings.sort_by_key(|left| left.id);
    collections.conditions.sort_by_key(|left| left.id);
    collections.splits.sort_by_key(|left| left.id);
    collections.whiles.sort_by_key(|left| left.id);
    collections.filters.sort_by_key(|left| left.id);
    collections.switches.sort_by_key(|left| left.id);
    collections.group_bys.sort_by_key(|left| left.id);
    collections.delays.sort_by_key(|left| left.id);
    collections.logs.sort_by_key(|left| left.id);
    collections.errors.sort_by_key(|left| left.id);
    collections.agents.sort_by_key(|left| left.id);

    let mut edges = graph
        .execution_plan
        .iter()
        .enumerate()
        .map(|(ordinal, edge)| edge_manifest(ordinal, edge, state, &mut collections))
        .collect::<Result<Vec<_>, _>>()?;
    edges.sort_by(compare_edges);

    Ok(DirectGraphManifest {
        name: graph.name.clone(),
        entry_point: graph.entry_point.clone(),
        durable,
        rate_limit_budget_ms,
        variables: canonical_json(&graph.variables)?,
        input_schema: canonical_json(&graph.input_schema)?,
        output_schema: canonical_json(&graph.output_schema)?,
        steps,
        mappings: collections.mappings,
        conditions: collections.conditions,
        splits: collections.splits,
        whiles: collections.whiles,
        filters: collections.filters,
        switches: collections.switches,
        group_bys: collections.group_bys,
        delays: collections.delays,
        logs: collections.logs,
        errors: collections.errors,
        agents: collections.agents,
        edges,
        state_schema: if graph.state_schema.is_empty() {
            None
        } else {
            Some(canonical_json(&graph.state_schema)?)
        },
        state_mode: DirectStateMode::default(),
    })
}

#[derive(Default)]
struct DirectGraphManifestCollections {
    mappings: Vec<DirectMappingManifest>,
    conditions: Vec<DirectConditionManifest>,
    splits: Vec<DirectSplitManifest>,
    whiles: Vec<DirectWhileManifest>,
    filters: Vec<DirectFilterManifest>,
    switches: Vec<DirectSwitchManifest>,
    group_bys: Vec<DirectGroupByManifest>,
    delays: Vec<DirectDelayManifest>,
    logs: Vec<DirectLogManifest>,
    errors: Vec<DirectErrorManifest>,
    agents: Vec<DirectAgentManifest>,
}

fn step_manifest(
    step: &Step,
    graph: &ExecutionGraph,
    inherited_durable: bool,
    rate_limit_budget_ms: u64,
    state: &mut DirectManifestBuildState,
    collections: &mut DirectGraphManifestCollections,
    agent_catalog: Option<&AgentCatalog>,
) -> Result<DirectStepManifest, DirectManifestError> {
    let mut nested_graphs = Vec::new();
    match step {
        Step::Finish(step) => {
            let value = step
                .input_mapping
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            collections.mappings.push(DirectMappingManifest {
                id: state.allocate_mapping_id(),
                step_id: step.id.clone(),
                step_type: "Finish".to_string(),
                purpose: "finish.inputMapping".to_string(),
                value,
            });
        }
        Step::Conditional(step) => {
            collections.conditions.push(DirectConditionManifest {
                id: state.allocate_condition_id(),
                owner_id: step.id.clone(),
                owner_type: "Conditional".to_string(),
                purpose: "conditional.condition".to_string(),
                value: canonical_json(&step.condition)?,
            });
        }
        Step::Split(step) => {
            let value = step
                .config
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            collections.splits.push(DirectSplitManifest {
                id: state.allocate_split_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Split".to_string(),
                purpose: "split.config".to_string(),
                durable: inherited_durable && step.durable.unwrap_or(true),
                value,
                input_schema: canonical_json(&step.input_schema)?,
                output_schema: canonical_json(&step.output_schema)?,
            });
            nested_graphs.push(DirectNestedGraphManifest {
                role: "split.subgraph".to_string(),
                graph: Box::new(graph_manifest(
                    &step.subgraph,
                    inherited_durable,
                    Some(rate_limit_budget_ms),
                    state,
                    agent_catalog,
                )?),
            });
        }
        Step::Switch(step) => {
            let value = step
                .config
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            collections.switches.push(DirectSwitchManifest {
                id: state.allocate_switch_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Switch".to_string(),
                purpose: "switch.config".to_string(),
                value,
            });
        }
        Step::EmbedWorkflow(step) => {
            let value = step
                .input_mapping
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            collections.mappings.push(DirectMappingManifest {
                id: state.allocate_mapping_id(),
                step_id: step.id.clone(),
                step_type: "EmbedWorkflow".to_string(),
                purpose: "embedWorkflow.inputMapping".to_string(),
                value,
            });
        }
        Step::While(step) => {
            let value = step
                .config
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            collections.whiles.push(DirectWhileManifest {
                id: state.allocate_while_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "While".to_string(),
                purpose: "while.config".to_string(),
                value,
                condition: canonical_json(&step.condition)?,
            });
            nested_graphs.push(DirectNestedGraphManifest {
                role: "while.subgraph".to_string(),
                graph: Box::new(graph_manifest(
                    &step.subgraph,
                    inherited_durable,
                    Some(rate_limit_budget_ms),
                    state,
                    agent_catalog,
                )?),
            });
        }
        Step::Filter(step) => {
            collections.filters.push(DirectFilterManifest {
                id: state.allocate_filter_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Filter".to_string(),
                purpose: "filter.config".to_string(),
                value: canonical_json(&step.config)?,
            });
        }
        Step::GroupBy(step) => {
            collections.group_bys.push(DirectGroupByManifest {
                id: state.allocate_group_by_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "GroupBy".to_string(),
                purpose: "groupBy.config".to_string(),
                value: canonical_json(&step.config)?,
            });
        }
        Step::Delay(step) => {
            collections.delays.push(DirectDelayManifest {
                id: state.allocate_delay_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Delay".to_string(),
                purpose: "delay.config".to_string(),
                durable: inherited_durable && step.durable.unwrap_or(true),
                duration_ms: canonical_json(&step.duration_ms)?,
            });
        }
        Step::Log(step) => {
            collections.logs.push(DirectLogManifest {
                id: state.allocate_log_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Log".to_string(),
                purpose: "log.config".to_string(),
                value: canonical_json(step)?,
            });
        }
        Step::Error(step) => {
            collections.errors.push(DirectErrorManifest {
                id: state.allocate_error_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Error".to_string(),
                purpose: "error.config".to_string(),
                value: canonical_json(step)?,
            });
        }
        Step::Agent(step) => {
            let agent_id = canonicalize_direct_agent_id(&step.agent_id);
            let input_mapping = step
                .input_mapping
                .as_ref()
                .map(canonical_json)
                .transpose()?
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            let input_mapping_id = state.allocate_mapping_id();
            collections.mappings.push(DirectMappingManifest {
                id: input_mapping_id,
                step_id: step.id.clone(),
                step_type: "Agent".to_string(),
                purpose: "agent.inputMapping".to_string(),
                value: input_mapping,
            });
            collections.agents.push(DirectAgentManifest {
                id: state.allocate_agent_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "Agent".to_string(),
                purpose: "agent.config".to_string(),
                agent_id: agent_id.clone(),
                capability_id: step.capability_id.clone(),
                connection_id: step.connection_id.clone(),
                connection_ref: connection_ref_json(step.connection_ref.as_ref())?,
                durable: inherited_durable && step.durable.unwrap_or(true),
                rate_limited: agent_capability_rate_limited(
                    agent_catalog,
                    &agent_id,
                    &step.capability_id,
                ),
                is_workflow_agent: agent_capability_workflow_agent(
                    agent_catalog,
                    &agent_id,
                    &step.capability_id,
                ),
                child_run: agent_capability_child_run(
                    agent_catalog,
                    &agent_id,
                    &step.capability_id,
                ),
                suspends: agent_catalog.is_some_and(|catalog| {
                    catalog.capability_suspends(&agent_id, &step.capability_id)
                }),
                operation_scoped: agent_catalog.is_some_and(|catalog| {
                    catalog.is_operation_scoped(&agent_id, &step.capability_id)
                }),
                input_mapping_id,
                required_inputs: required_agent_inputs(
                    agent_catalog,
                    &agent_id,
                    &step.capability_id,
                ),
                max_retries: step.max_retries,
                retry_delay: step.retry_delay,
                // A workflow-owned budget, never a capability input hint.
                timeout: step.timeout,
                timeout_step_id: None,
            });
        }
        Step::AiAgent(step) => {
            // Single-shot AiAgent: lower as an invoke of the `ai-tools`
            // `chat-completion` capability with a synthesized input mapping that
            // builds the completion request from the AiAgent config.
            // Keys are snake_case to match the `chat-completion` capability
            // input fields (ChatCompletionInput deserializes snake_case).
            let mut mapping = serde_json::Map::new();
            if let Some(config) = step.config.as_ref() {
                mapping.insert(
                    "system_prompt".to_string(),
                    canonical_json(&config.system_prompt)?,
                );
                mapping.insert(
                    "user_prompt".to_string(),
                    canonical_json(&config.user_prompt)?,
                );
                if let Some(output_schema) = &config.output_schema {
                    // Convert the DSL flat-map schema to JSON Schema, matching the
                    // generated loop, so the provider's structured-output params
                    // line up.
                    let json_schema =
                        runtara_dsl::schema_convert::dsl_schema_to_json_schema(output_schema);
                    mapping.insert(
                        "output_schema".to_string(),
                        serde_json::json!({ "valueType": "immediate", "value": json_schema }),
                    );
                }
                if let Some(model) = &config.model {
                    mapping.insert("model".to_string(), canonical_json(model)?);
                }
                if let Some(temperature) = &config.temperature {
                    mapping.insert("temperature".to_string(), canonical_json(temperature)?);
                }
                if let Some(max_tokens) = &config.max_tokens {
                    mapping.insert("max_tokens".to_string(), canonical_json(max_tokens)?);
                }
                // Per-attempt brain-turn timeout. Injected only when configured;
                // when absent, the `ai-tools` chat capability defaults it to
                // DEFAULT_STEP_TIMEOUT_MS (so the LLM call is never bounded by
                // the proxy's 30s no-timeout floor). The `timeout_ms` key feeds
                // both `chat-completion` (single shot) and `chat-turn` (loop).
                if let Some(turn_timeout) = config.turn_timeout {
                    mapping.insert(
                        "timeout_ms".to_string(),
                        serde_json::json!({ "valueType": "immediate", "value": turn_timeout }),
                    );
                }
            }
            // Tool edges (labelled, excluding next/onError/memory/mcp.*) turn this
            // into a tool-loop AiAgent driven by the `chat-turn` capability.
            // Conversation memory also forces the loop path (it manages chat
            // history). Otherwise it is a single-shot `chat-completion`.
            let has_memory = step
                .config
                .as_ref()
                .and_then(|config| config.memory.as_ref())
                .is_some();
            let tool_edges = ai_agent_tool_edges(graph, &step.id);
            let mcp_edges = ai_agent_mcp_edges(graph, &step.id);
            let has_mcp = !mcp_edges.is_empty();
            let capability_id = if tool_edges.is_empty() && !has_memory && !has_mcp {
                "chat-completion"
            } else {
                // Each tool is shown the input its target runs with
                // (`tool_schema`): the model's arguments become it.
                let mut tool_defs = tool_edges
                    .iter()
                    .map(|(label, target)| {
                        super::tool_schema::tool_definition(
                            graph,
                            label,
                            target,
                            &state.child_tool_inputs,
                            agent_catalog,
                        )
                    })
                    .collect::<Vec<_>>();
                // MCP toolsets each advertise two synthetic meta-tools, appended
                // after the Agent tools (the LLM's tool_index resolves by this
                // order, which the run plan's tool list mirrors exactly).
                for (toolset, _) in &mcp_edges {
                    tool_defs.extend(ai_agent_mcp_tool_defs(toolset));
                }
                mapping.insert(
                    "tools".to_string(),
                    serde_json::json!({ "valueType": "immediate", "value": tool_defs }),
                );
                if has_mcp {
                    let toolsets = mcp_edges
                        .iter()
                        .map(|(toolset, _)| toolset.clone())
                        .collect::<Vec<_>>();
                    mapping.insert(
                        "system_prompt_suffix".to_string(),
                        serde_json::json!({
                            "valueType": "immediate",
                            "value": ai_agent_mcp_prompt_addition(&toolsets),
                        }),
                    );
                }
                "chat-turn"
            };
            if ai_agent_is_shown(step) {
                mapping.insert(
                    "stream".to_string(),
                    serde_json::json!({ "valueType": "immediate", "value": true }),
                );
            }
            let input_mapping_id = state.allocate_mapping_id();
            collections.mappings.push(DirectMappingManifest {
                id: input_mapping_id,
                step_id: step.id.clone(),
                step_type: "AiAgent".to_string(),
                purpose: "agent.inputMapping".to_string(),
                value: serde_json::Value::Object(mapping),
            });
            collections.agents.push(DirectAgentManifest {
                id: state.allocate_agent_id(),
                step_id: step.id.clone(),
                name: step.name.clone(),
                step_type: "AiAgent".to_string(),
                purpose: "agent.config".to_string(),
                agent_id: "ai-tools".to_string(),
                capability_id: capability_id.to_string(),
                connection_id: step.connection_id.clone(),
                connection_ref: connection_ref_json(step.connection_ref.as_ref())?,
                durable: inherited_durable && step.durable.unwrap_or(true),
                rate_limited: agent_capability_rate_limited(
                    agent_catalog,
                    "ai-tools",
                    capability_id,
                ),
                is_workflow_agent: false,
                child_run: None,
                suspends: false,
                operation_scoped: false,
                input_mapping_id,
                required_inputs: required_agent_inputs(agent_catalog, "ai-tools", capability_id),
                // Retries are opt-in for AiAgent (default 0 — LLM calls
                // re-bill); the plan applies them on the single-shot path.
                max_retries: step.config.as_ref().and_then(|config| config.max_retries),
                retry_delay: step.config.as_ref().and_then(|config| config.retry_delay),
                timeout: None,
                timeout_step_id: None,
            });
            // Conversation memory: record the provider agent's load-memory and
            // save-memory entries plus a conversation-id mapping. The loop loads
            // history before the turns and saves the final history after.
            if let (true, Some(provider)) = (has_memory, ai_agent_memory_provider(graph, &step.id))
            {
                let memory = step.config.as_ref().and_then(|c| c.memory.as_ref());
                let mut conversation = serde_json::Map::new();
                if let Some(memory) = memory {
                    conversation.insert(
                        "conversation_id".to_string(),
                        canonical_json(&memory.conversation_id)?,
                    );
                }
                let conversation_mapping_id = state.allocate_mapping_id();
                collections.mappings.push(DirectMappingManifest {
                    id: conversation_mapping_id,
                    step_id: step.id.clone(),
                    step_type: "AiAgent".to_string(),
                    purpose: "memory.conversation".to_string(),
                    value: serde_json::Value::Object(conversation),
                });
                let mem_agent = canonicalize_direct_agent_id(&provider.agent_id);
                for (purpose, capability) in [
                    ("memory.load", "load-memory"),
                    ("memory.save", "save-memory"),
                ] {
                    collections.agents.push(DirectAgentManifest {
                        id: state.allocate_agent_id(),
                        step_id: step.id.clone(),
                        name: None,
                        step_type: "AiAgent".to_string(),
                        purpose: purpose.to_string(),
                        agent_id: mem_agent.clone(),
                        capability_id: capability.to_string(),
                        connection_id: provider.connection_id.clone(),
                        connection_ref: connection_ref_json(provider.connection_ref.as_ref())?,
                        durable: inherited_durable
                            && if provider.timeout.is_some() {
                                provider.durable.unwrap_or(true)
                            } else {
                                step.durable.unwrap_or(true)
                            },
                        rate_limited: false,
                        is_workflow_agent: false,
                        child_run: None,
                        // Classified like any call, so the compiler refuses an
                        // operation-scoped memory provider instead of lowering it.
                        suspends: agent_catalog.is_some_and(|catalog| {
                            catalog.capability_suspends(&mem_agent, capability)
                        }),
                        operation_scoped: agent_catalog.is_some_and(|catalog| {
                            catalog.is_operation_scoped(&mem_agent, capability)
                        }),
                        input_mapping_id: conversation_mapping_id,
                        required_inputs: Vec::new(),
                        max_retries: None,
                        retry_delay: None,
                        timeout: provider.timeout,
                        timeout_step_id: provider.timeout.map(|_| provider.id.clone()),
                    });
                }
                // Summarize-strategy compaction runs the `ai-tools`
                // summarize-memory capability before the save (the LLM
                // summarizes the oldest messages). The default sliding window
                // needs no provider. The summarize LLM call reuses the AiAgent's
                // own connection (the model is passed in the input; provider
                // routing comes from resolved connection metadata).
                let use_summarize = memory
                    .and_then(|memory| memory.compaction.as_ref())
                    .and_then(|compaction| compaction.strategy.as_ref())
                    .is_some_and(|strategy| {
                        matches!(strategy, runtara_dsl::CompactionStrategy::Summarize)
                    });
                if use_summarize {
                    // Summarize reuses the AiAgent's own provider connection —
                    // literal or resolvable ref — resolved uniformly at the
                    // invoke boundary, so it shares the conversation mapping.
                    collections.agents.push(DirectAgentManifest {
                        id: state.allocate_agent_id(),
                        step_id: step.id.clone(),
                        name: None,
                        step_type: "AiAgent".to_string(),
                        purpose: "memory.summarize".to_string(),
                        agent_id: "ai-tools".to_string(),
                        capability_id: "summarize-memory".to_string(),
                        connection_id: step.connection_id.clone(),
                        connection_ref: connection_ref_json(step.connection_ref.as_ref())?,
                        durable: inherited_durable && step.durable.unwrap_or(true),
                        rate_limited: agent_capability_rate_limited(
                            agent_catalog,
                            "ai-tools",
                            "summarize-memory",
                        ),
                        is_workflow_agent: false,
                        child_run: None,
                        suspends: false,
                        operation_scoped: false,
                        input_mapping_id: conversation_mapping_id,
                        required_inputs: Vec::new(),
                        max_retries: None,
                        retry_delay: None,
                        timeout: None,
                        timeout_step_id: None,
                    });
                }
            }
            // MCP toolsets: each `mcp.<toolset>` edge contributes two tool
            // provider entries (the `mcp` agent's mcp-tool-search /
            // mcp-tool-invoke capabilities), named after the synthetic tools so
            // the run plan can resolve each advertised tool to its provider.
            // Order matches `ai_agent_mcp_tool_defs`: search then invoke.
            for (toolset, provider) in &mcp_edges {
                for (role, capability) in
                    [("search", "mcp-tool-search"), ("invoke", "mcp-tool-invoke")]
                {
                    collections.agents.push(DirectAgentManifest {
                        id: state.allocate_agent_id(),
                        step_id: step.id.clone(),
                        name: Some(format!("{toolset}_{role}")),
                        step_type: "AiAgent".to_string(),
                        purpose: "agent.tool.mcp".to_string(),
                        agent_id: "mcp".to_string(),
                        capability_id: capability.to_string(),
                        connection_id: provider.connection_id.clone(),
                        connection_ref: connection_ref_json(provider.connection_ref.as_ref())?,
                        durable: inherited_durable
                            && if provider.timeout.is_some() {
                                provider.durable.unwrap_or(true)
                            } else {
                                step.durable.unwrap_or(true)
                            },
                        rate_limited: agent_capability_rate_limited(
                            agent_catalog,
                            "mcp",
                            capability,
                        ),
                        is_workflow_agent: false,
                        child_run: None,
                        suspends: false,
                        operation_scoped: false,
                        input_mapping_id,
                        required_inputs: Vec::new(),
                        max_retries: None,
                        retry_delay: None,
                        timeout: provider.timeout,
                        timeout_step_id: provider.timeout.map(|_| provider.id.clone()),
                    });
                }
            }
        }
        Step::WaitForSignal(step) => {
            if let Some(on_wait) = &step.on_wait {
                nested_graphs.push(DirectNestedGraphManifest {
                    role: "waitForSignal.onWait".to_string(),
                    graph: Box::new(graph_manifest(
                        on_wait,
                        inherited_durable,
                        Some(rate_limit_budget_ms),
                        state,
                        agent_catalog,
                    )?),
                });
            }
        }
        // The stdlib reads instanceIds, mode and timeoutMs from the step body.
        Step::WaitForInstances(_) => {}
        // The stdlib reads SetState values from the step body; GetState has
        // no configuration.
        Step::SetState(_) | Step::GetState(_) => {}
    }

    Ok(DirectStepManifest {
        id: step_id(step).to_string(),
        step_type: step_type_name(step).to_string(),
        name: step_name(step).map(ToOwned::to_owned),
        body: canonical_json(step)?,
        nested_graphs,
    })
}

fn edge_manifest(
    ordinal: usize,
    edge: &ExecutionPlanEdge,
    state: &mut DirectManifestBuildState,
    collections: &mut DirectGraphManifestCollections,
) -> Result<DirectEdgeManifest, DirectManifestError> {
    let condition_id = if let Some(condition) = edge.condition.as_ref() {
        let id = state.allocate_condition_id();
        collections.conditions.push(DirectConditionManifest {
            id,
            owner_id: edge.from_step.clone(),
            owner_type: "Edge".to_string(),
            purpose: "edge.condition".to_string(),
            value: canonical_json(condition)?,
        });
        Some(id)
    } else {
        None
    };

    Ok(DirectEdgeManifest {
        ordinal,
        from_step: edge.from_step.clone(),
        to_step: edge.to_step.clone(),
        label: edge.label.clone(),
        condition: edge.condition.as_ref().map(canonical_json).transpose()?,
        condition_id,
        priority: edge.priority,
    })
}

fn compare_edges(left: &DirectEdgeManifest, right: &DirectEdgeManifest) -> Ordering {
    (
        &left.from_step,
        left.label.as_deref().unwrap_or_default(),
        edge_route_rank(left),
        left.ordinal,
        &left.to_step,
    )
        .cmp(&(
            &right.from_step,
            right.label.as_deref().unwrap_or_default(),
            edge_route_rank(right),
            right.ordinal,
            &right.to_step,
        ))
}

fn edge_route_rank(edge: &DirectEdgeManifest) -> i64 {
    if edge.condition.is_some() {
        -(i64::from(edge.priority.unwrap_or(0)))
    } else {
        i64::MAX
    }
}

fn canonical_json<T: serde::Serialize>(
    value: &T,
) -> Result<serde_json::Value, DirectManifestError> {
    let value = serde_json::to_value(value).map_err(DirectManifestError::Serialize)?;
    Ok(sort_json(value))
}

fn canonicalize_direct_agent_id(agent_id: &str) -> String {
    agent_id.to_lowercase().replace('_', "-")
}

/// Canonicalize a step's resolvable `connection_ref` (a `MappingValue`) into the
/// manifest `Value` the stdlib `resolve-connection-id` evaluates against the
/// execution source. `None` for a literal / connectionless step — the manifest
/// `connection_id` literal then carries the (same-tenant) binding as before.
fn connection_ref_json(
    connection_ref: Option<&MappingValue>,
) -> Result<Option<serde_json::Value>, DirectManifestError> {
    connection_ref.map(canonical_json).transpose()
}

/// The Agent definition on the AI step's memory edge. Retain its identity,
/// budget, durability and connection together, as for synthetic MCP tools.
fn ai_agent_memory_provider<'a>(graph: &'a ExecutionGraph, step_id: &str) -> Option<&'a AgentStep> {
    let edge = graph
        .execution_plan
        .iter()
        .find(|edge| edge.from_step == step_id && edge.label.as_deref() == Some("memory"))?;
    match graph.steps.get(&edge.to_step) {
        Some(Step::Agent(agent)) => Some(agent),
        _ => None,
    }
}

/// MCP toolset labels paired with their Agent definitions. Keep the complete
/// provider so synthetic calls inherit its workflow budget and connection.
fn ai_agent_mcp_edges<'a>(
    graph: &'a ExecutionGraph,
    step_id: &str,
) -> Vec<(String, &'a AgentStep)> {
    graph
        .execution_plan
        .iter()
        .filter(|edge| edge.from_step == step_id)
        .filter_map(|edge| {
            let label = edge.label.as_deref()?;
            let toolset = label.strip_prefix("mcp.").filter(|s| !s.is_empty())?;
            match graph.steps.get(&edge.to_step) {
                Some(Step::Agent(agent)) => Some((toolset.to_string(), agent)),
                _ => None,
            }
        })
        .collect()
}

/// The two synthetic tool definitions advertised to the LLM for one MCP toolset:
/// `<toolset>_search` (discover tools) and `<toolset>_invoke` (call one).
/// Mirrors the generated `mcp_tool_def_tokens`.
fn ai_agent_mcp_tool_defs(toolset: &str) -> [serde_json::Value; 2] {
    let search = serde_json::json!({
        "name": format!("{toolset}_search"),
        "description": format!(
            "Search the `{toolset}` MCP toolset for tools matching a free-text query. \
             Use this before `{toolset}_invoke` to discover tool names and argument shapes."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Free-text description of what you need." },
                "limit": { "type": "integer", "description": "Maximum number of tools to return (default 5, max 20)." }
            },
            "required": ["query"]
        }
    });
    let invoke = serde_json::json!({
        "name": format!("{toolset}_invoke"),
        "description": format!(
            "Invoke a specific tool from the `{toolset}` MCP toolset. The `tool_name` must be \
             one returned by `{toolset}_search`; `args` must match its input schema."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "tool_name": { "type": "string", "description": "Exact tool name from the search result." },
                "args": { "type": "object", "description": "Tool arguments matching the tool's input schema." }
            },
            "required": ["tool_name", "args"]
        }
    });
    [search, invoke]
}

/// The system-prompt suffix appended when an AiAgent has MCP edges, listing the
/// toolsets and the search→invoke pattern. Mirrors the generated
/// `mcp_prompt_addition`.
fn ai_agent_mcp_prompt_addition(toolsets: &[String]) -> String {
    let names = toolsets
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\n\nExternal toolsets are available: {names}. To use one, first call \
         `<toolset>_search` with a description of what you need to find available \
         tools, then call `<toolset>_invoke` with the exact tool name and args \
         from the search result. Do not guess tool names. The search matches the \
         toolset's tools by their names and descriptions (an action, such as \
         \"list agents\"), not the data they return: to find data, search for \
         the tool that lists or reads it, then invoke that tool."
    )
}

#[cfg(test)]
mod mcp_prompt_tests {
    /// The model is told what a toolset's search finds, so it searches for a
    /// tool rather than for the data a tool returns
    /// (docs/workflow-authoring-gaps.md, 10).
    #[test]
    fn the_prompt_says_search_finds_tools_not_data() {
        let prompt = super::ai_agent_mcp_prompt_addition(&["runtara".to_string()]);
        assert!(prompt.contains("`runtara`"), "{prompt}");
        assert!(prompt.contains("not the data they return"), "{prompt}");
    }
}

/// The AiAgent's tool edges as `(label, target_step_id)` pairs: labelled
/// outgoing edges other than `next`/`onError`/`memory`/`mcp.*`.
/// Whether an AI Agent step's answer is said to the run's conversation as it
/// is written (`docs/ai-agent-streaming.md`): unless its name begins with `_`
/// (its id, when it has no name), or it answers to an output schema, which
/// is not text for a person.
fn ai_agent_is_shown(step: &runtara_dsl::AiAgentStep) -> bool {
    let named = step
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&step.id);
    !named.trim_start().starts_with('_')
        && step
            .config
            .as_ref()
            .is_none_or(|config| config.output_schema.is_none())
}

fn ai_agent_tool_edges(graph: &ExecutionGraph, step_id: &str) -> Vec<(String, String)> {
    graph
        .execution_plan
        .iter()
        .filter(|edge| edge.from_step == step_id)
        .filter_map(|edge| {
            let label = edge.label.as_deref()?;
            if label == "next"
                || label == "onError"
                || label == "memory"
                || label.starts_with("mcp.")
            {
                return None;
            }
            Some((label.to_string(), edge.to_step.clone()))
        })
        .collect()
}

pub(super) fn agent_capability_rate_limited(
    agent_catalog: Option<&AgentCatalog>,
    agent_id: &str,
    capability_id: &str,
) -> bool {
    agent_catalog
        .and_then(|catalog| catalog.capability(agent_id, capability_id))
        .map(|capability| capability.rate_limited)
        .unwrap_or(false)
}

/// True when the catalog capability is tagged `workflow-agent` — a workflow
/// published as an agent component, whose input must be wrapped in the
/// checkpoint-namespace envelope at the invoke boundary.
pub(super) fn agent_capability_workflow_agent(
    agent_catalog: Option<&AgentCatalog>,
    agent_id: &str,
    capability_id: &str,
) -> bool {
    agent_catalog
        .and_then(|catalog| catalog.capability(agent_id, capability_id))
        .map(|capability| {
            capability
                .tags
                .iter()
                .any(|tag| tag == capability_tags::WORKFLOW_AGENT)
        })
        .unwrap_or(false)
}

/// The `/v1/tasks` binding of a workflow-agent whose published version may
/// park: such a call runs the version as a child run of its own.
pub(super) fn agent_capability_child_run(
    agent_catalog: Option<&AgentCatalog>,
    agent_id: &str,
    capability_id: &str,
) -> Option<String> {
    let target = agent_catalog?
        .capability(agent_id, capability_id)?
        .workflow_run
        .as_ref()?;
    target
        .parks
        .then(|| format!("workflow:{}@{}", target.workflow_id, target.version))
}

pub(super) fn required_agent_inputs(
    agent_catalog: Option<&AgentCatalog>,
    agent_id: &str,
    capability_id: &str,
) -> Vec<DirectAgentRequiredInputManifest> {
    agent_catalog
        .and_then(|catalog| catalog.capability(agent_id, capability_id))
        .map(|capability| {
            capability
                .inputs
                .iter()
                .filter(|field| field.required && field.name != "_connection")
                .map(|field| DirectAgentRequiredInputManifest {
                    name: field.name.clone(),
                    field_type: field.type_name.clone(),
                    description: field.description.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn sort_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(sort_json).collect())
        }
        serde_json::Value::Object(values) => {
            let sorted = values
                .into_iter()
                .map(|(key, value)| (key, sort_json(value)))
                .collect::<BTreeMap<_, _>>();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        other => other,
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

pub(super) fn step_name(step: &Step) -> Option<&str> {
    match step {
        Step::Finish(step) => step.name.as_deref(),
        Step::Agent(step) => step.name.as_deref(),
        Step::Conditional(step) => step.name.as_deref(),
        Step::Split(step) => step.name.as_deref(),
        Step::Switch(step) => step.name.as_deref(),
        Step::EmbedWorkflow(step) => step.name.as_deref(),
        Step::While(step) => step.name.as_deref(),
        Step::Log(step) => step.name.as_deref(),
        Step::Error(step) => step.name.as_deref(),
        Step::Filter(step) => step.name.as_deref(),
        Step::GroupBy(step) => step.name.as_deref(),
        Step::Delay(step) => step.name.as_deref(),
        Step::WaitForSignal(step) => step.name.as_deref(),
        Step::WaitForInstances(step) => step.name.as_deref(),
        Step::SetState(step) => step.name.as_deref(),
        Step::GetState(step) => step.name.as_deref(),
        Step::AiAgent(step) => step.name.as_deref(),
    }
}

fn step_type_name(step: &Step) -> &'static str {
    match step {
        Step::Finish(_) => "Finish",
        Step::Agent(_) => "Agent",
        Step::Conditional(_) => "Conditional",
        Step::Split(_) => "Split",
        Step::Switch(_) => "Switch",
        Step::EmbedWorkflow(_) => "EmbedWorkflow",
        Step::While(_) => "While",
        Step::Log(_) => "Log",
        Step::Error(_) => "Error",
        Step::Filter(_) => "Filter",
        Step::GroupBy(_) => "GroupBy",
        Step::Delay(_) => "Delay",
        Step::WaitForSignal(_) => "WaitForSignal",
        Step::WaitForInstances(_) => "WaitForInstances",
        Step::SetState(_) => "SetState",
        Step::GetState(_) => "GetState",
        Step::AiAgent(_) => "AiAgent",
    }
}

/// A millisecond field of a raw step body or config: its canonical `...Ms`
/// key, or the deprecated name an older definition or manifest carries.
pub(super) fn duration_ms(value: &serde_json::Value, canonical: &str) -> Option<u64> {
    let legacy = match canonical {
        "timeoutMs" => "timeout",
        "retryDelayMs" => "retryDelay",
        _ => canonical,
    };
    value
        .get(canonical)
        .or_else(|| value.get(legacy))
        .and_then(serde_json::Value::as_u64)
}

/// Live deadlines need the standard clock, including inline and supplied graphs.
pub(super) fn needs_monotonic_clock(
    root: &DirectGraphManifest,
    children: &[DirectChildWorkflowGraphManifest],
) -> bool {
    let mut graphs = vec![root];
    graphs.extend(children.iter().map(|child| &child.graph));
    while let Some(graph) = graphs.pop() {
        if graph.agents.iter().any(|agent| agent.timeout.is_some())
            || graph.steps.iter().any(|step| {
                step.step_type == "EmbedWorkflow" && duration_ms(&step.body, "timeoutMs").is_some()
            })
            || graph.whiles.iter().any(|value| {
                duration_ms(&value.value, "timeoutMs").is_some_and(|timeout| timeout > 0)
            })
            || graph.splits.iter().any(|value| {
                duration_ms(&value.value, "timeoutMs").is_some_and(|timeout| timeout > 0)
            })
        {
            return true;
        }
        for step in &graph.steps {
            graphs.extend(
                step.nested_graphs
                    .iter()
                    .map(|nested| nested.graph.as_ref()),
            );
        }
    }
    false
}

/// Whether the artifact contains an Embed-owned budget, including nested definitions.
pub(super) fn has_embed_timeout(
    root: &DirectGraphManifest,
    children: &[DirectChildWorkflowGraphManifest],
) -> bool {
    let mut graphs = vec![root];
    graphs.extend(children.iter().map(|child| &child.graph));
    while let Some(graph) = graphs.pop() {
        for step in &graph.steps {
            if step.step_type == "EmbedWorkflow" && duration_ms(&step.body, "timeoutMs").is_some() {
                return true;
            }
            graphs.extend(
                step.nested_graphs
                    .iter()
                    .map(|nested| nested.graph.as_ref()),
            );
        }
    }
    false
}

/// Agent budgets across the complete definition tree, including inline loop
/// graphs and supplied child workflows. IDs are allocated manifest-wide.
pub(super) fn agent_timeouts(
    root: &DirectGraphManifest,
    children: &[DirectChildWorkflowGraphManifest],
) -> std::collections::BTreeMap<u32, u64> {
    let mut graphs = vec![root];
    graphs.extend(children.iter().map(|child| &child.graph));
    let mut budgets = std::collections::BTreeMap::new();
    while let Some(graph) = graphs.pop() {
        budgets.extend(
            graph
                .agents
                .iter()
                .filter_map(|agent| agent.timeout.map(|ms| (agent.id, ms))),
        );
        for step in &graph.steps {
            graphs.extend(
                step.nested_graphs
                    .iter()
                    .map(|nested| nested.graph.as_ref()),
            );
        }
    }
    budgets
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    /// A manifest body or config written before DSL 3.6 carries the old
    /// duration names; the canonical name wins when both are present.
    #[test]
    fn duration_ms_reads_the_canonical_or_the_deprecated_name() {
        let read = |value: serde_json::Value, key| duration_ms(&value, key);
        assert_eq!(
            read(serde_json::json!({"timeoutMs": 5}), "timeoutMs"),
            Some(5)
        );
        assert_eq!(
            read(serde_json::json!({"timeout": 5}), "timeoutMs"),
            Some(5)
        );
        assert_eq!(
            read(serde_json::json!({"retryDelay": 7}), "retryDelayMs"),
            Some(7)
        );
        assert_eq!(
            read(
                serde_json::json!({"timeoutMs": 1, "timeout": 2}),
                "timeoutMs"
            ),
            Some(1)
        );
        assert_eq!(read(serde_json::json!({}), "timeoutMs"), None);
    }

    use super::*;

    fn fixture(name: &str) -> ExecutionGraph {
        let json = match name {
            "simple" => include_str!("../../tests/fixtures/simple_passthrough.json"),
            "conditional" => include_str!("../../tests/fixtures/conditional_workflow.json"),
            "filter" => include_str!("../../tests/fixtures/filter_simple.json"),
            "switch_value" => include_str!("../../tests/fixtures/switch_value_simple.json"),
            "group_by" => include_str!("../../tests/fixtures/group_by_simple.json"),
            "delay_simple" => include_str!("../../tests/fixtures/delay_simple.json"),
            "log" => include_str!("../../tests/fixtures/log_no_context.json"),
            "error" => include_str!("../../tests/fixtures/error_direct_simple.json"),
            "edge_condition" => include_str!("../../tests/fixtures/edge_condition_priority.json"),
            "transform" => include_str!("../../tests/fixtures/transform_workflow.json"),
            "split" => include_str!("../../tests/fixtures/split_workflow.json"),
            "while_simple" => include_str!("../../tests/fixtures/while_simple.json"),
            "wait" => include_str!("../../tests/fixtures/wait_for_signal_with_callback.json"),
            "embed_workflow" => include_str!("../../tests/fixtures/embed_workflow_workflow.json"),
            other => panic!("unknown fixture {other}"),
        };
        serde_json::from_str(json).expect("fixture should parse")
    }

    #[test]
    fn manifest_checksum_is_deterministic() {
        let graph = fixture("simple");

        let first = build_direct_workflow_manifest(&graph).expect("manifest");
        let second = build_direct_workflow_manifest(&graph).expect("manifest");

        assert_eq!(first.checksum(), second.checksum());
        assert_eq!(
            first.to_canonical_json().expect("json"),
            second.to_canonical_json().expect("json")
        );
        assert_eq!(first.version, DIRECT_WORKFLOW_MANIFEST_VERSION);
        assert_eq!(first.graph.entry_point, "finish");
        assert_eq!(first.graph.rate_limit_budget_ms, graph.rate_limit_budget_ms);
    }

    #[test]
    fn nested_graphs_use_the_workflow_rate_limit_budget() {
        // `rateLimitBudgetMs` is workflow-wide: Split/While bodies and onWait
        // run with the root's budget, whatever their own graph says (an unset
        // value deserializes to the 60 000 default).
        let graph: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "split",
            "rateLimitBudgetMs": 1500,
            "steps": {
                "split": {"id": "split", "stepType": "Split",
                    "config": {"value": {"valueType": "immediate", "value": [1]}},
                    "subgraph": {"entryPoint": "loop", "rateLimitBudgetMs": 90000, "steps": {
                        "loop": {"id": "loop", "stepType": "While",
                            "condition": {"type": "value", "valueType": "immediate", "value": false},
                            "subgraph": {"entryPoint": "f", "steps": {"f": {"id": "f", "stepType": "Finish"}}}},
                        "done": {"id": "done", "stepType": "Finish"}
                    }, "executionPlan": [{"fromStep": "loop", "toStep": "done"}]}},
                "finish": {"id": "finish", "stepType": "Finish"}
            },
            "executionPlan": [{"fromStep": "split", "toStep": "finish"}]
        }))
        .expect("graph parses");
        let manifest = build_direct_workflow_manifest(&graph).expect("manifest");
        assert_eq!(manifest.graph.rate_limit_budget_ms, 1500);
        let split = manifest
            .graph
            .steps
            .iter()
            .find(|s| s.id == "split")
            .expect("split");
        let body = &split.nested_graphs[0].graph;
        assert_eq!(body.rate_limit_budget_ms, 1500);
        let while_step = body.steps.iter().find(|s| s.id == "loop").expect("while");
        assert_eq!(while_step.nested_graphs[0].graph.rate_limit_budget_ms, 1500);
    }

    #[test]
    fn manifest_assigns_finish_mapping_id() {
        let manifest = build_direct_workflow_manifest(&fixture("simple")).expect("manifest");

        assert_eq!(manifest.graph.mappings.len(), 1);
        let mapping = &manifest.graph.mappings[0];
        assert_eq!(mapping.id, 0);
        assert_eq!(mapping.step_id, "finish");
        assert_eq!(mapping.step_type, "Finish");
        assert_eq!(mapping.purpose, "finish.inputMapping");
        assert_eq!(mapping.value["result"]["valueType"], "reference");
        assert_eq!(mapping.value["result"]["value"], "data.input");
    }

    #[test]
    fn manifest_assigns_conditional_condition_id() {
        let manifest = build_direct_workflow_manifest(&fixture("conditional")).expect("manifest");

        assert_eq!(manifest.graph.conditions.len(), 1);
        let condition = &manifest.graph.conditions[0];
        assert_eq!(condition.id, 0);
        assert_eq!(condition.owner_id, "check");
        assert_eq!(condition.owner_type, "Conditional");
        assert_eq!(condition.purpose, "conditional.condition");
        assert_eq!(condition.value["type"], "operation");
        assert_eq!(condition.value["op"], "EQ");
    }

    #[test]
    fn manifest_assigns_split_id_and_nested_graph() {
        let manifest = build_direct_workflow_manifest(&fixture("split")).expect("manifest");

        assert_eq!(manifest.graph.splits.len(), 1);
        let split = &manifest.graph.splits[0];
        assert_eq!(split.id, 0);
        assert_eq!(split.step_id, "split");
        assert_eq!(split.step_type, "Split");
        assert_eq!(split.purpose, "split.config");
        assert!(split.durable);
        assert_eq!(split.value["value"]["valueType"], "reference");
        assert_eq!(split.value["value"]["value"], "data.items");
        assert_eq!(split.value["sequential"], true);
        assert_eq!(split.input_schema, serde_json::json!({}));
        assert_eq!(split.output_schema, serde_json::json!({}));

        let split_step = manifest
            .graph
            .steps
            .iter()
            .find(|step| step.id == "split")
            .expect("split step");
        assert_eq!(split_step.nested_graphs.len(), 1);
        assert_eq!(split_step.nested_graphs[0].role, "split.subgraph");
        assert_eq!(split_step.nested_graphs[0].graph.entry_point, "transform");
    }

    #[test]
    fn manifest_assigns_while_id_condition_and_nested_graph() {
        let manifest = build_direct_workflow_manifest(&fixture("while_simple")).expect("manifest");

        assert_eq!(manifest.graph.whiles.len(), 1);
        let while_step = &manifest.graph.whiles[0];
        assert_eq!(while_step.id, 0);
        assert_eq!(while_step.step_id, "loop");
        assert_eq!(while_step.name.as_deref(), Some("Counter Loop"));
        assert_eq!(while_step.step_type, "While");
        assert_eq!(while_step.purpose, "while.config");
        assert_eq!(while_step.value["maxIterations"], 10);
        assert_eq!(while_step.condition["type"], "operation");
        assert_eq!(while_step.condition["op"], "LT");

        let step = manifest
            .graph
            .steps
            .iter()
            .find(|step| step.id == "loop")
            .expect("while step");
        assert_eq!(step.nested_graphs.len(), 1);
        assert_eq!(step.nested_graphs[0].role, "while.subgraph");
        assert_eq!(step.nested_graphs[0].graph.entry_point, "increment");
    }

    #[test]
    fn manifest_assigns_filter_id() {
        let manifest = build_direct_workflow_manifest(&fixture("filter")).expect("manifest");

        assert_eq!(manifest.graph.filters.len(), 1);
        let filter = &manifest.graph.filters[0];
        assert_eq!(filter.id, 0);
        assert_eq!(filter.step_id, "filter");
        assert_eq!(filter.name.as_deref(), Some("Filter Active Items"));
        assert_eq!(filter.step_type, "Filter");
        assert_eq!(filter.purpose, "filter.config");
        assert_eq!(filter.value["condition"]["op"], "EQ");
        assert_eq!(filter.value["value"]["valueType"], "reference");
        assert_eq!(filter.value["value"]["value"], "data.items");
    }

    #[test]
    fn manifest_assigns_switch_id() {
        let manifest = build_direct_workflow_manifest(&fixture("switch_value")).expect("manifest");

        assert_eq!(manifest.graph.switches.len(), 1);
        let switch = &manifest.graph.switches[0];
        assert_eq!(switch.id, 0);
        assert_eq!(switch.step_id, "switch");
        assert_eq!(switch.name.as_deref(), Some("Classify Status"));
        assert_eq!(switch.step_type, "Switch");
        assert_eq!(switch.purpose, "switch.config");
        assert_eq!(switch.value["value"]["valueType"], "reference");
        assert_eq!(switch.value["value"]["value"], "data.status");
        assert_eq!(switch.value["cases"][0]["matchType"], "EQ");
    }

    #[test]
    fn manifest_assigns_group_by_id() {
        let manifest = build_direct_workflow_manifest(&fixture("group_by")).expect("manifest");

        assert_eq!(manifest.graph.group_bys.len(), 1);
        let group_by = &manifest.graph.group_bys[0];
        assert_eq!(group_by.id, 0);
        assert_eq!(group_by.step_id, "group");
        assert_eq!(group_by.name.as_deref(), Some("Group by Status"));
        assert_eq!(group_by.step_type, "GroupBy");
        assert_eq!(group_by.purpose, "groupBy.config");
        assert_eq!(group_by.value["key"], "status");
        assert_eq!(group_by.value["value"]["valueType"], "reference");
        assert_eq!(group_by.value["value"]["value"], "data.items");
    }

    #[test]
    fn manifest_assigns_delay_id() {
        let manifest = build_direct_workflow_manifest(&fixture("delay_simple")).expect("manifest");

        assert_eq!(manifest.graph.delays.len(), 1);
        let delay = &manifest.graph.delays[0];
        assert_eq!(delay.id, 0);
        assert_eq!(delay.step_id, "delay");
        assert_eq!(delay.name.as_deref(), Some("Wait 1 second"));
        assert_eq!(delay.step_type, "Delay");
        assert_eq!(delay.purpose, "delay.config");
        assert!(delay.durable);
        assert_eq!(delay.duration_ms["valueType"], "immediate");
        assert_eq!(delay.duration_ms["value"], 1000);
    }

    #[test]
    fn manifest_assigns_log_ids() {
        let manifest = build_direct_workflow_manifest(&fixture("log")).expect("manifest");

        assert_eq!(manifest.graph.logs.len(), 2);
        let log = &manifest.graph.logs[0];
        assert_eq!(log.id, 0);
        assert_eq!(log.step_id, "log_default_level");
        assert_eq!(log.step_type, "Log");
        assert_eq!(log.purpose, "log.config");
        assert_eq!(log.value["level"], "info");
        assert_eq!(log.value["message"], "Log with default level (info)");
    }

    #[test]
    fn manifest_assigns_error_ids() {
        let manifest = build_direct_workflow_manifest(&fixture("error")).expect("manifest");

        assert_eq!(manifest.graph.errors.len(), 1);
        let error = &manifest.graph.errors[0];
        assert_eq!(error.id, 0);
        assert_eq!(error.step_id, "fail");
        assert_eq!(error.step_type, "Error");
        assert_eq!(error.purpose, "error.config");
        assert_eq!(error.value["category"], "permanent");
        assert_eq!(error.value["code"], "DIRECT_FAILURE");
        assert_eq!(error.value["severity"], "critical");
    }

    #[test]
    fn manifest_assigns_agent_ids_and_input_mapping() {
        let manifest = build_direct_workflow_manifest(&fixture("transform")).expect("manifest");

        assert_eq!(manifest.graph.agents.len(), 1);
        let agent = &manifest.graph.agents[0];
        assert_eq!(agent.id, 0);
        assert_eq!(agent.step_id, "transform");
        assert_eq!(agent.step_type, "Agent");
        assert_eq!(agent.purpose, "agent.config");
        assert_eq!(agent.agent_id, "transform");
        assert_eq!(agent.capability_id, "map-fields");
        assert_eq!(agent.connection_id, None);
        assert!(!agent.rate_limited);
        assert_eq!(agent.input_mapping_id, 1);

        assert_eq!(manifest.graph.mappings.len(), 2);
        let mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.id == agent.input_mapping_id)
            .expect("agent input mapping");
        assert_eq!(mapping.step_id, "transform");
        assert_eq!(mapping.step_type, "Agent");
        assert_eq!(mapping.purpose, "agent.inputMapping");
        assert_eq!(mapping.value["source_data"]["valueType"], "reference");
        assert_eq!(mapping.value["source_data"]["value"], "data");
        // `mappings` is { source_path: target_field } for the map-fields capability.
        assert_eq!(
            mapping.value["mappings"]["value"]["$.input_field"],
            "output_field"
        );
    }

    #[test]
    fn manifest_serializes_agent_required_inputs_from_catalog() {
        let catalog =
            AgentCatalog::from_json(include_str!("../../tests/catalog/agent_catalog.json"))
                .expect("agent_catalog.json fixture should parse");
        let manifest = build_direct_workflow_manifest_with_agent_catalog(
            &fixture("transform"),
            Some(&catalog),
        )
        .expect("manifest");

        let required_inputs = &manifest.graph.agents[0].required_inputs;
        assert!(
            required_inputs
                .iter()
                .any(|input| input.name == "source_data")
        );
        assert!(required_inputs.iter().any(|input| input.name == "mappings"));
        assert!(
            required_inputs
                .iter()
                .all(|input| !input.field_type.is_empty())
        );
    }

    #[test]
    fn manifest_assigns_edge_condition_ids() {
        let manifest =
            build_direct_workflow_manifest(&fixture("edge_condition")).expect("manifest");

        assert_eq!(manifest.graph.conditions.len(), 2);
        assert_eq!(
            manifest
                .graph
                .conditions
                .iter()
                .map(|condition| condition.owner_type.as_str())
                .collect::<Vec<_>>(),
            vec!["Edge", "Edge"]
        );
        assert_eq!(
            manifest
                .graph
                .conditions
                .iter()
                .map(|condition| condition.purpose.as_str())
                .collect::<Vec<_>>(),
            vec!["edge.condition", "edge.condition"]
        );
        let conditioned_edges = manifest
            .graph
            .edges
            .iter()
            .filter(|edge| edge.condition_id.is_some())
            .collect::<Vec<_>>();
        assert_eq!(conditioned_edges.len(), 2);
        assert_eq!(conditioned_edges[0].condition_id, Some(1));
        assert_eq!(conditioned_edges[0].priority, Some(10));
        assert_eq!(conditioned_edges[1].condition_id, Some(0));
        assert_eq!(conditioned_edges[1].priority, Some(5));
    }

    #[test]
    fn manifest_captures_nested_wait_graph() {
        let manifest = build_direct_workflow_manifest(&fixture("wait")).expect("manifest");

        let wait = manifest
            .graph
            .steps
            .iter()
            .find(|step| step.id == "wait")
            .expect("wait step");
        assert_eq!(wait.nested_graphs.len(), 1);
        assert_eq!(wait.nested_graphs[0].role, "waitForSignal.onWait");
        assert_eq!(wait.nested_graphs[0].graph.entry_point, "log");
        assert!(
            wait.nested_graphs[0]
                .graph
                .steps
                .iter()
                .any(|step| step.step_type == "Log")
        );
    }

    #[test]
    fn manifest_captures_static_child_workflow_graphs_with_shared_mapping_ids() {
        let parent = fixture("embed_workflow");
        let child = fixture("simple");
        let manifest = build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(
            &parent,
            &[DirectManifestChildWorkflowInput {
                step_id: "call_child",
                workflow_id: "child_workflow",
                version_requested: "latest",
                version_resolved: 3,
                execution_graph: &child,
            }],
            None,
        )
        .expect("manifest");

        assert_eq!(manifest.child_workflows.len(), 1);
        let child_manifest = &manifest.child_workflows[0];
        assert_eq!(child_manifest.step_id, "call_child");
        assert_eq!(child_manifest.workflow_id, "child_workflow");
        assert_eq!(child_manifest.version_requested, "latest");
        assert_eq!(child_manifest.version_resolved, 3);
        assert_eq!(child_manifest.graph.entry_point, "finish");

        let root_embed_mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.step_id == "call_child")
            .expect("root EmbedWorkflow mapping");
        assert_eq!(root_embed_mapping.id, 0);
        assert_eq!(root_embed_mapping.step_type, "EmbedWorkflow");
        assert_eq!(root_embed_mapping.purpose, "embedWorkflow.inputMapping");
        assert_eq!(
            root_embed_mapping.value["childInput"]["value"],
            "data.input"
        );

        let root_finish_mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.step_id == "finish")
            .expect("root Finish mapping");
        assert_eq!(root_finish_mapping.id, 1);

        let child_finish_mapping = child_manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.step_id == "finish")
            .expect("child Finish mapping");
        assert_eq!(child_finish_mapping.id, 2);
        assert_eq!(child_finish_mapping.purpose, "finish.inputMapping");
        assert_eq!(child_manifest.feature_summary.total_steps, 1);
    }

    #[test]
    fn manifest_builds_deterministically_for_parseable_fixtures() {
        let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut parseable = 0usize;

        for entry in fs::read_dir(fixture_dir).expect("fixture dir") {
            let path = entry.expect("fixture entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }

            let json = fs::read_to_string(&path).expect("fixture file");
            let Ok(graph) = serde_json::from_str::<ExecutionGraph>(&json) else {
                continue;
            };
            parseable += 1;

            let first = build_direct_workflow_manifest(&graph).expect("manifest");
            let second = build_direct_workflow_manifest(&graph).expect("manifest");
            assert_eq!(first.checksum(), second.checksum(), "{path:?}");
        }

        assert!(
            parseable >= 40,
            "expected broad fixture coverage, got {parseable}"
        );
    }
    /// An AI Agent step streams its answer to the run's conversation unless
    /// its name (its id, when it has none) begins with `_`, or it answers to
    /// an output schema.
    #[test]
    fn ai_agent_streams_unless_named_with_an_underscore() {
        let step = |id: &str, name: Option<&str>, schema: bool| {
            let mut config = serde_json::json!({
                "systemPrompt": {"valueType": "immediate", "value": "sys"},
                "userPrompt": {"valueType": "immediate", "value": "go"},
            });
            if schema {
                config["outputSchema"] = serde_json::json!({"label": {"type": "string"}});
            }
            let mut step = serde_json::json!({
                "id": id, "stepType": "AiAgent", "connectionId": "conn-1", "config": config,
            });
            if let Some(name) = name {
                step["name"] = serde_json::json!(name);
            }
            step
        };
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "answer",
            "executionPlan": [
                {"fromStep": "answer", "toStep": "hidden", "label": "next"},
                {"fromStep": "hidden", "toStep": "_by_id", "label": "next"},
                {"fromStep": "_by_id", "toStep": "named", "label": "next"},
                {"fromStep": "named", "toStep": "typed", "label": "next"},
                {"fromStep": "typed", "toStep": "finish", "label": "next"},
            ],
            "steps": {
                "answer": step("answer", None, false),
                "hidden": step("hidden", Some("_classify"), false),
                "_by_id": step("_by_id", None, false),
                "named": step("named", Some("Reply to the user"), false),
                "typed": step("typed", Some("Extract"), true),
                "finish": {"id": "finish", "stepType": "Finish"},
            },
        }))
        .expect("graph parses");
        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let streams = |step_id: &str| {
            let mapping = manifest
                .graph
                .mappings
                .iter()
                .find(|mapping| {
                    mapping.step_id == step_id && mapping.purpose == "agent.inputMapping"
                })
                .expect("the step's input mapping");
            mapping
                .value
                .get("stream")
                .map(|stream| stream["value"].clone())
        };
        assert_eq!(streams("answer"), Some(serde_json::json!(true)));
        assert_eq!(streams("named"), Some(serde_json::json!(true)));
        assert_eq!(streams("hidden"), None);
        assert_eq!(streams("_by_id"), None);
        assert_eq!(streams("typed"), None);
    }

    #[test]
    fn ai_agent_manifest_threads_retry_config() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [
                {"fromStep":"ai","toStep":"finish","label":"next"}
              ],
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent","connectionId":"conn-1","config":{
                  "systemPrompt":{"valueType":"immediate","value":"sys"},
                  "userPrompt":{"valueType":"immediate","value":"go"},
                  "provider":{"valueType":"immediate","value":"openai"},
                  "maxRetries":3,
                  "retryDelay":10
                }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "ai")
            .expect("ai agent entry");
        assert_eq!(agent.capability_id, "chat-completion");
        assert_eq!(agent.max_retries, Some(3));
        assert_eq!(agent.retry_delay, Some(10));
    }

    /// Regression: the LLM-facing tool defs for an AiAgent (both workflow-step
    /// tools and the MCP search/invoke meta-tools) must not contain a bare
    /// boolean subschema (`true`/`false`). Strict tool-schema validators reject
    /// `additionalProperties: true` with "Unrecognized schema: true". A boolean
    /// in a subschema's place is a violation (a boolean that is a value, such
    /// as a `default`, is not). Built with the catalog, so the schemas derived
    /// from capability inputs are held to it too.
    #[test]
    fn ai_agent_tool_defs_emit_no_bare_boolean_subschema() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [
                {"fromStep":"ai","toStep":"finish","label":"next"},
                {"fromStep":"ai","toStep":"helper","label":"my_tool"},
                {"fromStep":"ai","toStep":"fetch","label":"fetch"},
                {"fromStep":"ai","toStep":"mcp_agent","label":"mcp.local"}
              ],
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent","connectionId":"conn-1","config":{
                  "systemPrompt":{"valueType":"immediate","value":"sys"},
                  "userPrompt":{"valueType":"immediate","value":"go"},
                  "provider":{"valueType":"immediate","value":"openai"}
                }},
                "helper": {"id":"helper","stepType":"Agent","agentId":"testkit","capabilityId":"random-double"},
                "fetch": {"id":"fetch","stepType":"Agent","agentId":"http","capabilityId":"http-request"},
                "mcp_agent": {"id":"mcp_agent","stepType":"Agent","agentId":"http","capabilityId":"http-request","connectionId":"mcp-conn"},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let catalog =
            AgentCatalog::from_json(include_str!("../../tests/catalog/agent_catalog.json"))
                .expect("test catalog parses");
        let manifest = build_direct_workflow_manifest_with_agent_catalog(&graph, Some(&catalog))
            .expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|a| a.step_id == "ai")
            .expect("ai agent entry");
        // Both a workflow-step tool and an MCP edge are present, so the
        // capability is chat-turn and the tool list mixes both kinds.
        assert_eq!(agent.capability_id, "chat-turn");
        let mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|m| m.id == agent.input_mapping_id)
            .expect("ai agent mapping");
        let tools = mapping
            .value
            .get("tools")
            .and_then(|t| t.get("value"))
            .and_then(serde_json::Value::as_array)
            .expect("tools mapping is an array");
        assert!(
            tools.len() >= 3,
            "expected 1 workflow-step tool + 2 MCP meta-tools, got {tools:?}"
        );

        let mut violations = Vec::new();
        for tool in tools {
            let mut cleaned = tool["parameters"].clone();
            crate::direct_wasm::tool_schema::without_boolean_subschemas(&mut cleaned);
            if cleaned != tool["parameters"] {
                violations.push(tool["name"].to_string());
            }
        }
        // The capability's input reached the model: the derived schema is in
        // the check, not an empty object.
        let fetch = tools
            .iter()
            .find(|tool| tool["name"] == "fetch")
            .expect("fetch tool");
        assert!(
            fetch["parameters"]["properties"]["url"].is_object(),
            "http-request's inputs are shown: {fetch}"
        );
        assert!(
            violations.is_empty(),
            "bare boolean schema subschemas in AI-agent tool defs: {violations:?}",
        );
    }

    #[test]
    fn ai_agent_manifest_preserves_dynamic_runtime_parameter_mappings() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [{"fromStep":"ai","toStep":"finish","label":"next"}],
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent","connectionId":"conn-1","config":{
                  "systemPrompt":{"valueType":"immediate","value":"sys"},
                  "userPrompt":{"valueType":"reference","value":"data.prompt"},
                  "provider":{"valueType":"reference","value":"data.provider","type":"string"},
                  "model":{"valueType":"reference","value":"data.model","type":"string"},
                  "temperature":{"valueType":"reference","value":"data.temperature","type":"number"},
                  "maxTokens":{"valueType":"reference","value":"data.maxTokens","type":"integer"}
                }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "ai")
            .expect("ai agent entry");
        let mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.id == agent.input_mapping_id)
            .expect("ai agent mapping");

        assert!(mapping.value.get("provider").is_none());
        for field in ["model", "temperature", "max_tokens"] {
            assert_eq!(mapping.value[field]["valueType"], "reference", "{field}");
        }
        assert_eq!(mapping.value["max_tokens"]["type"], "integer");
    }

    #[test]
    fn agent_connection_ref_lands_in_manifest() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "call",
              "executionPlan": [{"fromStep":"call","toStep":"finish"}],
              "inputSchema": {
                "crm": {"type":"connection","integration":"hubspot","required":true}
              },
              "steps": {
                "call": {"id":"call","stepType":"Agent","agentId":"http","capabilityId":"http-request",
                  "connectionRef":{"valueType":"reference","value":"data.crm"},
                  "inputMapping":{"url":{"valueType":"immediate","value":"https://example.test"}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "call")
            .expect("agent entry");
        // The ref rides the manifest verbatim (the stdlib resolves it against the
        // execution source at the invoke boundary); no literal id here.
        assert_eq!(agent.connection_id, None);
        let connection_ref = agent.connection_ref.as_ref().expect("connection_ref");
        assert_eq!(connection_ref["valueType"], "reference");
        assert_eq!(connection_ref["value"], "data.crm");

        // The ref is NOT injected into the input mapping — the author's own
        // mapping is untouched.
        let mapping = manifest
            .graph
            .mappings
            .iter()
            .find(|mapping| mapping.id == agent.input_mapping_id)
            .expect("input mapping");
        assert_eq!(mapping.value["url"]["value"], "https://example.test");
        assert!(mapping.value.get("_connection").is_none());
    }

    #[test]
    fn workflow_agent_capability_tag_flags_manifest_agent() {
        use runtara_dsl::agent_meta::workflow_agent_info;
        // The synthesized workflow-agent catalog entry (the same overlay the
        // server merges at compile time) carries the `workflow-agent` tag,
        // which must land on the manifest so the emitter wraps the child's
        // input in the checkpoint-namespace envelope.
        let catalog = AgentCatalog::from_agents(vec![workflow_agent_info(
            "shout-echo",
            "Shout Echo",
            "",
            &std::collections::HashMap::new(),
            &std::collections::HashMap::new(),
        )]);
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "call",
              "executionPlan": [{"fromStep":"call","toStep":"finish"}],
              "steps": {
                "call": {"id":"call","stepType":"Agent","agentId":"shout-echo","capabilityId":"run",
                  "inputMapping":{"message":{"valueType":"immediate","value":"hi"}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest_with_agent_catalog(&graph, Some(&catalog))
            .expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "call")
            .expect("agent entry");
        assert!(agent.is_workflow_agent);
        let json = serde_json::to_value(agent).expect("agent json");
        assert_eq!(json["isWorkflowAgent"], serde_json::json!(true));

        // A native target stays unflagged — and the field is skipped entirely
        // so existing manifests remain byte-identical.
        let native = build_direct_workflow_manifest(&graph).expect("manifest without catalog");
        let agent = &native.graph.agents[0];
        assert!(!agent.is_workflow_agent);
        let json = serde_json::to_value(agent).expect("agent json");
        assert!(json.get("isWorkflowAgent").is_none());
    }

    /// `workflow_agent_ids` gates which agents composition must resolve as
    /// staged workflow-agents, so it has to see a workflow-agent called from a
    /// nested graph (a Split body) and from an embedded child as well as the
    /// root, and must leave native agents out.
    #[test]
    fn workflow_agent_ids_walk_nested_graphs_and_child_workflows() {
        use runtara_dsl::agent_meta::{AgentInfo, workflow_agent_info};
        let workflow_agent = |id: &str| -> AgentInfo {
            workflow_agent_info(
                id,
                id,
                "",
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
            )
        };
        let mut native = workflow_agent("native-flow");
        for capability in &mut native.capabilities {
            capability.tags.clear();
        }
        let catalog = AgentCatalog::from_agents(vec![
            native,
            workflow_agent("split-flow"),
            workflow_agent("child-flow"),
            workflow_agent("unused-flow"),
        ]);
        let agent_step = |id: &str, agent: &str| {
            serde_json::json!({"id": id, "stepType": "Agent", "agentId": agent,
                "capabilityId": "run", "inputMapping": {}})
        };
        let parent: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "native",
            "executionPlan": [
                {"fromStep": "native", "toStep": "split"},
                {"fromStep": "split", "toStep": "call_child"},
                {"fromStep": "call_child", "toStep": "finish"}
            ],
            "steps": {
                "native": agent_step("native", "native-flow"),
                "split": {"id": "split", "stepType": "Split",
                    "config": {"value": {"valueType": "immediate", "value": [1, 2]}},
                    "subgraph": {
                        "entryPoint": "body",
                        "executionPlan": [{"fromStep": "body", "toStep": "done"}],
                        "steps": {
                            "body": agent_step("body", "split-flow"),
                            "done": {"id": "done", "stepType": "Finish"}
                        }
                    }},
                "call_child": {"id": "call_child", "stepType": "EmbedWorkflow",
                    "childWorkflowId": "child_workflow", "childVersion": "latest",
                    "inputMapping": {}},
                "finish": {"id": "finish", "stepType": "Finish"}
            }
        }))
        .expect("parent parses");
        let child: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "call",
            "executionPlan": [{"fromStep": "call", "toStep": "finish"}],
            "steps": {
                "call": agent_step("call", "child-flow"),
                "finish": {"id": "finish", "stepType": "Finish"}
            }
        }))
        .expect("child parses");

        let manifest = build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(
            &parent,
            &[DirectManifestChildWorkflowInput {
                step_id: "call_child",
                workflow_id: "child_workflow",
                version_requested: "latest",
                version_resolved: 1,
                execution_graph: &child,
            }],
            Some(&catalog),
        )
        .expect("manifest builds");

        // Neither workflow-agent sits at the root: the root graph only calls
        // the native agent.
        assert!(
            manifest
                .graph
                .agents
                .iter()
                .all(|agent| !agent.is_workflow_agent),
            "the root graph calls only the native agent"
        );
        assert_eq!(
            manifest.workflow_agent_ids(),
            ["child-flow".to_string(), "split-flow".to_string()]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
    }

    #[test]
    fn literal_connection_id_leaves_manifest_ref_unset() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "call",
              "executionPlan": [{"fromStep":"call","toStep":"finish"}],
              "steps": {
                "call": {"id":"call","stepType":"Agent","agentId":"http","capabilityId":"http-request",
                  "connectionId":"conn-123",
                  "inputMapping":{"url":{"valueType":"immediate","value":"https://x.test"}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "call")
            .expect("agent entry");
        // Back-compat: the literal id rides the manifest, no ref.
        assert_eq!(agent.connection_id.as_deref(), Some("conn-123"));
        assert!(agent.connection_ref.is_none());
    }

    #[test]
    fn ai_agent_connection_ref_lands_in_manifest() {
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [{"fromStep":"ai","toStep":"finish","label":"next"}],
              "inputSchema": {
                "llm": {"type":"connection","integration":"openai","required":true}
              },
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent",
                  "connectionRef":{"valueType":"reference","value":"data.llm"},
                  "config":{
                    "systemPrompt":{"valueType":"immediate","value":"sys"},
                    "userPrompt":{"valueType":"immediate","value":"go"},
                    "provider":{"valueType":"immediate","value":"openai"}
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let agent = manifest
            .graph
            .agents
            .iter()
            .find(|agent| agent.step_id == "ai")
            .expect("ai agent entry");
        assert_eq!(agent.connection_id, None);
        let connection_ref = agent.connection_ref.as_ref().expect("connection_ref");
        assert_eq!(connection_ref["value"], "data.llm");
    }

    #[test]
    fn memory_and_mcp_provider_connection_refs_land_in_manifest() {
        // An AiAgent whose OWN connection is a ref, plus a memory-storage
        // provider and an MCP-tool provider each bound via their own ref. All
        // three must ride the manifest so they resolve uniformly at the invoke
        // boundary — the memory/MCP agents' input is not a mapping, so this is
        // the only way their connection can be a caller-supplied / rotated ref.
        let graph: runtara_dsl::ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [
                {"fromStep":"ai","toStep":"finish","label":"next"},
                {"fromStep":"ai","toStep":"mem","label":"memory"},
                {"fromStep":"ai","toStep":"mcp1","label":"mcp.tools"}
              ],
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent",
                  "connectionRef":{"valueType":"reference","value":"data.llm"},
                  "config":{
                    "systemPrompt":{"valueType":"immediate","value":"sys"},
                    "userPrompt":{"valueType":"immediate","value":"go"},
                    "provider":{"valueType":"immediate","value":"openai"},
                    "memory":{
                      "conversationId":{"valueType":"immediate","value":"c1"},
                      "compaction":{"maxMessages":2,"strategy":"summarize"}
                    }
                  }},
                "mem": {"id":"mem","stepType":"Agent","agentId":"object_model",
                  "capabilityId":"load-memory",
                  "connectionRef":{"valueType":"reference","value":"data.memconn"}},
                "mcp1": {"id":"mcp1","stepType":"Agent","agentId":"mcp",
                  "capabilityId":"mcp-tool-search",
                  "connectionRef":{"valueType":"reference","value":"data.mcpconn"}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .expect("graph parses");

        let manifest = build_direct_workflow_manifest(&graph).expect("manifest builds");
        let ref_value = |purpose: &str| -> String {
            manifest
                .graph
                .agents
                .iter()
                .find(|a| a.purpose == purpose)
                .unwrap_or_else(|| panic!("agent with purpose {purpose}"))
                .connection_ref
                .as_ref()
                .unwrap_or_else(|| panic!("connection_ref for {purpose}"))["value"]
                .as_str()
                .expect("string")
                .to_string()
        };

        // Memory load/save resolve the memory provider's ref…
        assert_eq!(ref_value("memory.load"), "data.memconn");
        assert_eq!(ref_value("memory.save"), "data.memconn");
        // …summarize reuses the AiAgent's own provider ref…
        assert_eq!(ref_value("memory.summarize"), "data.llm");
        // …and each MCP tool provider resolves the MCP provider's ref.
        assert_eq!(ref_value("agent.tool.mcp"), "data.mcpconn");
    }

    #[test]
    fn synthetic_mcp_budget_uses_provider_definition_and_effective_durability() {
        for graph_durable in [false, true] {
            for provider_durable in [false, true] {
                let mut graph: ExecutionGraph =
                    serde_json::from_str(include_str!("../../tests/fixtures/ai_agent_mcp.json"))
                        .unwrap();
                graph.durable = Some(graph_durable);
                let Some(Step::AiAgent(ai)) = graph.steps.get_mut("ai") else {
                    panic!("AI")
                };
                ai.durable = Some(!provider_durable);
                let Some(Step::Agent(provider)) = graph.steps.get_mut("mcp_github") else {
                    panic!("provider")
                };
                provider.timeout = Some(123);
                provider.durable = Some(provider_durable);
                provider.connection_ref = Some(
                    serde_json::from_value(serde_json::json!({
                        "valueType":"reference","value":"data.providerConnection"
                    }))
                    .unwrap(),
                );
                let manifest = build_direct_workflow_manifest(&graph).unwrap();
                let synthetic = manifest
                    .graph
                    .agents
                    .iter()
                    .filter(|agent| agent.purpose == "agent.tool.mcp")
                    .collect::<Vec<_>>();
                assert_eq!(synthetic.len(), 2);
                for agent in synthetic {
                    assert_eq!(
                        agent.step_id, "ai",
                        "caller config identity must remain intact"
                    );
                    assert_eq!(agent.timeout_step_id.as_deref(), Some("mcp_github"));
                    assert_eq!(agent.timeout, Some(123));
                    assert_eq!(agent.durable, graph_durable && provider_durable);
                    assert_eq!(
                        agent.connection_ref.as_ref().unwrap()["value"],
                        "data.providerConnection"
                    );
                }
                // Optional metadata is absent for accepted untimed inputs and
                // remains readable in manifests from earlier compiler versions.
                let Some(Step::Agent(provider)) = graph.steps.get_mut("mcp_github") else {
                    unreachable!()
                };
                provider.timeout = None;
                let untimed = build_direct_workflow_manifest(&graph).unwrap();
                let bytes = untimed.to_canonical_json().unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("timeoutStepId"));
                let decoded: DirectWorkflowManifest = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(decoded, untimed);
            }
        }
    }

    #[test]
    fn memory_budget_belongs_to_storage_provider_not_summarization() {
        for graph_durable in [false, true] {
            for provider_durable in [false, true] {
                let mut graph: ExecutionGraph =
                    serde_json::from_str(include_str!("../../tests/fixtures/ai_agent_memory.json"))
                        .unwrap();
                graph.durable = Some(graph_durable);
                let Some(Step::Agent(provider)) = graph.steps.get_mut("mem") else {
                    panic!("memory")
                };
                provider.timeout = Some(400);
                provider.durable = Some(provider_durable);
                provider.connection_ref = Some(serde_json::from_value(serde_json::json!({"valueType":"reference","value":"data.memoryConnection"})).unwrap());
                let Some(Step::AiAgent(ai)) = graph.steps.get_mut("ai") else {
                    panic!("AI")
                };
                ai.durable = Some(!provider_durable);
                let config = ai.config.as_mut().unwrap();
                config.memory.as_mut().unwrap().compaction = Some(
                    serde_json::from_value(
                        serde_json::json!({"maxMessages":2,"strategy":"summarize"}),
                    )
                    .unwrap(),
                );
                let manifest = build_direct_workflow_manifest(&graph).unwrap();
                let storage = manifest
                    .graph
                    .agents
                    .iter()
                    .filter(|agent| matches!(agent.purpose.as_str(), "memory.load" | "memory.save"))
                    .collect::<Vec<_>>();
                assert_eq!(storage.len(), 2);
                for agent in storage {
                    assert_eq!(agent.step_id, "ai");
                    assert_eq!(agent.timeout_step_id.as_deref(), Some("mem"));
                    assert_eq!(agent.timeout, Some(400));
                    assert_eq!(agent.durable, graph_durable && provider_durable);
                    assert_eq!(
                        agent.connection_ref.as_ref().unwrap()["value"],
                        "data.memoryConnection"
                    );
                }
                let summarize = manifest
                    .graph
                    .agents
                    .iter()
                    .find(|agent| agent.purpose == "memory.summarize")
                    .unwrap();
                assert_eq!(summarize.agent_id, "ai-tools");
                assert_eq!(summarize.timeout, None);
                assert_eq!(summarize.timeout_step_id, None);
                assert_eq!(summarize.connection_id.as_deref(), Some("openai-conn"));
            }
        }
    }
}
