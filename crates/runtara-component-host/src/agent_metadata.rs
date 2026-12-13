// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What agents say of themselves: their `.meta.json` descriptions, read from
//! a components directory or a release's manifests, without loading any
//! agent's component. The server describes agents from these; agents
//! themselves run only on runners.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use runtara_dsl::agent_meta::{AgentInfo, canonical_agent_id};

/// What one agent's `.meta.json` says: the agent, keyed on `agent_id`, and
/// the connection types it declares.
pub(crate) fn agent_metadata(
    agent_id: &str,
    component_id: Option<&str>,
    meta_bytes: &[u8],
) -> Result<(
    AgentInfo,
    Vec<(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )>,
)> {
    let mut info: AgentInfo = serde_json::from_slice(meta_bytes)
        .with_context(|| format!("agent `{agent_id}`: failed to parse sidecar metadata"))?;
    let meta_canonical = canonical_agent_id(&info.id);
    let matches_id =
        meta_canonical == agent_id || component_id.is_some_and(|cid| meta_canonical == cid);
    if !matches_id {
        anyhow::bail!(
            "agent id mismatch: filename stem is `{agent_id}` but meta.id is `{}`",
            info.id
        );
    }
    info.id = agent_id.to_owned();
    let extensions =
        runtara_dsl::derived_connection::AgentMetaExtensions::from_meta_json(meta_bytes)
            .with_context(|| {
                format!("agent `{agent_id}`: failed to parse declared connection types")
            })?;
    let declared = extensions
        .connection_types
        .into_iter()
        .map(|declared| (agent_id.to_owned(), declared))
        .collect();
    Ok((info, declared))
}

/// A connection type declared outside runtara, as a release ships it.
#[derive(Debug, Clone)]
pub struct DeclaredTypeFile {
    pub declaration: runtara_dsl::declared_connection::DeclaredConnectionType,
    /// Its hooks' component: the digest in the store, or the file in a
    /// directory. `None` for a type without hooks.
    pub component: Option<String>,
}

/// A declaration's bytes, read as the declaration of `id`.
fn declared_type(id: &str, bytes: &[u8], component: Option<String>) -> Result<DeclaredTypeFile> {
    let declaration: runtara_dsl::declared_connection::DeclaredConnectionType =
        serde_json::from_slice(bytes)
            .with_context(|| format!("connection type `{id}`: failed to parse its declaration"))?;
    anyhow::ensure!(
        declaration.integration_id == id,
        "connection type file `{id}` declares `{}`",
        declaration.integration_id
    );
    Ok(DeclaredTypeFile {
        declaration,
        component,
    })
}

/// What a bundle's agents say of themselves, without the agents.
pub struct AgentMetadata {
    /// The connection types the bundle declares whole
    /// (`runtara_connection_<id>.meta.json`).
    pub connection_types: Vec<DeclaredTypeFile>,
    /// The agents.
    pub catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    /// The connection types they declare, each with the agent declaring it.
    pub declared_connection_types: Vec<(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )>,
}

/// Reads what the agents in `component_dir` say of themselves from their
/// `runtara_agent_*.meta.json` files alone. No component is read or loaded:
/// this is for a process that describes agents and runs none.
pub fn metadata_from_dir(component_dir: &Path) -> Result<AgentMetadata> {
    let mut agents = Vec::new();
    let mut declared_connection_types = Vec::new();
    let mut connection_types = Vec::new();
    let entries = std::fs::read_dir(component_dir)
        .with_context(|| format!("read component directory {}", component_dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        if let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".meta.json"))
            .and_then(|stem| stem.strip_prefix(runtara_artifact_store::release::CONNECTION_PREFIX))
        {
            let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            let wasm = runtara_dsl::declared_connection::wasm_file_name(id);
            let component = component_dir.join(&wasm).exists().then_some(wasm);
            connection_types.push(declared_type(id, &bytes, component)?);
            continue;
        }
        let Some(stem_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".meta.json"))
            .and_then(|stem| stem.strip_prefix("runtara_agent_"))
        else {
            continue;
        };
        let agent_id = canonical_agent_id(stem_id);
        let meta = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let (info, declared) = agent_metadata(&agent_id, None, &meta)?;
        agents.push(info);
        declared_connection_types.extend(declared);
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    declared_connection_types.sort_by(|a, b| a.0.cmp(&b.0));
    connection_types.sort_by(|a, b| {
        a.declaration
            .integration_id
            .cmp(&b.declaration.integration_id)
    });
    Ok(AgentMetadata {
        catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(agents)),
        declared_connection_types,
        connection_types,
    })
}

/// Reads what the agents in `index` say of themselves from their manifests in
/// `store` alone. Neither the `.wasm` blobs nor Wasmtime are touched: this is
/// for a server, which runs no agent itself: agents run on runners.
pub async fn metadata_from_release(
    store: &dyn runtara_artifact_store::ArtifactStore,
    index: &runtara_artifact_store::release::ReleaseIndex,
) -> Result<AgentMetadata> {
    let mut agents = Vec::with_capacity(index.agents.len());
    let mut declared_connection_types = Vec::new();
    for entry in &index.agents {
        let manifest = store
            .get_manifest(&entry.manifest)
            .await
            .with_context(|| {
                format!(
                    "read manifest for agent `{}` of release {}",
                    entry.id, index.release
                )
            })?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "agent `{}` of release {}: no manifest at {}",
                    entry.id,
                    index.release,
                    entry.manifest
                )
            })?;
        anyhow::ensure!(
            manifest.content == entry.content,
            "agent `{}` of release {}: manifest names {} but release pinned {}",
            entry.id,
            index.release,
            manifest.content,
            entry.content
        );
        let agent_id = canonical_agent_id(&entry.id);
        let (info, declared) = agent_metadata(&agent_id, None, manifest.metadata_bytes())?;
        agents.push(info);
        declared_connection_types.extend(declared);
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    declared_connection_types.sort_by(|a, b| a.0.cmp(&b.0));
    let mut connection_types = Vec::with_capacity(index.connection_types.len());
    for entry in &index.connection_types {
        let bytes = runtara_artifact_store::release::read_connection_declaration(store, entry)
            .await
            .with_context(|| {
                format!(
                    "read the declaration of connection type `{}` of release {}",
                    entry.id, index.release
                )
            })?;
        connection_types.push(declared_type(
            &entry.id,
            &bytes,
            entry
                .component
                .as_ref()
                .map(|digest| digest.as_str().to_owned()),
        )?);
    }
    Ok(AgentMetadata {
        catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(agents)),
        declared_connection_types,
        connection_types,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that describes agents reads what the dispatcher would have
    /// read, without a component beside any description.
    #[test]
    fn descriptions_are_read_without_their_components() {
        let dir = tempfile::tempdir().unwrap();
        let describe = |file: &str, id: &str| {
            let meta = serde_json::json!({
                "id": id,
                "name": id,
                "description": "test",
                "hasSideEffects": false,
                "supportsConnections": false,
                "integrationIds": [],
                "capabilities": [],
            });
            std::fs::write(dir.path().join(file), meta.to_string()).unwrap();
        };
        // A file is named in snake case and its agent in either.
        describe("runtara_agent_postgres.meta.json", "postgres");
        describe("runtara_agent_crypto.meta.json", "crypto");
        std::fs::write(dir.path().join("runtara_workflow_stdlib.wasm"), b"").unwrap();
        std::fs::write(dir.path().join("notes.json"), b"{}").unwrap();

        let described = metadata_from_dir(dir.path()).unwrap();
        let ids: Vec<&str> = described
            .catalog
            .agents()
            .iter()
            .map(|agent| agent.id.as_str())
            .collect();
        assert_eq!(ids, ["crypto", "postgres"]);
        assert!(described.declared_connection_types.is_empty());

        // A connection type declared whole, with and without its hooks.
        std::fs::write(
            dir.path().join("runtara_connection_acme_crm.meta.json"),
            serde_json::json!({"integrationId": "acme_crm", "displayName": "Acme"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("runtara_connection_books.meta.json"),
            serde_json::json!({"integrationId": "books", "displayName": "Books"}).to_string(),
        )
        .unwrap();
        std::fs::write(dir.path().join("runtara_connection_books.wasm"), b"").unwrap();
        let described = metadata_from_dir(dir.path()).unwrap();
        let types: Vec<(&str, Option<&str>)> = described
            .connection_types
            .iter()
            .map(|t| {
                (
                    t.declaration.integration_id.as_str(),
                    t.component.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            types,
            [
                ("acme_crm", None),
                ("books", Some("runtara_connection_books.wasm"))
            ]
        );
        std::fs::write(
            dir.path().join("runtara_connection_other.meta.json"),
            serde_json::json!({"integrationId": "acme_crm", "displayName": "Acme"}).to_string(),
        )
        .unwrap();
        assert!(
            metadata_from_dir(dir.path()).is_err(),
            "a file declares its own type"
        );
        std::fs::remove_file(dir.path().join("runtara_connection_other.meta.json")).unwrap();

        // A description that names another agent than its file is refused, as
        // it is when the agent is loaded.
        describe("runtara_agent_http.meta.json", "crypto");
        let error = metadata_from_dir(dir.path()).err().unwrap().to_string();
        assert!(error.contains("agent id mismatch"), "{error}");
    }
}
