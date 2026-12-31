// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The repository's conventions, checked against its files.

use std::fs;

use repo_checks::{
    LICENCE, files_with_extension, header_problem, keys_not_inherited, repo_root, toml_string,
};

fn read_workspace(relative: &str) -> String {
    let compiler_root = repo_root();
    let workspace_root = compiler_root
        .parent()
        .expect("compiler/ lives directly under the repository root");
    let path = workspace_root.join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn every_rust_source_file_has_the_header() {
    let root = repo_root();
    let files = files_with_extension(&root, "rs").unwrap();
    assert!(
        !files.is_empty(),
        "no Rust files found under {}",
        root.display()
    );
    let problems: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let problem = header_problem(&fs::read_to_string(path).unwrap())?;
            let shown = path.strip_prefix(&root).unwrap().display();
            Some(format!("{shown}: {problem}"))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_crate_inherits_its_package_settings() {
    let root = repo_root();
    let crates = root.join("crates");
    let problems: Vec<String> = files_with_extension(&crates, "toml")
        .unwrap()
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "Cargo.toml"))
        .filter_map(|path| {
            let missing = keys_not_inherited(&fs::read_to_string(path).unwrap());
            let shown = path.strip_prefix(&root).unwrap().display();
            (!missing.is_empty())
                .then(|| format!("{shown}: not inherited from the workspace: {missing:?}"))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_workspace_is_edition_2024_under_the_licence() {
    let manifest = read_workspace("Cargo.toml");
    assert_eq!(toml_string(&manifest, "edition"), Some("2024"));
    assert_eq!(toml_string(&manifest, "license"), Some(LICENCE));
}

#[test]
fn the_toolchain_is_pinned_and_has_the_wasm_target() {
    let toolchain = read_workspace("rust-toolchain.toml");
    let channel = toml_string(&toolchain, "channel").expect("a pinned channel");
    let parts: Vec<&str> = channel.split('.').collect();
    assert!(
        parts.len() == 3 && parts.iter().all(|p| p.parse::<u32>().is_ok()),
        "the channel must be an exact release, not `{channel}`"
    );
    assert!(toolchain.contains("\"wasm32-unknown-unknown\""));

    let manifest = read_workspace("Cargo.toml");
    let msrv = toml_string(&manifest, "rust-version").expect("a rust-version");
    assert!(
        channel == msrv || channel.starts_with(&format!("{msrv}.")),
        "rust-version {msrv} does not match the toolchain channel {channel}"
    );
}
