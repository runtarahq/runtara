// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants this server serves, kept in its database (`tenants`), as the
//! host adds and removes them with `runtara-server tenants`.
//!
//! They are read when the server starts: a tenant added or removed is served,
//! or no longer, from the next start. On an empty table the first start adds
//! the primary tenant (`TENANT_ID`), so a new install serves it with nothing
//! else to do. Removing a tenant keeps its data.
//!
//! Each tenant's row also holds its limits ([`crate::limits`]), set with
//! `runtara-server tenants set`; a running server applies a change as the
//! table announces it.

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

/// Removes `id`, keeping its data; false when it was not there.
pub async fn remove(pool: &PgPool, id: &str) -> Result<bool, String> {
    let removed = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|error| format!("removing tenant '{id}': {error}"))?;
    Ok(removed.rows_affected() == 1)
}

/// The tenants to serve from this start, `primary` first. An empty table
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

#[cfg(test)]
mod tests {
    use super::*;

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
