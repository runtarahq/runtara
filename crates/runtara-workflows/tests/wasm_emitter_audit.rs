// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native WASM emitter regression reproductions and controls.
//! Ignored cases assert the desired contract, not the observed defect.
#![cfg(feature = "compiler")]

use runtara_dsl::{ExecutionGraph, agent_meta::AgentCatalog};
use runtara_workflow_stdlib::direct_json::DirectJsonManifest;
use runtara_workflows::{
    direct_wasm::{
        DirectManifestChildWorkflowInput, analyze_direct_wasm_support,
        build_direct_workflow_manifest,
        build_direct_workflow_manifest_with_child_workflows_and_agent_catalog,
    },
    validation::validate_workflow,
};
use serde_json::{Value, json};

fn graph(value: Value) -> ExecutionGraph {
    serde_json::from_value(value).expect("audit fixture parses")
}

fn immediate(value: Value) -> Value {
    json!({"valueType": "immediate", "value": value})
}

fn finish(id: &str) -> Value {
    json!({"id": id, "stepType": "Finish", "inputMapping": {"ok": immediate(json!(true))}})
}

fn loop_step(id: &str, body: Value) -> Value {
    json!({"id": id, "stepType": "While", "condition": {
        "type": "operation", "op": "EQ", "arguments": [immediate(json!(1)), immediate(json!(1))]
    }, "config": {"maxIterations": 1}, "subgraph": body})
}

fn wait_body(id: &str, timeout: u64) -> Value {
    json!({"entryPoint": id, "steps": {
        id: {"id": id, "stepType": "WaitForSignal", "timeoutMs": immediate(json!(timeout))},
        "done": finish("done")
    }, "executionPlan": [{"fromStep": id, "toStep": "done"}]})
}

fn wait_registry(second_id: &str, embedded: bool) -> DirectJsonManifest {
    let a = wait_body("wait", 100);
    let b = wait_body(second_id, 200);
    let step = |id: &str, body| {
        if embedded {
            json!({"id": id, "stepType": "EmbedWorkflow", "childWorkflowId": id, "childVersion": "1"})
        } else {
            loop_step(id, body)
        }
    };
    let root = graph(json!({"entryPoint": "a", "steps": {
        "a": step("a", a.clone()), "b": step("b", b.clone()), "finish": finish("finish")
    }, "executionPlan": [{"fromStep": "a", "toStep": "b"}, {"fromStep": "b", "toStep": "finish"}]}));
    let child_a = graph(a);
    let child_b = graph(b);
    let manifest = if embedded {
        let children = [
            DirectManifestChildWorkflowInput {
                step_id: "a",
                workflow_id: "a",
                version_requested: "1",
                version_resolved: 1,
                execution_graph: &child_a,
            },
            DirectManifestChildWorkflowInput {
                step_id: "b",
                workflow_id: "b",
                version_requested: "1",
                version_resolved: 1,
                execution_graph: &child_b,
            },
        ];
        build_direct_workflow_manifest_with_child_workflows_and_agent_catalog(
            &root, &children, None,
        )
    } else {
        assert!(
            validate_workflow(&root, &AgentCatalog::default())
                .errors
                .is_empty()
        );
        assert!(analyze_direct_wasm_support(&root).supported);
        build_direct_workflow_manifest(&root)
    }
    .expect("manifest builds");
    DirectJsonManifest::parse(&manifest.to_canonical_json().unwrap())
        .expect("runtime manifest parses")
}

fn assert_wait_configuration(second_id: &str, embedded: bool) {
    let runtime = wait_registry(second_id, embedded);
    let source = |scope: &str| {
        serde_json::to_vec(&json!({"variables": {
            "_scope_id": format!("sc_{scope}_0"), "_loop_indices": [0],
            "_manifest_graph_path": [[if embedded {"embedWorkflow"} else {"while.subgraph"}, scope]],
            "_cache_key_prefix": if embedded {format!("audit::{scope}")} else {String::new()}
        }}))
        .unwrap()
    };
    assert_eq!(
        runtime.wait_timeout_ms("wait", &source("a")).unwrap(),
        Some(100)
    );
    assert_eq!(
        runtime.wait_timeout_ms(second_id, &source("b")).unwrap(),
        Some(200),
        "AUDIT-04: the second scope must use its own timeout"
    );
}

#[test]
fn audit_04_distinct_loop_step_ids_keep_their_configuration() {
    assert_wait_configuration("wait_b", false);
}

#[test]
fn audit_04_duplicate_loop_step_ids_keep_their_configuration() {
    assert_wait_configuration("wait", false);
}

#[test]
fn audit_04_distinct_child_step_ids_keep_their_configuration() {
    assert_wait_configuration("wait_b", true);
}

#[test]
fn audit_04_duplicate_child_step_ids_keep_their_configuration() {
    assert_wait_configuration("wait", true);
}
