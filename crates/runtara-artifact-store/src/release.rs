// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A release of platform components in the store: its agents
//! (`runtara_agent_*.wasm` with their `.meta.json`) and shared workflow
//! components (the stdlib, the api component, the run shim), each one record
//! of content and metadata, listed by an index pinned by digest.
//!
//! - `agents/<id>/<record>.json` and `components/<name>/<record>.json`: a
//!   [`Manifest`] of the `.wasm`'s digest and the `.meta.json`'s exact bytes.
//!   `<record>` is the digest of the pair, so a key never changes meaning.
//! - `agents/index/<release>.json`: a manifest whose content is the
//!   [`ReleaseIndex`] document.

use std::path::Path;

use crate::{ArtifactError, ArtifactStore, Digest, Manifest, validate_manifest_key};

/// One component of a release: its id, the key of its record and the digest
/// of its content, which the record must name.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseEntry {
    /// An agent's canonical (kebab) id, or a shared component's file stem.
    pub id: String,
    pub manifest: String,
    pub content: Digest,
}

/// What a release holds.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseIndex {
    pub release: String,
    /// Sorted by id.
    pub agents: Vec<ReleaseEntry>,
    /// Sorted by id.
    pub components: Vec<ReleaseEntry>,
    /// Connection types declared outside runtara
    /// (`runtara_connection_<id>.meta.json`, with the `.wasm` of their hooks
    /// if they have any). Sorted by id. Left out of an index that holds none,
    /// so such an index's digest is what it was before there were any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connection_types: Vec<ConnectionTypeEntry>,
    /// Platform guest tools shipped beside the components
    /// (`runtara-compile-guest.wasm`, `runtara-validate-placed.wasm`). Sorted
    /// by name. Left out of an index that holds none, so such an index's
    /// digest is unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolEntry>,
}

/// One platform guest tool of a release: a WASI command placed on a runner
/// (`runtara-compile-guest.wasm`, `runtara-validate-placed.wasm`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolEntry {
    /// File name of the tool (e.g. `runtara-compile-guest.wasm`).
    pub name: String,
    /// The digest of the tool's `.wasm` bytes.
    pub content: Digest,
}

/// One connection type of a release: its declaration's bytes, and the
/// component its hooks are in.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTypeEntry {
    /// The connection type's id (its `integration_id`).
    pub id: String,
    /// The digest of `runtara_connection_<id>.meta.json`.
    pub declaration: Digest,
    /// The digest of `runtara_connection_<id>.wasm`, if it ships one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<Digest>,
}

impl ReleaseIndex {
    /// The digest of the index document: the content its manifest names,
    /// which identifies exactly what the release holds.
    pub fn digest(&self) -> Digest {
        Digest::of(&serde_json::to_vec(self).expect("a release index serializes"))
    }
}

/// A component read back from the store: its bytes and its metadata's exact
/// bytes.
#[derive(Clone, Debug)]
pub struct ReleasedComponent {
    pub id: String,
    pub wasm: Vec<u8>,
    pub manifest: Manifest,
}

const AGENT_PREFIX: &str = "runtara_agent_";

/// The file stem of a connection type's declaration and component.
pub const CONNECTION_PREFIX: &str = "runtara_connection_";

/// Platform guest tools shipped beside components in a release bundle
/// (WASI commands placed on runners; they carry no `.meta.json`).
pub const PLATFORM_TOOLS: &[&str] = &["runtara-compile-guest.wasm", "runtara-validate-placed.wasm"];

/// The key of a release's index.
pub fn index_key(release: &str) -> Result<String, ArtifactError> {
    let key = format!("agents/index/{release}.json");
    validate_manifest_key(&key)?;
    Ok(key)
}

fn release_error(message: impl Into<String>) -> ArtifactError {
    ArtifactError::Release(message.into())
}

/// Store every component in `dir` as `release`, and record its index. An
/// agent without its `.meta.json` is refused; a `.wasm` that is neither an
/// agent nor has a `.meta.json` is not a component and is skipped.
pub async fn publish_dir(
    store: &dyn ArtifactStore,
    dir: &Path,
    release: &str,
) -> Result<ReleaseIndex, ArtifactError> {
    let index_key = index_key(release)?;
    let mut files = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        files.push(entry.path());
    }
    files.sort();

    let mut agents = Vec::new();
    let mut components = Vec::new();
    for path in &files {
        if path.extension().and_then(|s| s.to_str()) != Some("wasm") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // A connection type's hooks: published with its declaration, below.
        if stem.starts_with(CONNECTION_PREFIX) {
            continue;
        }
        // Platform guest tools: published in `tools` below.
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| PLATFORM_TOOLS.contains(&name))
        {
            continue;
        }
        let agent = stem
            .strip_prefix(AGENT_PREFIX)
            .map(|id| id.replace('_', "-"));
        let meta_path = path.with_extension("meta.json");
        let meta = match tokio::fs::read(&meta_path).await {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && agent.is_none() => {
                continue;
            }
            Err(error) => {
                return Err(release_error(format!(
                    "{}: no metadata at {}: {error}",
                    path.display(),
                    meta_path.display()
                )));
            }
        };
        let content = store.put(&tokio::fs::read(path).await?).await?;
        let manifest = Manifest::new(content.clone(), &meta).map_err(|error| {
            release_error(format!(
                "{}: metadata is not JSON: {error}",
                meta_path.display()
            ))
        })?;
        let mut record = content.as_str().as_bytes().to_vec();
        record.push(b'\n');
        record.extend_from_slice(&meta);
        let record = Digest::of(&record);
        let (id, kind, list) = match agent {
            Some(id) => (id, "agents", &mut agents),
            None => (stem.to_owned(), "components", &mut components),
        };
        let key = format!("{kind}/{id}/{record}.json");
        store.put_manifest(&key, &manifest).await?;
        list.push(ReleaseEntry {
            id,
            manifest: key,
            content,
        });
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    components.sort_by(|a, b| a.id.cmp(&b.id));

    // Connection types: each declaration, and the component of its hooks.
    let mut connection_types = Vec::new();
    for path in &files {
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".meta.json"))
            .and_then(|stem| stem.strip_prefix(CONNECTION_PREFIX))
        else {
            continue;
        };
        let declaration = store.put(&tokio::fs::read(path).await?).await?;
        let wasm = dir.join(format!("{CONNECTION_PREFIX}{id}.wasm"));
        let component = match tokio::fs::read(&wasm).await {
            Ok(bytes) => Some(store.put(&bytes).await?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        connection_types.push(ConnectionTypeEntry {
            id: id.to_owned(),
            declaration,
            component,
        });
    }
    for path in &files {
        let Some(stem) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".wasm"))
            .and_then(|stem| stem.strip_prefix(CONNECTION_PREFIX))
        else {
            continue;
        };
        if !connection_types.iter().any(|entry| entry.id == stem) {
            return Err(release_error(format!(
                "{}: a connection type's component without its declaration",
                path.display()
            )));
        }
    }
    connection_types.sort_by(|a, b| a.id.cmp(&b.id));

    // Platform guest tools shipped beside the components (no `.meta.json`).
    let mut tools = Vec::new();
    for path in &files {
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| PLATFORM_TOOLS.contains(name))
        else {
            continue;
        };
        let content = store.put(&tokio::fs::read(path).await?).await?;
        tools.push(ToolEntry {
            name: name.to_owned(),
            content,
        });
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    let index = ReleaseIndex {
        release: release.to_owned(),
        agents,
        components,
        connection_types,
        tools,
    };
    let document = serde_json::to_vec(&index).expect("a release index serializes");
    let content = store.put(&document).await?;
    let metadata = serde_json::to_vec(&serde_json::json!({ "release": release }))
        .expect("release metadata serializes");
    let manifest = Manifest::new(content, &metadata).expect("release metadata is JSON");
    store.put_manifest(&index_key, &manifest).await?;
    Ok(index)
}

/// The index of `release`, or `None` when the store holds no such release.
pub async fn load(
    store: &dyn ArtifactStore,
    release: &str,
) -> Result<Option<ReleaseIndex>, ArtifactError> {
    let Some(manifest) = store.get_manifest(&index_key(release)?).await? else {
        return Ok(None);
    };
    let document = read_verified(store, &manifest.content).await?;
    let index: ReleaseIndex = serde_json::from_slice(&document)
        .map_err(|error| release_error(format!("release {release}: malformed index: {error}")))?;
    if index.release != release {
        return Err(release_error(format!(
            "release {release}: index names release {}",
            index.release
        )));
    }
    Ok(Some(index))
}

/// Read one component of a release: its record must name the content the
/// index pinned, and the content must be the bytes of that digest.
pub async fn read(
    store: &dyn ArtifactStore,
    entry: &ReleaseEntry,
) -> Result<ReleasedComponent, ArtifactError> {
    let manifest = store
        .get_manifest(&entry.manifest)
        .await?
        .ok_or_else(|| release_error(format!("{}: no record at {}", entry.id, entry.manifest)))?;
    if manifest.content != entry.content {
        return Err(release_error(format!(
            "{}: record names {} but the release pinned {}",
            entry.id, manifest.content, entry.content
        )));
    }
    let wasm = read_verified(store, &manifest.content).await?;
    Ok(ReleasedComponent {
        id: entry.id.clone(),
        wasm,
        manifest,
    })
}

/// Write the release's components into `dir` under the file names they were
/// published from (`runtara_agent_<id>.wasm` and `.meta.json`, and each shared
/// component's), for readers that compose from files. Every component is read
/// and verified against the index first; the directory is assembled beside
/// `dir` and renamed into place, so `dir` holds the whole release or is
/// absent. A `dir` that already exists is kept: name it by the index digest.
pub async fn materialize(
    store: &dyn ArtifactStore,
    index: &ReleaseIndex,
    dir: &Path,
) -> Result<(), ArtifactError> {
    if tokio::fs::try_exists(dir).await? {
        return Ok(());
    }
    let parent = dir
        .parent()
        .ok_or_else(|| release_error(format!("{} has no parent", dir.display())))?;
    tokio::fs::create_dir_all(parent).await?;
    let staging = parent.join(format!(".release-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&staging).await?;
    let written = async {
        let agents = index.agents.iter().map(|entry| {
            let stem = format!("{AGENT_PREFIX}{}", entry.id.replace('-', "_"));
            (entry, stem)
        });
        let components = index
            .components
            .iter()
            .map(|entry| (entry, entry.id.clone()));
        for (entry, stem) in agents.chain(components) {
            let component = read(store, entry).await?;
            tokio::fs::write(staging.join(format!("{stem}.wasm")), &component.wasm).await?;
            tokio::fs::write(
                staging.join(format!("{stem}.meta.json")),
                component.manifest.metadata_bytes(),
            )
            .await?;
        }
        for entry in &index.connection_types {
            let stem = format!("{CONNECTION_PREFIX}{}", entry.id);
            tokio::fs::write(
                staging.join(format!("{stem}.meta.json")),
                read_verified(store, &entry.declaration).await?,
            )
            .await?;
            if let Some(component) = &entry.component {
                tokio::fs::write(
                    staging.join(format!("{stem}.wasm")),
                    read_verified(store, component).await?,
                )
                .await?;
            }
        }
        match tokio::fs::rename(&staging, dir).await {
            // Another writer put the same release there first.
            Err(_) if tokio::fs::try_exists(dir).await.unwrap_or(false) => {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                Ok(())
            }
            other => other.map_err(ArtifactError::from),
        }
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
    }
    written
}

/// A connection type's declaration, read back and checked against the
/// index.
pub async fn read_connection_declaration(
    store: &dyn ArtifactStore,
    entry: &ConnectionTypeEntry,
) -> Result<Vec<u8>, ArtifactError> {
    read_verified(store, &entry.declaration).await
}

/// The bytes of `digest`, checked against it.
async fn read_verified(
    store: &dyn ArtifactStore,
    digest: &Digest,
) -> Result<Vec<u8>, ArtifactError> {
    let bytes = store
        .get(digest)
        .await?
        .ok_or_else(|| release_error(format!("content {digest} is not stored")))?;
    if Digest::of(&bytes) != *digest {
        return Err(release_error(format!(
            "content {digest} does not match its digest"
        )));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FilesystemArtifactStore;

    fn bundle(dir: &Path) {
        std::fs::write(dir.join("runtara_agent_azure_blob.wasm"), b"azure").unwrap();
        std::fs::write(
            dir.join("runtara_agent_azure_blob.meta.json"),
            b"{\n  \"id\": \"azure-blob\"\n}",
        )
        .unwrap();
        std::fs::write(dir.join("runtara_agent_http.wasm"), b"http").unwrap();
        std::fs::write(
            dir.join("runtara_agent_http.meta.json"),
            b"{\"id\":\"http\"}",
        )
        .unwrap();
        std::fs::write(dir.join("runtara_workflow_stdlib.wasm"), b"stdlib").unwrap();
        std::fs::write(
            dir.join("runtara_workflow_stdlib.meta.json"),
            b"{\"kind\":\"shared\"}",
        )
        .unwrap();
        std::fs::write(dir.join("scratch.wasm"), b"not a component").unwrap();
    }

    #[tokio::test]
    async fn a_release_is_published_and_read_back_whole() {
        let bundle_dir = tempfile::tempdir().unwrap();
        bundle(bundle_dir.path());
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());

        let published = publish_dir(&store, bundle_dir.path(), "9.0.1")
            .await
            .unwrap();
        let ids =
            |entries: &[ReleaseEntry]| entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&published.agents), ["azure-blob", "http"]);
        assert_eq!(ids(&published.components), ["runtara_workflow_stdlib"]);

        let loaded = load(&store, "9.0.1").await.unwrap().unwrap();
        assert_eq!(loaded, published);
        let azure = read(&store, &loaded.agents[0]).await.unwrap();
        assert_eq!(azure.wasm, b"azure");
        assert_eq!(
            azure.manifest.metadata_bytes(),
            b"{\n  \"id\": \"azure-blob\"\n}",
            "metadata keeps the bytes it was built with"
        );
        assert_eq!(load(&store, "9.0.2").await.unwrap(), None);

        // Republishing the same bundle writes the same records.
        assert_eq!(
            publish_dir(&store, bundle_dir.path(), "9.0.1")
                .await
                .unwrap(),
            published
        );
        let stored = store
            .get_manifest(&index_key("9.0.1").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.content, published.digest());

        // Materialized, the release is the bundle's components, byte for byte.
        let view_dir = tempfile::tempdir().unwrap();
        let view = view_dir.path().join(published.digest().as_str());
        materialize(&store, &published, &view).await.unwrap();
        for name in [
            "runtara_agent_azure_blob.wasm",
            "runtara_agent_azure_blob.meta.json",
            "runtara_agent_http.wasm",
            "runtara_agent_http.meta.json",
            "runtara_workflow_stdlib.wasm",
            "runtara_workflow_stdlib.meta.json",
        ] {
            assert_eq!(
                std::fs::read(view.join(name)).unwrap(),
                std::fs::read(bundle_dir.path().join(name)).unwrap(),
                "{name}"
            );
        }
        assert!(!view.join("scratch.wasm").exists());
        let left: Vec<_> = std::fs::read_dir(view_dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no staging left behind: {left:?}");
    }

    #[tokio::test]
    async fn connection_types_are_published_with_their_hooks() {
        let bundle_dir = tempfile::tempdir().unwrap();
        bundle(bundle_dir.path());
        let dir = bundle_dir.path();
        std::fs::write(
            dir.join("runtara_connection_acme_crm.meta.json"),
            b"{\"integrationId\":\"acme_crm\"}",
        )
        .unwrap();
        std::fs::write(
            dir.join("runtara_connection_books.meta.json"),
            b"{\"integrationId\":\"books\"}",
        )
        .unwrap();
        std::fs::write(dir.join("runtara_connection_books.wasm"), b"hooks").unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());

        let published = publish_dir(&store, dir, "9.0.1").await.unwrap();
        let ids =
            |entries: &[ReleaseEntry]| entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(
            ids(&published.components),
            ["runtara_workflow_stdlib"],
            "hooks are no shared component"
        );
        let types: Vec<(&str, bool)> = published
            .connection_types
            .iter()
            .map(|t| (t.id.as_str(), t.component.is_some()))
            .collect();
        assert_eq!(types, [("acme_crm", false), ("books", true)]);
        assert_eq!(
            read_connection_declaration(&store, &published.connection_types[1])
                .await
                .unwrap(),
            b"{\"integrationId\":\"books\"}"
        );
        assert_eq!(load(&store, "9.0.1").await.unwrap().unwrap(), published);

        let view_dir = tempfile::tempdir().unwrap();
        let view = view_dir.path().join(published.digest().as_str());
        materialize(&store, &published, &view).await.unwrap();
        assert_eq!(
            std::fs::read(view.join("runtara_connection_books.wasm")).unwrap(),
            b"hooks"
        );
        assert!(view.join("runtara_connection_acme_crm.meta.json").exists());
        assert!(!view.join("runtara_connection_acme_crm.wasm").exists());

        // A component without its declaration is no connection type.
        std::fs::write(dir.join("runtara_connection_stray.wasm"), b"x").unwrap();
        assert!(publish_dir(&store, dir, "9.0.2").await.is_err());
    }

    #[test]
    fn an_index_without_connection_types_reads_as_before() {
        let index = ReleaseIndex {
            release: "1".into(),
            agents: Vec::new(),
            components: Vec::new(),
            connection_types: Vec::new(),
            tools: Vec::new(),
        };
        let text = serde_json::to_string(&index).unwrap();
        assert!(!text.contains("connectionTypes"), "{text}");
        assert!(!text.contains("tools"), "{text}");
        let old: ReleaseIndex =
            serde_json::from_str(r#"{"release":"1","agents":[],"components":[]}"#).unwrap();
        assert_eq!(old, index);
    }

    #[tokio::test]
    async fn an_agent_without_metadata_is_refused() {
        let bundle_dir = tempfile::tempdir().unwrap();
        std::fs::write(bundle_dir.path().join("runtara_agent_http.wasm"), b"http").unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());
        assert!(publish_dir(&store, bundle_dir.path(), "1").await.is_err());
        assert_eq!(
            load(&store, "1").await.unwrap(),
            None,
            "no index for a refused release"
        );
    }

    #[tokio::test]
    async fn a_record_that_does_not_match_its_pin_is_refused() {
        let bundle_dir = tempfile::tempdir().unwrap();
        bundle(bundle_dir.path());
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());
        let index = publish_dir(&store, bundle_dir.path(), "1").await.unwrap();
        let mut pinned = index.agents[1].clone();
        pinned.content = Digest::of(b"something else");
        assert!(read(&store, &pinned).await.is_err());

        // Bytes changed under their address: refused on read.
        let blob = store_dir
            .path()
            .join("blobs/sha256")
            .join(index.agents[1].content.as_str());
        std::fs::write(blob, b"tampered").unwrap();
        assert!(read(&store, &index.agents[1]).await.is_err());
    }

    #[tokio::test]
    async fn platform_tools_are_published_in_release_index() {
        let bundle_dir = tempfile::tempdir().unwrap();
        bundle(bundle_dir.path());
        std::fs::write(
            bundle_dir.path().join("runtara-compile-guest.wasm"),
            b"\0asm compile",
        )
        .unwrap();
        std::fs::write(
            bundle_dir.path().join("runtara-validate-placed.wasm"),
            b"\0asm validate",
        )
        .unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());

        let published = publish_dir(&store, bundle_dir.path(), "9.0.1")
            .await
            .unwrap();
        let tool_names: Vec<&str> = published.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            tool_names,
            ["runtara-compile-guest.wasm", "runtara-validate-placed.wasm"]
        );
        assert_eq!(
            published.tools[0].content,
            Digest::of(b"\0asm compile"),
            "compile guest digest pinned"
        );
        assert_eq!(
            published.tools[1].content,
            Digest::of(b"\0asm validate"),
            "validate guest digest pinned"
        );
        assert_eq!(
            store.get(&published.tools[0].content).await.unwrap(),
            Some(b"\0asm compile".to_vec())
        );
        assert_eq!(
            store.get(&published.tools[1].content).await.unwrap(),
            Some(b"\0asm validate".to_vec())
        );
        // Unrelated `.wasm` files without `.meta.json` are still skipped.
        assert!(
            !published.components.iter().any(|c| c.id == "scratch")
                && !published.tools.iter().any(|t| t.name == "scratch.wasm")
        );
        assert_eq!(load(&store, "9.0.1").await.unwrap(), Some(published));
    }
}
