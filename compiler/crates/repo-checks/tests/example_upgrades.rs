// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The upgrade-scenarios demo in `examples/upgrade-scenarios` builds and verifies every case.

use std::process::Command;

use repo_checks::repo_root;

fn cargo(args: &[&str]) -> std::process::Output {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    Command::new(cargo)
        .current_dir(repo_root().join("examples/upgrade-scenarios"))
        .args(args)
        .output()
        .expect("run cargo")
}

#[test]
fn the_upgrade_scenarios_demo_compiles_and_verifies_every_case() {
    let built = cargo(&[
        "build",
        "--locked",
        "-p",
        "upgrade-runtime-module",
        "--target",
        "wasm32-unknown-unknown",
        "--profile",
        "wasm-release",
    ]);
    assert!(
        built.status.success(),
        "upgrade-runtime-module did not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = cargo(&[
        "run",
        "--locked",
        "-q",
        "-p",
        "upgrade-scenarios-host",
        "--",
        "target/wasm32-unknown-unknown/wasm-release/upgrade_runtime_module.wasm",
    ]);
    let output = String::from_utf8_lossy(&ran.stdout);
    assert!(
        ran.status.success(),
        "upgrade-scenarios-host failed:\n{output}\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(
        output.contains("12 upgrade scenario(s) verified — ok"),
        "{output}"
    );
}
