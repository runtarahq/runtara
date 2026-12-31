// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The workflows this runner holds: each component fetched over the run
//! channel when a run of it is first placed, checked against its digest,
//! compiled once by the sandbox's `compile` for its runtime, and kept.
//!
//! Kept per tenant and per `compile` (by its digest): a VM loads compiled
//! code without checking it, so one tenant's workflow must never become what
//! another tenant's run loads, and code compiled for another runtime is
//! never loaded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use runtara_runner_sdk::protocol::{Registered, valid_digest, valid_tenant};
use sha2::{Digest, Sha256};

/// How long a compile may take.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(300);
/// How much of a refused compile's reason is kept.
const MAX_REASON: usize = 2048;

/// A held workflow: its compiled code and its component's size.
pub struct Held {
    pub compiled: PathBuf,
    pub component_bytes: u64,
}

/// One lock per (tenant, digest) being made ready, so each is compiled once.
type Compiling = Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>;

pub struct Cache {
    /// `<state>/compiled/<compile's digest>`.
    root: PathBuf,
    compile: PathBuf,
    compiling: Compiling,
}

impl Cache {
    /// Under `state`, compiled by `compile`, whose contents name what it
    /// makes.
    pub fn new(state: &Path, compile: &Path) -> Result<Self, String> {
        let digest = hex(&Sha256::digest(
            std::fs::read(compile).map_err(|error| format!("{}: {error}", compile.display()))?,
        ));
        let root = state.join("compiled").join(digest);
        std::fs::create_dir_all(&root).map_err(|error| format!("{}: {error}", root.display()))?;
        Ok(Self {
            root,
            compile: compile.to_owned(),
            compiling: Mutex::default(),
        })
    }

    fn paths(&self, tenant: &str, digest: &str) -> Option<(PathBuf, PathBuf)> {
        (valid_tenant(tenant) && valid_digest(digest)).then(|| {
            let directory = self.root.join(tenant);
            (
                directory.join(format!("{digest}.cwasm")),
                directory.join(format!("{digest}.wasm")),
            )
        })
    }

    /// `tenant`'s `digest`, if it is held.
    pub fn get(&self, tenant: &str, digest: &str) -> Option<Held> {
        let (compiled, component) = self.paths(tenant, digest)?;
        let component_bytes = std::fs::metadata(&component).ok()?.len();
        compiled.is_file().then_some(Held {
            compiled,
            component_bytes,
        })
    }

    /// Holds `tenant`'s `digest`, fetching it with `fetch` if it is not held.
    /// An error says why, for the run's failed outcome.
    pub async fn ensure<F>(&self, tenant: &str, digest: &str, fetch: F) -> Result<Held, String>
    where
        F: Future<Output = Result<Bytes, String>>,
    {
        let Some((compiled, component)) = self.paths(tenant, digest) else {
            return Err("the workflow is not usable: not a tenant and digest".to_owned());
        };
        let once = lock(&self.compiling)
            .entry((tenant.to_owned(), digest.to_owned()))
            .or_default()
            .clone();
        let _held = once.lock().await;
        if let Some(held) = self.get(tenant, digest) {
            return Ok(held);
        }
        let bytes = fetch
            .await
            .map_err(|why| format!("the workflow could not be fetched: {why}"))?;
        if hex(&Sha256::digest(&bytes)) != digest {
            return Err("the workflow is not usable: it is not the digest it was asked for".into());
        }
        let directory = compiled.parent().expect("a tenant's directory");
        std::fs::create_dir_all(directory).map_err(internal)?;
        let work = tempdir_in(&self.root).map_err(internal)?;
        let (source, output) = (work.join("component.wasm"), work.join("component.cwasm"));
        std::fs::write(&source, &bytes).map_err(internal)?;
        let result = tokio::time::timeout(
            COMPILE_TIMEOUT,
            // It confines itself before it reads the component (compile/):
            // here, it is given nothing of the runner's but its two paths.
            tokio::process::Command::new(&self.compile)
                .arg(&source)
                .arg(&output)
                .env_clear()
                .current_dir(&work)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let refused = match result {
            Err(_) => Some("its compile took too long".to_owned()),
            Ok(Err(error)) => {
                let _ = std::fs::remove_dir_all(&work);
                return Err(internal(error));
            }
            Ok(Ok(done)) if !done.status.success() => Some(
                String::from_utf8_lossy(&done.stderr)
                    .trim()
                    .chars()
                    .take(MAX_REASON)
                    .collect(),
            ),
            Ok(Ok(_)) => None,
        };
        if let Some(reason) = refused {
            let _ = std::fs::remove_dir_all(&work);
            return Err(format!("the workflow was refused: {reason}"));
        }
        // The component first: what is compiled is held only once both are.
        let moved =
            std::fs::rename(&source, &component).and_then(|()| std::fs::rename(&output, &compiled));
        let _ = std::fs::remove_dir_all(&work);
        moved.map_err(internal)?;
        self.get(tenant, digest)
            .ok_or_else(|| internal("the compiled workflow went missing"))
    }

    /// The bytes free on the cache's volume, if they are fewer than
    /// `needed`.
    pub fn short_of(&self, needed: u64) -> Option<u64> {
        let path = std::ffi::CString::new(self.root.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: a zeroed statvfs is valid; statvfs writes at most its size.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: a NUL-terminated path and a statvfs to fill.
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        let free = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
        (free < needed).then_some(free)
    }

    /// Lets go of what is held for tenants the runner no longer serves.
    pub fn keep_served(&self, told: &Registered) {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(tenant) = name.to_str() else {
                continue;
            };
            if valid_tenant(tenant) && !told.serves(tenant) {
                let _ = std::fs::remove_dir_all(entry.path());
                lock(&self.compiling).retain(|(held, _), _| held != tenant);
            }
        }
    }
}

fn internal(error: impl std::fmt::Display) -> String {
    tracing::error!(%error, "preparing a workflow failed");
    "the runner could not prepare the workflow".to_owned()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A fresh directory under `parent`, beginning with a dot so it is never
/// taken for a tenant's.
fn tempdir_in(parent: &Path) -> std::io::Result<PathBuf> {
    let path = parent.join(format!(".compile-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(dir: &Path) -> Cache {
        // A stand-in `compile`: copies its input to its output.
        let compile = dir.join("compile");
        std::fs::write(&compile, "#!/bin/sh\ncp \"$1\" \"$2\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&compile, std::fs::Permissions::from_mode(0o755)).unwrap();
        Cache::new(dir, &compile).unwrap()
    }

    #[test]
    fn a_volume_is_short_only_of_more_than_it_has() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        assert!(cache.short_of(0).is_none());
        assert!(cache.short_of(u64::MAX).is_some());
    }

    #[tokio::test]
    async fn a_workflow_is_held_per_tenant_once_its_digest_checks_out() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        let component = Bytes::from_static(b"component");
        let digest = hex(&Sha256::digest(&component));
        let held = cache
            .ensure("tenant-a", &digest, async { Ok(component.clone()) })
            .await
            .unwrap();
        assert_eq!(held.component_bytes, 9);
        assert!(cache.get("tenant-a", &digest).is_some());
        assert!(cache.get("tenant-b", &digest).is_none());
        // Held, it is not fetched again.
        cache
            .ensure("tenant-a", &digest, async { Err("not fetched".to_owned()) })
            .await
            .unwrap();
        let wrong = cache
            .ensure("tenant-b", &digest, async {
                Ok(Bytes::from_static(b"other"))
            })
            .await
            .err()
            .unwrap();
        assert!(wrong.contains("not the digest"), "{wrong}");
        assert!(cache.get("tenant-b", &digest).is_none());
        assert!(cache.get("../tenant-a", &digest).is_none());
    }
}
