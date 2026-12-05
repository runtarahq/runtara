// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants this server serves, kept in its database (`tenants`), as the
//! host adds and removes them with `runtara-server tenants`.
//!
//! They are read when the server starts: a tenant added or removed is served,
//! or no longer, from the next start. On an empty table the first start adds
//! the primary tenant (`TENANT_ID`), so a new install serves it with nothing
//! else to do. Removing a tenant keeps its data.

use sqlx::PgPool;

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
