// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants this server serves, kept in its database (`tenants`), as the
//! host adds and removes them with `runtara-server tenants`.
//!
//! A running server follows the table: the table announces each change on
//! [`crate::limits::CHANNEL`], and the server reads it again as it hears one,
//! every [`crate::limits::RELOADED_EVERY`] whatever it heard, and whenever it
//! starts listening over ([`LiveTenants::follow`]). A tenant added is served
//! within seconds, and one removed is no longer: its requests are refused as
//! any unserved tenant's, and the work the server keeps for it stops
//! ([`supervise`]). Removing a tenant keeps its data.
//!
//! On an empty table the first start adds the primary tenant (`TENANT_ID`),
//! so a new install serves it with nothing else to do. The primary is always
//! served, first: the server's single-tenant surfaces answer for it, so a
//! table without it stops the start, and `tenants remove` refuses it.
//!
//! Each tenant's row also holds its limits ([`crate::limits`]), set with
//! `runtara-server tenants set`, which the same reading keeps current.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use sqlx::{PgPool, Row};
use tokio::sync::watch;

use crate::limits::{Limit, LimitsCache, TenantLimits};
use crate::shutdown::ShutdownSignal;

/// Whether `id` can name a tenant: 1 to 128 of `[A-Za-z0-9_-]`, which the
/// table also enforces.
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn check(id: &str) -> Result<(), String> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(format!(
            "'{id}' cannot name a tenant: 1 to 128 letters, digits, '-' or '_'"
        ))
    }
}

/// Every tenant, oldest first.
pub async fn list(pool: &PgPool) -> Result<Vec<String>, String> {
    sqlx::query_scalar("SELECT id FROM tenants ORDER BY created_at, id")
        .fetch_all(pool)
        .await
        .map_err(|error| format!("reading the tenants: {error}"))
}

/// What `set` changes of a tenant's row: each limit named, to a value or to
/// NULL (the server's default), and the OAuth apps, when named, to a list or
/// to NULL (every app).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub limits: Vec<(Limit, Option<u32>)>,
    pub oauth_apps: Option<Option<Vec<String>>>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.limits.is_empty() && self.oauth_apps.is_none()
    }
}

const COLUMNS: &str = "id, max_concurrent_executions, api_requests_per_minute, \
     compilations_per_hour, workflow_calls_per_minute, object_model_bulk_request_limit, \
     max_workflows, max_object_schemas, max_api_keys, oauth_apps";

fn limits_of(row: &sqlx::postgres::PgRow) -> Result<TenantLimits, sqlx::Error> {
    let mut limits = TenantLimits {
        oauth_apps: row.try_get("oauth_apps")?,
        ..TenantLimits::default()
    };
    for limit in Limit::ALL {
        let value: Option<i32> = row.try_get(limit.column())?;
        limits.set(limit, value.and_then(|value| u32::try_from(value).ok()));
    }
    Ok(limits)
}

/// Every tenant with its row's limits (NULL as `None`), oldest first.
pub async fn list_with_limits(pool: &PgPool) -> Result<Vec<(String, TenantLimits)>, String> {
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM tenants ORDER BY created_at, id"
    ))
    .fetch_all(pool)
    .await
    .map_err(|error| format!("reading the tenants: {error}"))?;
    rows.iter()
        .map(|row| Ok((row.try_get("id")?, limits_of(row)?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(|error| format!("reading the tenants: {error}"))
}

/// The rows of those of `tenants` that have one, NULL as `None`.
pub async fn rows(
    pool: &PgPool,
    tenants: &[String],
) -> Result<HashMap<String, TenantLimits>, String> {
    let rows = sqlx::query(&format!("SELECT {COLUMNS} FROM tenants WHERE id = ANY($1)"))
        .bind(tenants)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("reading the tenants' limits: {error}"))?;
    rows.iter()
        .map(|row| Ok((row.try_get("id")?, limits_of(row)?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(|error| format!("reading the tenants' limits: {error}"))
}

/// Applies `changes` to `id`'s row; false when there is no such tenant.
pub async fn set(pool: &PgPool, id: &str, changes: &Changes) -> Result<bool, String> {
    let mut assignments = vec!["updated_at = NOW()".to_owned()];
    for (at, (limit, _)) in changes.limits.iter().enumerate() {
        assignments.push(format!("{} = ${}", limit.column(), at + 2));
    }
    if changes.oauth_apps.is_some() {
        assignments.push(format!("oauth_apps = ${}", changes.limits.len() + 2));
    }
    let statement = format!(
        "UPDATE tenants SET {} WHERE id = $1",
        assignments.join(", ")
    );
    let mut query = sqlx::query(&statement).bind(id);
    for (limit, value) in &changes.limits {
        let value = value
            .map(|value| {
                i32::try_from(value)
                    .map_err(|_| format!("{}: {value} is too large", limit.option()))
            })
            .transpose()?;
        query = query.bind(value);
    }
    if let Some(apps) = &changes.oauth_apps {
        query = query.bind(apps.clone());
    }
    let updated = query
        .execute(pool)
        .await
        .map_err(|error| format!("setting tenant '{id}': {error}"))?;
    Ok(updated.rows_affected() == 1)
}

/// Adds `id`; false when it was there already.
pub async fn add(pool: &PgPool, id: &str) -> Result<bool, String> {
    check(id)?;
    let added = sqlx::query("INSERT INTO tenants (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|error| format!("adding tenant '{id}': {error}"))?;
    Ok(added.rows_affected() == 1)
}

/// Removes `id`, keeping its data; false when it was not there. The primary
/// tenant (`TENANT_ID`, `primary`) is refused: the server answers for it
/// wherever a request names no tenant.
pub async fn remove(pool: &PgPool, id: &str, primary: &str) -> Result<bool, String> {
    if id == primary {
        return Err(format!(
            "tenant '{id}' is this server's primary tenant (TENANT_ID) and cannot be removed"
        ));
    }
    let removed = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|error| format!("removing tenant '{id}': {error}"))?;
    Ok(removed.rows_affected() == 1)
}

/// The tenants to serve as the server starts, `primary` first. An empty table
/// gets `primary`'s row; a table without it is an error, as the server's
/// single-tenant surfaces answer for the primary.
pub async fn served(pool: &PgPool, primary: &str) -> Result<Vec<String>, String> {
    check(primary).map_err(|error| format!("TENANT_ID: {error}"))?;
    let mut tenants = list(pool).await?;
    if tenants.is_empty() {
        add(pool, primary).await?;
        tenants = list(pool).await?;
    }
    let Some(at) = tenants.iter().position(|tenant| tenant == primary) else {
        return Err(format!(
            "TENANT_ID '{primary}' is not one of this server's tenants ({}); add it with \
             `runtara-server tenants add {primary}`",
            tenants.join(", ")
        ));
    };
    let primary = tenants.remove(at);
    tenants.insert(0, primary);
    Ok(tenants)
}

/// `table`'s tenants as served: `primary` first, then the rest in order.
/// The primary is kept where the table no longer holds it.
fn ordered(primary: &str, table: Vec<String>) -> Arc<[String]> {
    let mut served = Vec::with_capacity(table.len() + 1);
    served.push(primary.to_owned());
    served.extend(table.into_iter().filter(|tenant| tenant != primary));
    served.into()
}

/// The tenants this server serves now, the primary first, as the table
/// holds them ([`LiveTenants::follow`]).
pub struct LiveTenants {
    primary: String,
    served: watch::Sender<Arc<[String]>>,
}

impl LiveTenants {
    /// Serving `tenants` ([`served`]'s answer), with `primary` first.
    pub fn new(primary: impl Into<String>, tenants: Vec<String>) -> Arc<Self> {
        let primary = primary.into();
        let served = ordered(&primary, tenants);
        Arc::new(Self {
            primary,
            served: watch::Sender::new(served),
        })
    }

    /// The primary tenant (`TENANT_ID`).
    pub fn primary(&self) -> &str {
        &self.primary
    }

    /// The tenants served now, the primary first.
    pub fn current(&self) -> Arc<[String]> {
        self.served.borrow().clone()
    }

    /// Whether `tenant` is served now.
    pub fn serves(&self, tenant: &str) -> bool {
        self.served.borrow().iter().any(|served| served == tenant)
    }

    /// The tenants served, told of each change.
    pub fn subscribe(&self) -> watch::Receiver<Arc<[String]>> {
        self.served.subscribe()
    }

    /// Serves the tenants of `table`, the primary first; whether that
    /// changed what is served.
    pub fn take(&self, table: Vec<String>) -> bool {
        let next = ordered(&self.primary, table);
        self.served.send_if_modified(|served| {
            if *served == next {
                return false;
            }
            let diff = diff(served, &next);
            for tenant in &diff.added {
                tracing::info!(tenant_id = %tenant, "tenant added: it is served now");
            }
            for tenant in &diff.removed {
                tracing::info!(tenant_id = %tenant, "tenant removed: it is no longer served");
            }
            *served = next;
            true
        })
    }

    /// Reads the table now: its tenants into what is served, and their
    /// limits into `limits`.
    pub async fn reload(&self, pool: &PgPool, limits: &LimitsCache) -> Result<(), String> {
        let rows = list_with_limits(pool).await?;
        if !rows.iter().any(|(tenant, _)| *tenant == self.primary) {
            tracing::warn!(
                tenant_id = %self.primary,
                "the primary tenant (TENANT_ID) has no row in `tenants`; it is served all the same"
            );
        }
        let tenants = rows.iter().map(|(tenant, _)| tenant.clone()).collect();
        // Limits first: a tenant added is served with its own.
        limits.replace(rows);
        self.take(tenants);
        Ok(())
    }

    /// Keeps what is served, and `limits`, as the table changes, until the
    /// runtime stops: each announced change is read as it is heard, and the
    /// table again each [`crate::limits::RELOADED_EVERY`], and whenever
    /// listening starts over.
    pub fn follow(
        self: &Arc<Self>,
        pool: PgPool,
        limits: Arc<LimitsCache>,
    ) -> tokio::task::JoinHandle<()> {
        let live = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = live.listen(&pool, &limits).await {
                    tracing::warn!(%error, "changes to the tenants are not heard; listening again");
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        })
    }

    async fn listen(&self, pool: &PgPool, limits: &LimitsCache) -> Result<(), sqlx::Error> {
        let mut listener = sqlx::postgres::PgListener::connect_with(pool).await?;
        listener.listen(crate::limits::CHANNEL).await?;
        self.reload_or_keep(pool, limits).await;
        let mut every = tokio::time::interval(crate::limits::RELOADED_EVERY);
        every.tick().await;
        loop {
            tokio::select! {
                notice = listener.try_recv() => match notice? {
                    // A tenant added, set or removed: the table is read again,
                    // as it is small and a notice names one row.
                    Some(_) => self.reload_or_keep(pool, limits).await,
                    // The connection was lost and is made again on the next
                    // call: what changed meanwhile was not heard.
                    None => self.reload_or_keep(pool, limits).await,
                },
                _ = every.tick() => self.reload_or_keep(pool, limits).await,
            }
        }
    }

    async fn reload_or_keep(&self, pool: &PgPool, limits: &LimitsCache) {
        if let Err(error) = self.reload(pool, limits).await {
            tracing::warn!(%error, "the tenants were not read again; the last read stands");
        }
    }
}

static LIVE: OnceLock<Arc<LiveTenants>> = OnceLock::new();

/// The process's served tenants, once [`install`]ed.
pub fn live() -> Option<&'static Arc<LiveTenants>> {
    LIVE.get()
}

/// Reads the tenants to serve ([`served`]: the boot checks) and makes them
/// the process's. At boot; [`follow`] then keeps them.
pub async fn install(pool: &PgPool, primary: &str) -> Result<Arc<LiveTenants>, String> {
    let live = LiveTenants::new(primary, served(pool, primary).await?);
    let installed = LIVE.get_or_init(|| live.clone());
    if !Arc::ptr_eq(installed, &live) {
        installed.take(live.current().to_vec());
    }
    Ok(installed.clone())
}

/// Keeps the process's served tenants and their limits ([`crate::limits`])
/// as the table changes: the one listener on the table's channel.
pub fn follow(pool: PgPool) {
    if let Some(live) = live() {
        live.follow(pool, crate::limits::cache().clone());
    }
}

/// The served tenants, told of each change. Before [`install`] (tests, and
/// processes that serve the primary alone), the configured primary, unchanging.
pub fn watch() -> watch::Receiver<Arc<[String]>> {
    match live() {
        Some(live) => live.subscribe(),
        None => {
            let served = crate::config::try_get()
                .map(|_| crate::config::served_tenants())
                .unwrap_or_default();
            watch::channel(served).1
        }
    }
}

/// What a change to the served tenants adds and removes, each in order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// What going from `before` to `after` adds and removes.
pub fn diff(before: &[String], after: &[String]) -> Diff {
    Diff {
        added: after
            .iter()
            .filter(|tenant| !before.contains(tenant))
            .cloned()
            .collect(),
        removed: before
            .iter()
            .filter(|tenant| !after.contains(tenant))
            .cloned()
            .collect(),
    }
}

/// Work kept for each served tenant, each piece with a signal of its own
/// that stops it: the tenant removed, or the server stopping.
#[derive(Default)]
pub struct PerTenant {
    running: Vec<(String, ShutdownSignal)>,
}

impl PerTenant {
    /// The tenants whose work runs, in the order it was started.
    pub fn running(&self) -> Vec<String> {
        self.running
            .iter()
            .map(|(tenant, _)| tenant.clone())
            .collect()
    }

    /// Starts work, with `start`, for each of `served` without it, and stops
    /// that of each tenant no longer served; what runs for the others is
    /// left alone. What it started and stopped.
    pub fn follow(
        &mut self,
        served: &[String],
        mut start: impl FnMut(String, ShutdownSignal),
    ) -> Diff {
        let diff = diff(&self.running(), served);
        self.running.retain(|(tenant, signal)| {
            let keep = served.contains(tenant);
            if !keep {
                signal.trigger();
            }
            keep
        });
        for tenant in &diff.added {
            let signal = ShutdownSignal::new();
            self.running.push((tenant.clone(), signal.clone()));
            start(tenant.clone(), signal);
        }
        diff
    }

    /// Stops every tenant's work.
    pub fn stop_all(&mut self) {
        for (_, signal) in self.running.drain(..) {
            signal.trigger();
        }
    }
}

/// Keeps `name`'s work running for each served tenant until `shutdown`:
/// started with `start` for each served now and each added later, and
/// stopped (its signal triggered) for each removed.
pub fn supervise(
    name: &'static str,
    shutdown: ShutdownSignal,
    start: impl FnMut(String, ShutdownSignal) + Send + 'static,
) {
    supervise_with(watch(), name, shutdown, start);
}

/// [`supervise`], following `served`.
fn supervise_with(
    mut served: watch::Receiver<Arc<[String]>>,
    name: &'static str,
    shutdown: ShutdownSignal,
    mut start: impl FnMut(String, ShutdownSignal) + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    runtara_store_postgres::tenant_scope::spawn(async move {
        let mut work = PerTenant::default();
        loop {
            let now = served.borrow_and_update().clone();
            let diff = work.follow(&now, &mut start);
            if !diff.added.is_empty() || !diff.removed.is_empty() {
                tracing::debug!(
                    work = name,
                    started = ?diff.added,
                    stopped = ?diff.removed,
                    "following the served tenants"
                );
            }
            tokio::select! {
                changed = served.changed() => {
                    if changed.is_err() {
                        // Nothing changes them any more.
                        shutdown.clone().wait().await;
                        break;
                    }
                }
                _ = shutdown.clone().wait() => break,
            }
        }
        work.stop_all();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_primary_is_served_first_and_kept_without_its_row() {
        assert_eq!(
            &*ordered("p", names(&["a", "p", "b"])),
            names(&["p", "a", "b"])
        );
        assert_eq!(&*ordered("p", names(&["a"])), names(&["p", "a"]));
        let live = LiveTenants::new("p", names(&["a", "p"]));
        assert_eq!(&*live.current(), names(&["p", "a"]));
        assert!(!live.take(names(&["p", "a"])), "nothing changed");
        assert!(live.take(names(&["p", "a", "b"])));
        assert!(live.serves("b"));
        assert!(live.take(Vec::new()));
        assert_eq!(&*live.current(), names(&["p"]));
    }

    #[test]
    fn work_starts_for_an_added_tenant_stops_for_a_removed_one_and_is_kept_otherwise() {
        let mut work = PerTenant::default();
        let mut started = Vec::new();
        let diff = work.follow(&names(&["p", "a"]), |tenant, _| started.push(tenant));
        assert_eq!(started, names(&["p", "a"]));
        assert_eq!(diff.added, names(&["p", "a"]));
        let signal_of = |work: &PerTenant, tenant: &str| {
            work.running
                .iter()
                .find(|(running, _)| running == tenant)
                .map(|(_, signal)| signal.clone())
                .unwrap()
        };
        let (p, a) = (signal_of(&work, "p"), signal_of(&work, "a"));

        // `a` removed and `b` added: `b` starts, `a` stops, `p` runs on.
        started.clear();
        let diff = work.follow(&names(&["p", "b"]), |tenant, _| started.push(tenant));
        assert_eq!(started, names(&["b"]));
        assert_eq!(
            diff,
            Diff {
                added: names(&["b"]),
                removed: names(&["a"])
            }
        );
        assert!(a.is_shutting_down(), "the removed tenant's work is stopped");
        assert!(!p.is_shutting_down(), "the unchanged tenant's work runs on");
        assert_eq!(work.running(), names(&["p", "b"]));
        let b = signal_of(&work, "b");

        // Nothing changed: nothing starts or stops.
        started.clear();
        let diff = work.follow(&names(&["p", "b"]), |tenant, _| started.push(tenant));
        assert!(started.is_empty());
        assert_eq!(diff, Diff::default());
        assert!(!p.is_shutting_down() && !b.is_shutting_down());

        // `a` back: it starts with a signal of its own.
        work.follow(&names(&["p", "b", "a"]), |tenant, _| started.push(tenant));
        assert_eq!(started, names(&["a"]));
        assert!(!signal_of(&work, "a").is_shutting_down());

        work.stop_all();
        assert!(p.is_shutting_down() && b.is_shutting_down());
        assert!(work.running().is_empty());
    }

    #[tokio::test]
    async fn supervised_work_follows_the_set_and_stops_on_shutdown() {
        use std::sync::Mutex;
        let live = LiveTenants::new("p", Vec::new());
        let started: Arc<Mutex<Vec<(String, ShutdownSignal)>>> = Arc::default();
        let shutdown = ShutdownSignal::new();
        let record = started.clone();
        let task = supervise_with(
            live.subscribe(),
            "test",
            shutdown.clone(),
            move |tenant, signal| record.lock().unwrap().push((tenant, signal)),
        );
        let wait_for = |count: usize| {
            let started = started.clone();
            async move {
                while started.lock().unwrap().len() < count {
                    tokio::task::yield_now().await;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), wait_for(1))
            .await
            .unwrap();
        live.take(names(&["p", "a"]));
        tokio::time::timeout(std::time::Duration::from_secs(5), wait_for(2))
            .await
            .unwrap();
        let a = started.lock().unwrap()[1].clone();
        assert_eq!(a.0, "a");
        live.take(names(&["p"]));
        tokio::time::timeout(std::time::Duration::from_secs(5), a.1.clone().wait())
            .await
            .expect("the removed tenant's work is stopped");
        let p = started.lock().unwrap()[0].1.clone();
        assert!(!p.is_shutting_down());
        shutdown.trigger();
        task.await.unwrap();
        assert!(p.is_shutting_down());
    }

    #[test]
    fn a_tenant_is_named_by_letters_digits_dashes_and_underscores() {
        for good in ["a", "tenant_1", "4f9a2c0d-8e7b", &"x".repeat(128)] {
            assert!(valid_id(good), "{good}");
        }
        for bad in ["", "a:b", "a b", "a/b", "ü", &"x".repeat(129)] {
            assert!(!valid_id(bad), "{bad}");
        }
    }
}
