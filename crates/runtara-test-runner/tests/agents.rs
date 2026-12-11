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

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtara_test_runner::TestRunner;
use runtara_test_runner::capability::{Call, Tested};
use serde::Deserialize;
use serde_json::{Value, json};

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
        dir.join("runtara_agent_crypto.meta.json").exists(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crypto_hashes_on_the_runner() {
    let runner = TestRunner::start().await;
    let output = call(
        &runner,
        Call::new("crypto", "hash", json!({"data": "hello"})),
    )
    .await
    .output();
    assert_eq!(
        output["hash"],
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(output["algorithm"], "sha256");
    assert_eq!(output["format"], "hex");
}

/// SQS capabilities need a live AWS connection; without one, a wired
/// capability still deserializes its realistic input (the KMS and attribute
/// maps among it) and fails on the missing connection, not on its input.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqs_takes_its_input_and_fails_on_the_missing_connection() {
    let runner = TestRunner::start().await;
    for (capability, input) in [
        (
            "queue-send-message",
            json!({"queue_url": "https://sqs.us-east-1.amazonaws.com/123456789012/q", "message_body": "hello"}),
        ),
        (
            "queue-create-queue",
            json!({"queue_name": "orders.fifo", "kms_master_key_id": "alias/my-key", "attributes": {"VisibilityTimeout": "30"}, "fifo_queue": true}),
        ),
    ] {
        let (code, message) = call(&runner, Call::new("sqs", capability, input))
            .await
            .failure();
        assert!(
            code.contains("SQS_MISSING_CONNECTION") || message.contains("SQS_MISSING_CONNECTION"),
            "{capability}: {code}: {message}"
        );
    }
}

/// The compression agent does its real work inside its component: no host
/// handler, no network.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compression_round_trips_a_zip() {
    let runner = TestRunner::start().await;
    let created = call(
        &runner,
        Call::new(
            "compression",
            "create-archive",
            json!({
                "files": [
                    { "file": { "content": STANDARD.encode("hello"), "filename": "a.txt" } },
                    { "file": { "content": STANDARD.encode("x,y"), "filename": "b.csv" } }
                ],
                "format": "zip",
                "compression_level": 6
            }),
        ),
    )
    .await
    .output();
    let archive = created["content"]
        .as_str()
        .unwrap_or_else(|| panic!("no archive content in {created}"))
        .to_owned();
    let raw = STANDARD.decode(&archive).expect("archive is base64");
    assert_eq!(&raw[..4], b"PK\x03\x04", "not a zip archive");

    let listed = call(
        &runner,
        Call::new(
            "compression",
            "list-archive",
            json!({ "archive": { "content": archive } }),
        ),
    )
    .await
    .output();
    assert_eq!(listed["total_count"], 2);

    let extracted = call(
        &runner,
        Call::new(
            "compression",
            "extract-file",
            json!({ "archive": { "content": archive }, "file_path": "b.csv" }),
        ),
    )
    .await
    .output();
    let content = extracted["content"]
        .as_str()
        .unwrap_or_else(|| panic!("no extracted content in {extracted}"));
    assert_eq!(STANDARD.decode(content).unwrap(), b"x,y");
}

/// The xlsx agent parses a workbook inside its component.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn xlsx_parses_a_workbook() {
    let runner = TestRunner::start().await;
    // One sheet "Orders": a header row and two data rows.
    let workbook = include_str!("fixtures/orders_xlsx.b64").trim();
    let sheets = call(
        &runner,
        Call::new("xlsx", "get-sheets", json!({ "data": workbook })),
    )
    .await
    .output();
    assert_eq!(sheets[0]["name"], "Orders");
    assert_eq!(sheets[0]["rows"], 3);

    let parsed = call(
        &runner,
        Call::new(
            "xlsx",
            "from-xlsx",
            json!({ "data": workbook, "has_headers": true }),
        ),
    )
    .await
    .output();
    assert_eq!(parsed[0]["sku"], "ABC-1");
    assert_eq!(parsed[0]["qty"], 4);
    assert_eq!(parsed[1]["sku"], "XYZ-9");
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
