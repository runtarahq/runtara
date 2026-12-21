// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tenant rows and per-tenant limits in PostgreSQL (`tenants`).
//!
//! Writes fire the PostgreSQL `tenants_notify` trigger on
//! [`crate::limits::CHANNEL`], which running `runtara-server` instances follow
//! live.

use std::collections::HashMap;

use sqlx::{PgPool, Row};

use crate::limits::{Limit, TenantLimits};

/// Whether `id` can name a tenant: 1 to 128 of `[A-Za-z0-9_-]`, which the
/// table also enforces.
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Validates `id` as a tenant identifier.
pub fn check(id: &str) -> Result<(), String> {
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

/// What [`set`] changes of a tenant's row: each limit named, to a value or to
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
     compilations_per_hour, workflow_calls_per_minute, \
     max_workflows, max_api_keys, oauth_apps";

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

/// Removes `id`, keeping its data; false when it was not there. When `primary`
/// is `Some(primary)` and matches `id`, removal is refused because a
/// single-tenant or primary-pinned server answers for it wherever a request
/// names no tenant.
pub async fn remove(pool: &PgPool, id: &str, primary: Option<&str>) -> Result<bool, String> {
    if primary == Some(id) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_tenant_ids() {
        assert!(valid_id("acme"));
        assert!(valid_id("0f3a9c-1_2"));
        assert!(!valid_id(""));
        assert!(!valid_id("bad/id"));
        assert!(!valid_id(&"a".repeat(129)));
        assert!(check("acme").is_ok());
        assert!(check("../etc").is_err());
        assert!(Changes::default().is_empty());
    }
}
