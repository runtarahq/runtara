// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hermetic compiler coverage of SetState / GetState: the published/local
//! mode each compile picks, and the `runtara:workflow/state` import only where
//! a step publishes.
use crate::direct_wasm::manifest::DirectStateMode;
use serde_json::{Value, json};

fn schema() -> Value {
    json!({"stage": {"type": "string"}, "count": {"type": "integer"}})
}

/// `set -> get -> finish`, durable unless told otherwise.
fn state_graph(durable: bool) -> Value {
    json!({
        "entryPoint": "set",
        "durable": durable,
        "stateSchema": schema(),
        "steps": {
            "set": {"id": "set", "stepType": "SetState", "values": {
                "stage": {"valueType": "immediate", "value": "approval"},
                "count": {"valueType": "reference", "value": "data.count"}
            }},
            "get": {"id": "get", "stepType": "GetState"},
            "finish": {"id": "finish", "stepType": "Finish", "inputMapping": {
                "stage": {"valueType": "reference", "value": "steps.get.outputs.stage"}
            }}
        },
        "executionPlan": [
            {"fromStep": "set", "toStep": "get"},
            {"fromStep": "get", "toStep": "finish"}
        ]
    })
}

fn embedding_parent() -> Value {
    json!({
        "entryPoint": "embed",
        "steps": {
            "embed": {"id": "embed", "stepType": "EmbedWorkflow",
                "childWorkflowId": "child", "childVersion": "latest"},
            "finish": {"id": "finish", "stepType": "Finish"}
        },
        "executionPlan": [{"fromStep": "embed", "toStep": "finish"}]
    })
}

#[test]
fn configure_run_state_publishes_only_the_durable_root() {
    let child_graph: runtara_dsl::ExecutionGraph =
        serde_json::from_value(state_graph(true)).unwrap();
    let parent: runtara_dsl::ExecutionGraph = serde_json::from_value(embedding_parent()).unwrap();
    let mut manifest =
        crate::direct_wasm::manifest::build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(
            &parent,
            &[crate::direct_wasm::manifest::DirectManifestChildWorkflowInput {
                step_id: "embed",
                workflow_id: "child",
                version_requested: "latest",
                version_resolved: 1,
                execution_graph: &child_graph,
            }],
            None,
        )
        .unwrap();
    manifest.configure_run_state(true, true);
    assert_eq!(manifest.graph.state_mode, DirectStateMode::Published);
    assert_eq!(
        manifest.child_workflows[0].graph.state_mode,
        DirectStateMode::Local { checkpoint: true }
    );
    // The child's schema rides its own graph for the stdlib.
    let child_schema = manifest.child_workflows[0]
        .graph
        .state_schema
        .as_ref()
        .expect("the child declares state");
    assert_eq!(child_schema["count"]["type"], json!("integer"));
    assert!(manifest.graph.state_schema.is_none());
    assert!(!manifest.publishes_state());

    manifest.configure_run_state(false, false);
    assert_eq!(
        manifest.graph.state_mode,
        DirectStateMode::Local { checkpoint: false }
    );
}
