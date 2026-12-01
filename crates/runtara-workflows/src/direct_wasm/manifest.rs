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

use std::collections::BTreeMap;
use std::fmt;

use runtara_dsl::ExecutionGraph;
use runtara_dsl::agent_meta::{AgentCatalog, capability_tags};
use sha2::{Digest, Sha256};

use crate::graph_identity::identity_message;
use crate::workflow_features::WorkflowFeatureSummary;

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

#[cfg(test)]
mod mcp_prompt_tests {}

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
}
