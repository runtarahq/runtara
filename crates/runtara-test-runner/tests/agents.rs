// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Agents' capabilities, each called as the server tests one: compiled into
//! a workflow of one step and run on the test runner, in a `runtara-run`
//! process, the agent's component composed into the workflow. Needs the
//! components (`scripts/build-agent-components.sh`; `RUNTARA_AGENT_COMPONENTS_DIR`
//! names another build) and `cargo build -p runtara-run`.
//!
//! Each agent's capability fixtures (`crates/agents/runtara-agent-<x>/fixtures/
//! <capability>.json`, `{"input": …, "expect": {"success", "output_contains"?,
//! "output_equals"?}}`) run here too.

use std::fs;
use std::path::{Path, PathBuf};

use runtara_test_runner::TestRunner;
use runtara_test_runner::capability::{Call, Tested};
use serde::Deserialize;
use serde_json::Value;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace")
}

/// The components: each agent's `.wasm` and `.meta.json`, and the workflow
/// runtime a call is compiled with.
fn components() -> PathBuf {
    let dir = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target/wasm32-wasip2/release"));
    assert!(
        dir.join("runtara_agent_utils.meta.json").exists(),
        "missing the components in {}: scripts/build-agent-components.sh",
        dir.display()
    );
    dir
}

async fn call(runner: &TestRunner, call: Call) -> Tested {
    runner
        .test_capability(&components(), "tenant-test", call)
        .await
}

#[derive(Debug, Deserialize)]
struct Fixture {
    input: Value,
    expect: Expect,
}

#[derive(Debug, Deserialize)]
struct Expect {
    success: bool,
    #[serde(default)]
    output_contains: Option<Value>,
    #[serde(default)]
    output_equals: Option<Value>,
}

/// The agent a crate's component is: the `id` of its `.meta.json`.
fn agent_id_for_crate(crate_dir_name: &str, components: &Path) -> Option<String> {
    let suffix = crate_dir_name.strip_prefix("runtara-agent-")?;
    let meta = components.join(format!(
        "runtara_agent_{}.meta.json",
        suffix.replace('-', "_")
    ));
    let parsed: Value = serde_json::from_str(&fs::read_to_string(meta).ok()?).ok()?;
    parsed.get("id")?.as_str().map(str::to_owned)
}

/// Every fixture: its agent, capability, file and content.
fn fixtures(components: &Path) -> Vec<(String, String, PathBuf, Fixture)> {
    let mut found = Vec::new();
    let agents = workspace_root().join("crates/agents");
    for entry in fs::read_dir(&agents).expect("crates/agents").flatten() {
        let crate_name = entry.file_name().to_string_lossy().to_string();
        let dir = entry.path().join("fixtures");
        if !dir.is_dir() {
            continue;
        }
        let Some(agent) = agent_id_for_crate(&crate_name, components) else {
            continue;
        };
        for file in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let capability = path.file_stem().unwrap().to_string_lossy().to_string();
            let fixture: Fixture = serde_json::from_str(&fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|e| panic!("parse fixture {}: {e}", path.display()));
            found.push((agent.clone(), capability, path, fixture));
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capability_fixtures_hold_on_the_runner() {
    let components = components();
    let fixtures = fixtures(&components);
    assert!(
        !fixtures.is_empty(),
        "no fixtures under crates/agents/runtara-agent-*/fixtures/"
    );
    let runner = TestRunner::start().await;
    for (agent, capability, path, fixture) in fixtures {
        let tested = call(&runner, Call::new(&agent, &capability, fixture.input)).await;
        let output = match tested {
            Tested::Returned(output) => {
                assert!(
                    fixture.expect.success,
                    "fixture {} expected a failure, got {output}",
                    path.display()
                );
                output
            }
            Tested::Failed { code, message } => {
                assert!(
                    !fixture.expect.success,
                    "fixture {} failed: {code}: {message}",
                    path.display()
                );
                continue;
            }
        };
        if let Some(equals) = &fixture.expect.output_equals {
            assert_eq!(&output, equals, "fixture {}", path.display());
        }
        if let Some(Value::Object(want)) = &fixture.expect.output_contains {
            for (key, value) in want {
                assert_eq!(
                    output.get(key),
                    Some(value),
                    "fixture {} key {key} in {output}",
                    path.display()
                );
            }
        }
    }
}
