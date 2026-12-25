// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Finding what nothing in the store references any more (SYN-777): the
//! mark half of a mark-and-sweep.
//!
//! Retained are every release whose index the store holds, and every
//! manifest that is not a release's record (a published workflow-agent's,
//! say). A release record no index names, and a blob no retained manifest
//! names, may go once it is older than the grace, so a publish in flight
//! (content first, then its record, then its index) is never swept. Blobs a
//! workflow image names are the caller's to keep: [`plan`] lists the
//! unreferenced ones, and the caller deletes each under its own lock.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use crate::release::ReleaseIndex;
use crate::{ArtifactError, ArtifactStore, Digest};

/// What [`plan`] found unreferenced and older than the grace.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Release records no retained index names.
    pub records: Vec<String>,
    /// Blobs no retained manifest names; images may still name them.
    pub blobs: Vec<Digest>,
    /// The index documents of the releases the store holds: their
    /// materialized views (`releases/<digest>`) stay.
    pub releases: Vec<Digest>,
}

const INDEX_PREFIX: &str = "agents/index/";

fn is_release_record(key: &str) -> bool {
    (key.starts_with("agents/") && !key.starts_with(INDEX_PREFIX)) || key.starts_with("components/")
}

fn older_than(at: SystemTime, now: SystemTime, grace: Duration) -> bool {
    now.duration_since(at).is_ok_and(|age| age > grace)
}

/// Marks what the store's retained manifests reference, and lists what is
/// left that is older than `grace` at `now`.
pub async fn plan(
    store: &dyn ArtifactStore,
    grace: Duration,
    now: SystemTime,
) -> Result<Plan, ArtifactError> {
    let keys = store.list_manifests("").await?;
    let mut marked: HashSet<Digest> = HashSet::new();
    let mut named_records: HashSet<String> = HashSet::new();
    let mut releases = Vec::new();

    // Releases: each index's document, and the records it names.
    for key in keys.iter().filter(|key| key.starts_with(INDEX_PREFIX)) {
        let Some(manifest) = store.get_manifest(key).await? else {
            continue;
        };
        let document =
            store
                .get(&manifest.content)
                .await?
                .ok_or_else(|| ArtifactError::MissingContent {
                    key: key.clone(),
                    content: manifest.content.clone(),
                })?;
        let index: ReleaseIndex =
            serde_json::from_slice(&document).map_err(|error| ArtifactError::InvalidManifest {
                key: key.clone(),
                message: error.to_string(),
            })?;
        marked.insert(manifest.content.clone());
        releases.push(manifest.content);
        for entry in index.agents.iter().chain(&index.components) {
            named_records.insert(entry.manifest.clone());
            marked.insert(entry.content.clone());
        }
        // A connection type's declaration and hooks have no record: the
        // index names their content.
        for entry in &index.connection_types {
            marked.insert(entry.declaration.clone());
            if let Some(component) = &entry.component {
                marked.insert(component.clone());
            }
        }
        // Platform guest tools have no per-tool record: the index names their
        // content so GC retains them for every live release.
        for entry in &index.tools {
            marked.insert(entry.content.clone());
        }
    }

    let mut plan = Plan {
        releases,
        ..Plan::default()
    };
    for key in keys.iter().filter(|key| !key.starts_with(INDEX_PREFIX)) {
        if is_release_record(key) && !named_records.contains(key) {
            let modified = store.manifest_modified(key).await?;
            if modified.is_some_and(|at| older_than(at, now, grace)) {
                plan.records.push(key.clone());
                continue;
            }
        }
        // Retained (or too young to judge): its content stays.
        match store.get_manifest(key).await {
            Ok(Some(manifest)) => {
                marked.insert(manifest.content);
            }
            Ok(None) | Err(ArtifactError::MissingContent { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    for (digest, stored) in store.list_blobs().await? {
        if !marked.contains(&digest) && older_than(stored, now, grace) {
            plan.blobs.push(digest);
        }
    }
    plan.records.sort();
    plan.blobs.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FilesystemArtifactStore;
    use crate::release::publish_dir;

    async fn bundle(dir: &std::path::Path, description: &str, extra: bool) {
        tokio::fs::create_dir_all(dir).await.unwrap();
        let meta = format!(r#"{{"id":"echo","description":"{description}"}}"#);
        tokio::fs::write(dir.join("runtara_agent_echo.wasm"), b"\0asm echo")
            .await
            .unwrap();
        tokio::fs::write(dir.join("runtara_agent_echo.meta.json"), meta)
            .await
            .unwrap();
        tokio::fs::write(dir.join("runtara_workflow_stdlib.wasm"), b"\0asm stdlib")
            .await
            .unwrap();
        tokio::fs::write(dir.join("runtara_workflow_stdlib.meta.json"), "{}")
            .await
            .unwrap();
        if extra {
            tokio::fs::write(dir.join("runtara_agent_old.wasm"), b"\0asm old only")
                .await
                .unwrap();
            tokio::fs::write(dir.join("runtara_agent_old.meta.json"), r#"{"id":"old"}"#)
                .await
                .unwrap();
        }
    }

    /// Two releases under one name (a dev rebuild): the replaced one's
    /// unique record, content and index document become collectable once
    /// older than the grace; what the current release shares stays.
    #[tokio::test]
    async fn a_replaced_release_is_collected_and_shared_content_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(dir.path().join("store"));
        bundle(&dir.path().join("a"), "first", true).await;
        let first = publish_dir(&store, &dir.path().join("a"), "dev")
            .await
            .unwrap();
        bundle(&dir.path().join("b"), "second", false).await;
        let second = publish_dir(&store, &dir.path().join("b"), "dev")
            .await
            .unwrap();
        let workflow_agent = store.put(b"\0asm a workflow-agent").await.unwrap();
        store
            .put_manifest(
                "tenants/00/workflow-agents/x.json",
                &crate::Manifest::new(workflow_agent.clone(), b"{}").unwrap(),
            )
            .await
            .unwrap();

        // Within the grace nothing goes.
        let now = SystemTime::now();
        let young = plan(&store, Duration::from_secs(3600), now).await.unwrap();
        assert!(
            young.records.is_empty() && young.blobs.is_empty(),
            "{young:?}"
        );
        assert_eq!(young.releases, vec![second.digest()], "the current release");

        let later = now + Duration::from_secs(7200);
        let found = plan(&store, Duration::from_secs(3600), later)
            .await
            .unwrap();
        let first_only: Vec<String> = first
            .agents
            .iter()
            .filter(|entry| !second.agents.contains(entry))
            .map(|entry| entry.manifest.clone())
            .collect();
        assert_eq!(found.records, {
            let mut records = first_only;
            records.sort();
            records
        });
        let old = first
            .agents
            .iter()
            .find(|entry| entry.id == "old")
            .unwrap()
            .content
            .clone();
        assert!(
            found.blobs.contains(&old),
            "the replaced release's own content"
        );
        assert!(found.blobs.contains(&first.digest()), "its index document");
        let stdlib = &second.components[0].content;
        assert!(!found.blobs.contains(stdlib), "shared content stays");
        assert!(!found.blobs.contains(&second.digest()));
        assert!(
            !found.blobs.contains(&workflow_agent),
            "a workflow-agent's content stays"
        );
    }

    /// SYN-998: platform guest tools in a release index and platform guest
    /// manifests under `platform/guests/` survive GC past the grace period,
    /// while superseded versions become collectable once no index or manifest
    /// references them.
    #[tokio::test]
    async fn platform_tools_and_guest_manifests_survive_gc() {
        let dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(dir.path().join("store"));

        // Release v1 with both platform guest tools.
        let rel_a = dir.path().join("a");
        bundle(&rel_a, "v1", false).await;
        tokio::fs::write(
            rel_a.join("runtara-compile-guest.wasm"),
            b"\0asm compile v1",
        )
        .await
        .unwrap();
        tokio::fs::write(
            rel_a.join("runtara-validate-placed.wasm"),
            b"\0asm validate v1",
        )
        .await
        .unwrap();
        let first = publish_dir(&store, &rel_a, "dev").await.unwrap();
        let compile_v1 = first
            .tools
            .iter()
            .find(|t| t.name == "runtara-compile-guest.wasm")
            .unwrap()
            .content
            .clone();
        let validate_v1 = first
            .tools
            .iter()
            .find(|t| t.name == "runtara-validate-placed.wasm")
            .unwrap()
            .content
            .clone();

        // Also pin a custom guest outside the release via a `platform/guests/`
        // manifest (as `compile_placed` / `validation_placed` do at boot).
        let custom_guest = store.put(b"\0asm custom guest").await.unwrap();
        store
            .put_manifest(
                "platform/guests/runtara-validate-placed.json",
                &crate::Manifest::new(
                    custom_guest.clone(),
                    br#"{"guest":"runtara-validate-placed.wasm"}"#,
                )
                .unwrap(),
            )
            .await
            .unwrap();

        let later = SystemTime::now() + Duration::from_secs(7200);
        let found = plan(&store, Duration::from_secs(3600), later)
            .await
            .unwrap();
        assert!(
            !found.blobs.contains(&compile_v1),
            "release's compile guest stays after grace"
        );
        assert!(
            !found.blobs.contains(&validate_v1),
            "release's validate guest stays after grace"
        );
        assert!(
            !found.blobs.contains(&custom_guest),
            "platform guest manifest root stays after grace"
        );
        assert!(
            !found
                .records
                .iter()
                .any(|k| k.starts_with("platform/guests/")),
            "platform guest manifests are not release records"
        );

        // Replace `dev` with v2 (new compile guest, shared validate guest).
        let rel_b = dir.path().join("b");
        bundle(&rel_b, "v2", false).await;
        tokio::fs::write(
            rel_b.join("runtara-compile-guest.wasm"),
            b"\0asm compile v2",
        )
        .await
        .unwrap();
        tokio::fs::write(
            rel_b.join("runtara-validate-placed.wasm"),
            b"\0asm validate v1",
        )
        .await
        .unwrap();
        let second = publish_dir(&store, &rel_b, "dev").await.unwrap();
        let compile_v2 = second
            .tools
            .iter()
            .find(|t| t.name == "runtara-compile-guest.wasm")
            .unwrap()
            .content
            .clone();

        let later = SystemTime::now() + Duration::from_secs(7200);
        let found = plan(&store, Duration::from_secs(3600), later)
            .await
            .unwrap();
        assert!(
            found.blobs.contains(&compile_v1),
            "superseded compile guest is collectable after grace"
        );
        assert!(
            !found.blobs.contains(&compile_v2),
            "new compile guest stays"
        );
        assert!(
            !found.blobs.contains(&validate_v1),
            "shared validate guest stays"
        );
        assert!(
            !found.blobs.contains(&custom_guest),
            "platform guest manifest root still stays"
        );
    }
}
