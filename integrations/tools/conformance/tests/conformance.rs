// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Every connection type declared here does what it was proven to do.
//!
//! When a type moved out of runtara, its declaration was proven to give the
//! compiled type's seal policies (whose fingerprints stored secrets are held
//! to), base URL, headers, token request, OAuth endpoints, named endpoints,
//! allow-list, rate limit, webhook check and form, for each of its samples
//! (runtara's `connection_conformance` example). What the compiled type did
//! is kept beside the declaration (`conformance.json`); this test registers
//! every declaration with runtara and holds it to that.
//!
//! A change that means to change what a type does regenerates its
//! `conformance.json` from the declaration, and says why in review.

use std::path::{Path, PathBuf};

use runtara_connections::conformance::{self, Probe};
use runtara_dsl::declared_connection::DeclaredConnectionType;
use serde_json::Value;

fn read(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn connection_dirs() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../connections");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("connection.json").exists())
        .collect();
    dirs.sort();
    dirs
}

#[test]
fn every_declaration_does_what_it_was_proven_to_do() {
    let dirs = connection_dirs();
    assert!(!dirs.is_empty(), "no connection types");
    let declarations: Vec<DeclaredConnectionType> = dirs
        .iter()
        .map(|dir| {
            serde_json::from_value(read(&dir.join("connection.json")))
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        })
        .collect();
    for declaration in &declarations {
        conformance::add_declared(declaration.clone()).unwrap_or_else(|e| panic!("{e}"));
    }
    let mut failures = Vec::new();
    for (dir, declaration) in dirs.iter().zip(&declarations) {
        let samples = read(&dir.join("samples.json"));
        let params = samples["samples"].as_array().cloned().unwrap_or_default();
        let probes: Vec<Probe> =
            serde_json::from_value(samples["probes"].clone()).unwrap_or_default();
        let expected = read(&dir.join("conformance.json"));
        let actual = conformance::describe(&declaration.integration_id, &params, &probes);
        let differences = conformance::differences(&expected, &actual);
        if !differences.is_empty() {
            failures.push(format!(
                "{}:\n  {}",
                declaration.integration_id,
                differences.join("\n  ")
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A connection the compiled type could use (its sample has a base URL and
/// policies) is one a user could save: the declaration takes it at save too.
#[test]
fn what_was_sent_somewhere_can_be_saved() {
    let mut refused = Vec::new();
    for dir in connection_dirs() {
        let declaration: DeclaredConnectionType =
            serde_json::from_value(read(&dir.join("connection.json"))).unwrap();
        conformance::add_declared(declaration.clone()).unwrap_or_else(|e| panic!("{e}"));
        let declared = runtara_connections::declared::find(&declaration.integration_id).unwrap();
        let samples = read(&dir.join("samples.json"));
        let proven = read(&dir.join("conformance.json"));
        for (params, described) in samples["samples"]
            .as_array()
            .unwrap()
            .iter()
            .zip(proven["samples"].as_array().unwrap())
        {
            // A text field holding something else is no connection a user
            // could have saved.
            let malformed = declaration.fields.iter().any(|field| {
                field.type_name == "String"
                    && params.get(&field.name).is_some_and(|value| {
                        !value.is_null() && !value.is_string() && !value.is_object()
                    })
            });
            // Nor is one the compiled type could not use (no destination, or
            // no policy for its secrets).
            if described["baseUrl"].is_null() || described["policies"].is_null() || malformed {
                continue;
            }
            if let Err(error) = declared.validate_parameters(params) {
                refused.push(format!("{} {params}: {error}", declaration.integration_id));
            }
        }
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

#[test]
fn every_declaration_with_hooks_has_a_hook_crate_and_none_without() {
    for dir in connection_dirs() {
        let declaration = read(&dir.join("connection.json"));
        let hooked = declaration["hooks"].is_object();
        assert_eq!(
            hooked,
            dir.join("hook/Cargo.toml").exists(),
            "{}",
            dir.display()
        );
    }
}
