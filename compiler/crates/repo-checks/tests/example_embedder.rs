// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The example embedder in `examples/embedder` builds and runs.
//!
//! It is a project of its own, outside the workspace: a runtime module with the embedder's
//! plug, and a host that compiles a workflow against it and runs it. This builds both as an
//! embedder would and runs the host, which checks its own results.

use std::process::Command;

use repo_checks::repo_root;

fn cargo(args: &[&str]) -> std::process::Output {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    Command::new(cargo)
        .current_dir(repo_root().join("examples/embedder"))
        .args(args)
        .output()
        .expect("run cargo")
}

#[test]
fn the_example_embedder_compiles_and_runs_a_workflow_with_its_own_plug() {
    let built = cargo(&[
        "build",
        "--locked",
        "-p",
        "embedder-runtime-module",
        "--target",
        "wasm32-unknown-unknown",
        "--profile",
        "wasm-release",
    ]);
    assert!(
        built.status.success(),
        "the example's runtime module did not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = cargo(&[
        "run",
        "--locked",
        "-q",
        "-p",
        "embedder-host",
        "--",
        "target/wasm32-unknown-unknown/wasm-release/embedder_runtime_module.wasm",
    ]);
    let output = String::from_utf8_lossy(&ran.stdout);
    assert!(
        ran.status.success(),
        "the example's host failed:\n{output}\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(output.trim_end().ends_with("ok"), "{output}");
    // Its plug's imports are its own, and so are its effects'.
    for import in [
        "events.emit",
        "store.get",
        "store.put",
        "shop.price",
        "core.log",
    ] {
        assert!(output.contains(&format!("imports {import}")), "{output}");
    }
}
