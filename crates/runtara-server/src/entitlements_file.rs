// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tenants' entitlements from a file that is read again when it changes
//! (`RUNTARA_TENANT_ENTITLEMENTS_FILE`), so a tenant's plan or limits change
//! on a running server, without a restart.
//!
//! The file is what `RUNTARA_TENANT_ENTITLEMENTS_JSON` holds: an object of
//! tenant to `{"pricingTier", "entitlements", "overrides"}`, each optional.
//! It is read at boot and then every `RUNTARA_TENANT_ENTITLEMENTS_FILE_POLL_SECONDS`
//! (default 5). A tenant with no entry has its entitlements from the
//! environment, as without the file. An entry that cannot be read keeps the
//! tenant on its last one that could, if any, and is logged; so does a file
//! that cannot be read or parsed as a whole. Replace the file atomically
//! (write another, then rename it over this one), so it is never read half
//! written.
//!
//! Unset, nothing changes. A host that supplies its own source
//! (`ServerOptions::entitlements`) is not overridden by it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::EntitlementSource;
use crate::entitlements::EntitlementSnapshot;

/// The setting naming the file.
pub const FILE_ENV: &str = "RUNTARA_TENANT_ENTITLEMENTS_FILE";
/// How often, in seconds, it is read again.
pub const POLL_ENV: &str = "RUNTARA_TENANT_ENTITLEMENTS_FILE_POLL_SECONDS";
const DEFAULT_POLL: Duration = Duration::from_secs(5);

type Parse = dyn Fn(&str, &serde_json::Value) -> Result<EntitlementSnapshot, String> + Send + Sync;
type Fallback = dyn Fn(&str) -> Arc<EntitlementSnapshot> + Send + Sync;

/// One tenant's entry as last read, and the snapshot it gave.
struct Entry {
    /// The entry's JSON, to tell whether it changed.
    raw: String,
    /// The last snapshot that could be read, from this entry or before it.
    snapshot: Option<Arc<EntitlementSnapshot>>,
}

/// Tenants' entitlements, from a file read again as it changes.
pub struct EntitlementsFile {
    path: PathBuf,
    entries: RwLock<BTreeMap<String, Entry>>,
    parse: Box<Parse>,
    fallback: Box<Fallback>,
}

impl EntitlementsFile {
    /// From `RUNTARA_TENANT_ENTITLEMENTS_FILE`, read once now and then every
    /// poll interval on the current runtime: `None` when it is not set.
    /// Entries are read against this process's agents, so call it once the
    /// server's configuration is loaded.
    pub fn from_env() -> Option<Arc<Self>> {
        let path = std::env::var(FILE_ENV)
            .ok()
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())?;
        let every = std::env::var(POLL_ENV)
            .ok()
            .and_then(|seconds| seconds.trim().parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .map_or(DEFAULT_POLL, Duration::from_secs);
        let file = Arc::new(Self::new(
            path.into(),
            Box::new(|tenant, entry| {
                crate::config::entitlements_from_entry(tenant, entry)
                    .map_err(|error| error.to_string())
            }),
            Box::new(crate::config::environment_entitlements_for),
        ));
        file.read();
        tracing::info!(path = %file.path.display(), every_seconds = every.as_secs(), "tenants' entitlements are read from a file");
        let polled = file.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                polled.read();
            }
        });
        Some(file)
    }

    fn new(path: PathBuf, parse: Box<Parse>, fallback: Box<Fallback>) -> Self {
        Self {
            path,
            entries: RwLock::new(BTreeMap::new()),
            parse,
            fallback,
        }
    }

    /// Reads the file and takes each entry that changed.
    pub fn read(&self) {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) => {
                tracing::warn!(path = %self.path.display(), %error, "the entitlements file cannot be read; tenants keep what they had");
                return;
            }
        };
        let file: BTreeMap<String, serde_json::Value> = if raw.trim().is_empty() {
            BTreeMap::new()
        } else {
            match serde_json::from_str(&raw) {
                Ok(file) => file,
                Err(error) => {
                    tracing::warn!(path = %self.path.display(), %error, "the entitlements file is not an object of tenants; tenants keep what they had");
                    return;
                }
            }
        };
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        entries.retain(|tenant, _| file.contains_key(tenant));
        for (tenant, entry) in file {
            let raw = entry.to_string();
            if entries.get(&tenant).is_some_and(|known| known.raw == raw) {
                continue;
            }
            let previous = entries.remove(&tenant).and_then(|known| known.snapshot);
            let snapshot = match (self.parse)(&tenant, &entry) {
                Ok(snapshot) => Some(Arc::new(snapshot)),
                Err(error) => {
                    tracing::warn!(tenant, %error, "the tenant's entitlements entry cannot be read; it keeps its last one");
                    previous
                }
            };
            entries.insert(tenant, Entry { raw, snapshot });
        }
    }

    /// `tenant`'s entry in the file as last read, if it has one.
    pub fn entry(&self, tenant: &str) -> Option<serde_json::Value> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        entries
            .get(tenant)
            .and_then(|entry| serde_json::from_str(&entry.raw).ok())
    }
}

impl EntitlementSource for EntitlementsFile {
    fn entitlements(&self, tenant: &str) -> Arc<EntitlementSnapshot> {
        let known = {
            let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
            entries.get(tenant).and_then(|entry| entry.snapshot.clone())
        };
        known.unwrap_or_else(|| (self.fallback)(tenant))
    }
}

/// The source the server reads tenants' entitlements from: the host's, else
/// the file's when one is named, else none (the environment).
pub fn installed(
    supplied: Option<Arc<dyn EntitlementSource>>,
) -> Option<Arc<dyn EntitlementSource>> {
    supplied.or_else(|| EntitlementsFile::from_env().map(|file| file as Arc<dyn EntitlementSource>))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn snapshot(tenant: &str, tier: Option<&str>) -> EntitlementSnapshot {
        EntitlementSnapshot::parse_entitlements(tenant, tier, None, None, &BTreeSet::new()).unwrap()
    }

    fn file_at(path: PathBuf) -> EntitlementsFile {
        EntitlementsFile::new(
            path,
            Box::new(|tenant, entry| {
                let tier = entry.get("pricingTier").and_then(|tier| tier.as_str());
                EntitlementSnapshot::parse_entitlements(tenant, tier, None, None, &BTreeSet::new())
                    .map_err(|error| error.to_string())
            }),
            Box::new(|tenant| Arc::new(snapshot(tenant, None))),
        )
    }

    fn write(path: &std::path::Path, text: &str) {
        let next = path.with_extension("next");
        std::fs::write(&next, text).unwrap();
        std::fs::rename(next, path).unwrap();
    }

    fn tier_of(file: &EntitlementsFile, tenant: &str) -> String {
        format!("{:?}", file.entitlements(tenant).pricing_tier)
    }

    #[test]
    fn a_tenant_follows_its_entry_as_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entitlements.json");
        let default = format!("{:?}", snapshot("acme", None).pricing_tier);
        let premium = format!("{:?}", snapshot("acme", Some("premium")).pricing_tier);
        assert_ne!(default, premium);
        let file = file_at(path.clone());

        write(&path, "{}");
        file.read();
        assert_eq!(
            tier_of(&file, "acme"),
            default,
            "no entry: the environment's"
        );

        write(&path, r#"{"acme": {"pricingTier": "premium"}}"#);
        file.read();
        assert_eq!(tier_of(&file, "acme"), premium);

        // An entry that cannot be read keeps the last one that could.
        write(&path, r#"{"acme": {"pricingTier": "no-such-tier"}}"#);
        file.read();
        assert_eq!(tier_of(&file, "acme"), premium);

        // A file that is not JSON changes nothing.
        write(&path, "{ half written");
        file.read();
        assert_eq!(tier_of(&file, "acme"), premium);

        // Its entry gone, the tenant is back on the environment's.
        write(&path, "{}");
        file.read();
        assert_eq!(tier_of(&file, "acme"), default);
    }

    #[test]
    fn a_host_source_wins_over_the_file() {
        struct Host;
        impl EntitlementSource for Host {
            fn entitlements(&self, tenant: &str) -> Arc<EntitlementSnapshot> {
                Arc::new(snapshot(tenant, None))
            }
        }
        let host: Arc<dyn EntitlementSource> = Arc::new(Host);
        let chosen = installed(Some(host.clone())).unwrap();
        assert!(Arc::ptr_eq(&chosen, &host));
    }
}
