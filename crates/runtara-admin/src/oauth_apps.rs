// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Platform OAuth app administration and connection-type metadata registration.

use std::path::Path;

pub use runtara_connections::NewOAuthApp;
pub use runtara_connections::oauth_apps::{check_app, entered, put, remove};

/// Prefix of standalone connection-type sidecar metadata files in a release
/// components directory (`runtara_connection_<id>.meta.json`).
const CONNECTION_PREFIX: &str = "runtara_connection_";

/// Prefix of agent sidecar metadata files in a release components directory
/// (`runtara_agent_<id>.meta.json`).
const AGENT_PREFIX: &str = "runtara_agent_";

/// Registers vendor-declared and agent-derived connection types from a release
/// components directory's `.meta.json` files without loading any WASM
/// component or linking Wasmtime.
///
/// Required before [`check_app`] or [`put`] when registering a platform OAuth
/// app for a connection type declared outside the built-in registry.
pub fn register_connection_types_from_dir(component_dir: &Path) -> Result<usize, String> {
    let entries = std::fs::read_dir(component_dir).map_err(|error| {
        format!(
            "read component directory {}: {error}",
            component_dir.display()
        )
    })?;
    let mut derived = Vec::new();
    let mut declared = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| {
                format!(
                    "read component directory {}: {error}",
                    component_dir.display()
                )
            })?
            .path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(".meta.json") else {
            continue;
        };
        if let Some(id) = stem.strip_prefix(CONNECTION_PREFIX) {
            let bytes = std::fs::read(&path)
                .map_err(|error| format!("read {}: {error}", path.display()))?;
            let declaration: runtara_dsl::declared_connection::DeclaredConnectionType =
                serde_json::from_slice(&bytes).map_err(|error| {
                    format!("connection type `{id}`: failed to parse its declaration: {error}")
                })?;
            if declaration.integration_id != id {
                return Err(format!(
                    "connection type file `{id}` declares `{}`",
                    declaration.integration_id
                ));
            }
            let wasm = runtara_dsl::declared_connection::wasm_file_name(id);
            let component = component_dir.join(&wasm).exists().then_some(wasm);
            declared.push(runtara_connections::declared::Registration {
                declaration,
                component,
            });
            continue;
        }
        if let Some(stem_id) = stem.strip_prefix(AGENT_PREFIX) {
            let agent_id = runtara_dsl::agent_meta::canonical_agent_id(stem_id);
            let bytes = std::fs::read(&path)
                .map_err(|error| format!("read {}: {error}", path.display()))?;
            let extensions =
                runtara_dsl::derived_connection::AgentMetaExtensions::from_meta_json(&bytes)
                    .map_err(|error| {
                        format!(
                            "agent `{agent_id}`: failed to parse declared connection types: {error}"
                        )
                    })?;
            for item in extensions.connection_types {
                derived.push((agent_id.clone(), item));
            }
        }
    }
    derived.sort_by(|a, b| a.0.cmp(&b.0));
    declared.sort_by(|a, b| {
        a.declaration
            .integration_id
            .cmp(&b.declaration.integration_id)
    });
    runtara_connections::derived::register(derived)?;
    runtara_connections::declared::register(declared)
}
