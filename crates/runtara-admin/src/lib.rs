// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lightweight administration library for runtara deployments:
//!
//! - [`tenants`] and [`limits`]: served tenant rows and operational limits in
//!   the `tenants` table (which notifies running servers over PostgreSQL
//!   `LISTEN/NOTIFY`).
//! - [`members`] and [`role`]: platform member seating and invitations, scoped
//!   to each tenant's row-level security context inside each transaction so
//!   callers need neither superuser nor `BYPASSRLS`.
//! - [`audit`]: local per-tenant `audit_events` recording.
//! - [`oauth_apps`] and [`seal`]: platform OAuth app registration and tenant
//!   seal key destruction over `runtara-connections` and `seal`.

pub mod audit;
pub mod limits;
pub mod members;
pub mod oauth_apps;
pub mod role;
pub mod seal;
pub mod tenants;

/// Bind PostgreSQL row-level security to `tenant` for the lifetime of `tx`
/// (`is_local = true`), so non-superuser roles without `BYPASSRLS` or
/// `runtara_system` membership can safely administer a single tenant's rows
/// under `FORCE ROW LEVEL SECURITY` without leaking state across pooled
/// connections.
pub(crate) async fn set_tenant_scope(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config('runtara.tenant_id', $1, true), \
                set_config('runtara.all_tenants', 'off', true)",
    )
    .bind(tenant)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
