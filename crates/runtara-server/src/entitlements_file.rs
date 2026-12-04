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
//! An entry may also say which of the platform's OAuth apps the tenant may
//! use: `"oauthApps": "*"` (or absent) for every one, or a list of app ids.
//! The apps stored here are then offered to each tenant as its entry allows
//! ([`GrantedOAuthApps`]); one that cannot be read grants none, and is logged.
//!
//! Unset, nothing changes. A host that supplies its own source
//! (`ServerOptions::entitlements`) or its own apps (`ServerOptions::oauth_apps`)
//! is not overridden by it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use runtara_connections::{OAuthAppCredentials, OAuthAppSummary, OAuthApps};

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
    /// From `RUNTARA_TENANT_ENTITLEMENTS_FILE`, read once the server's
    /// configuration is initialized (now, if it is; else when it is: entries
    /// are read against this process's agents) and then every poll interval
    /// on the current runtime: `None` when it is not set.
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
        if crate::config::try_get().is_some() {
            file.read();
        }
        let _ = IN_USE.set(file.clone());
        tracing::info!(path = %file.path.display(), every_seconds = every.as_secs(), "tenants' entitlements are read from a file");
        let polled = file.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                if crate::config::try_get().is_some() {
                    polled.read();
                }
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

    fn configured(&self) {
        self.read();
    }
}

/// The file, once [`EntitlementsFile::from_env`] has read it.
static IN_USE: OnceLock<Arc<EntitlementsFile>> = OnceLock::new();

/// The entitlements file this process reads, if it reads one.
pub fn in_use() -> Option<Arc<EntitlementsFile>> {
    IN_USE.get().cloned()
}

/// Which of the platform's OAuth apps a tenant may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppGrant {
    /// Every app.
    Every,
    /// These apps only; none when empty.
    Only(Vec<String>),
}

impl AppGrant {
    pub fn allows(&self, app_id: &str) -> bool {
        match self {
            AppGrant::Every => true,
            AppGrant::Only(apps) => apps.iter().any(|app| app == app_id),
        }
    }

    /// What an entry's `oauthApps` grants. One that cannot be read grants
    /// nothing, and is logged.
    fn of(tenant: &str, entry: &serde_json::Value) -> Self {
        match entry.get("oauthApps") {
            None | Some(serde_json::Value::Null) => AppGrant::Every,
            Some(serde_json::Value::String(every)) if every == "*" => AppGrant::Every,
            Some(serde_json::Value::Array(apps)) if apps.iter().all(|app| app.is_string()) => {
                AppGrant::Only(
                    apps.iter()
                        .filter_map(|app| app.as_str().map(str::to_owned))
                        .collect(),
                )
            }
            Some(_) => {
                tracing::warn!(
                    tenant,
                    "the tenant's oauthApps is neither \"*\" nor a list of app ids; it gets no OAuth app"
                );
                AppGrant::Only(Vec::new())
            }
        }
    }
}

impl EntitlementsFile {
    /// Which of the platform's OAuth apps `tenant` may use: every one when
    /// it has no entry.
    pub fn oauth_apps(&self, tenant: &str) -> AppGrant {
        self.entry(tenant)
            .map_or(AppGrant::Every, |entry| AppGrant::of(tenant, &entry))
    }
}

/// The platform's apps, each tenant offered those its entry grants.
pub struct GrantedOAuthApps {
    apps: Arc<dyn OAuthApps>,
    grants: Arc<EntitlementsFile>,
}

impl GrantedOAuthApps {
    pub fn new(apps: Arc<dyn OAuthApps>, grants: Arc<EntitlementsFile>) -> Self {
        Self { apps, grants }
    }
}

impl OAuthApps for GrantedOAuthApps {
    fn get(&self, tenant: &str, app_id: &str) -> Option<Arc<OAuthAppCredentials>> {
        if !self.grants.oauth_apps(tenant).allows(app_id) {
            return None;
        }
        self.apps.get(tenant, app_id)
    }

    fn available(&self, tenant: &str) -> Vec<OAuthAppSummary> {
        let grant = self.grants.oauth_apps(tenant);
        self.apps
            .available(tenant)
            .into_iter()
            .filter(|app| grant.allows(&app.id))
            .collect()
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
    fn a_tenant_is_offered_the_apps_its_entry_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entitlements.json");
        write(
            &path,
            r#"{"acme": {"oauthApps": ["hubspot"]}, "beta": {"oauthApps": "*"}, "gamma": {}, "delta": {"oauthApps": 7}}"#,
        );
        let file = file_at(path);
        file.read();
        assert_eq!(
            file.oauth_apps("acme"),
            AppGrant::Only(vec!["hubspot".into()])
        );
        assert_eq!(file.oauth_apps("beta"), AppGrant::Every);
        assert_eq!(file.oauth_apps("gamma"), AppGrant::Every);
        assert_eq!(file.oauth_apps("absent"), AppGrant::Every);
        assert_eq!(file.oauth_apps("delta"), AppGrant::Only(Vec::new()));
        assert!(file.oauth_apps("acme").allows("hubspot"));
        assert!(!file.oauth_apps("acme").allows("slack"));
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
