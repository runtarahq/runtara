// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow placed on the test runner, its API answered by the test's own
//! runtime. Needs the probe component (`scripts/build-agent-components.sh`)
//! and `cargo build -p runtara-run`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtara_component_host::InvokeExit;
use runtara_component_host::api_launches::StandaloneControl;
use runtara_component_host::runtime_host::{CallWithNoRun, RuntimeHost};
use runtara_test_runner::TestRunner;
use serde_json::{Value, json};

fn probe() -> Vec<u8> {
    let path = std::env::var_os("RUNTARA_WORKFLOW_API_PROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release/runtara_workflow_api_probe.wasm")
        });
    std::fs::read(&path).unwrap_or_else(|_| panic!("missing {}", path.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_runs_on_the_runner_under_the_tests_runtime() {
    let runner = TestRunner::start().await;
    let artifact = runner.put(&probe()).await;
    let host = Arc::new(CallWithNoRun::for_ephemeral(
        None,
        StandaloneControl::Denied,
    ));
    let runtime: Arc<dyn RuntimeHost> = host.clone();
    let input = json!({"data": {"mode": "complete", "from": "hosted"}, "variables": {}});
    let result = runner
        .run(
            &artifact,
            "tenant-test",
            "instance-1",
            serde_json::to_vec(&input).unwrap(),
            runtime,
            Duration::from_secs(60),
        )
        .await;
    let InvokeExit::Completed(output) = result.exit else {
        panic!("the run did not complete: {:?}", result.exit);
    };
    let output: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(output["instanceId"], "instance-1");
    assert_eq!(output["tenantId"], "tenant-test");
    assert_eq!(output["echo"]["from"], "hosted");
}
