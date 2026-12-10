#![allow(unused_imports)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod build_metadata;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let crate_dir = Path::new(&manifest_dir);

    // Workspace root is 2 levels up from crates/runtara-server/
    let workspace_root = crate_dir.parent().unwrap().parent().unwrap();

    // Allow CI/release packaging to stamp the binary with the artifact version
    // and commit that produced it.
    let version = resolve_build_version();
    let commit = resolve_build_commit(workspace_root);
    let build_number = resolve_build_number();
    println!("cargo:rustc-env=BUILD_VERSION={}", version);
    println!("cargo:rustc-env=BUILD_COMMIT={}", commit);
    println!("cargo:rustc-env=BUILD_NUMBER={}", build_number);
    println!("cargo:rerun-if-env-changed=BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=SMO_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=BUILD_NUMBER");
    println!("cargo:rerun-if-env-changed=GITHUB_RUN_NUMBER");
    for git_path in build_metadata::git_rerun_paths(workspace_root) {
        println!("cargo:rerun-if-changed={}", git_path.display());
    }
}

fn resolve_build_number() -> String {
    std::env::var("BUILD_NUMBER")
        .or_else(|_| std::env::var("GITHUB_RUN_NUMBER"))
        .unwrap_or_default()
}

fn resolve_build_version() -> String {
    std::env::var("BUILD_VERSION")
        .or_else(|_| std::env::var("SMO_BUILD_VERSION"))
        .unwrap_or_else(|_| std::env::var("CARGO_PKG_VERSION").unwrap())
}

fn resolve_build_commit(workspace_root: &Path) -> String {
    std::env::var("BUILD_COMMIT")
        .ok()
        .and_then(clean_build_value)
        .or_else(|| std::env::var("GITHUB_SHA").ok().and_then(clean_build_value))
        .map(|commit| short_commit(&commit))
        .or_else(|| {
            git_output(workspace_root, &["rev-parse", "--short=12", "HEAD"])
                .and_then(clean_build_value)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn clean_build_value(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(12).collect()
}

fn git_output(workspace_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(workspace_root)
        .output()
        .ok()?;
    if output.status.success() {
        String::from_utf8(output.stdout).ok()
    } else {
        None
    }
}
