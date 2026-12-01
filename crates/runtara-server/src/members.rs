// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who belongs to a tenant, and with which role: the tenant's
//! `workspace_members` rows. The identity provider says who a caller is;
//! these rows say what they may do here. Only the engine writes them.

use sqlx::PgPool;

use crate::authz::Role;

/// `user_id`'s role in `tenant`, read in the tenant's scope. `None` when they
/// are not a member, or no longer one.
pub async fn role_of(
    pool: &PgPool,
    tenant: &str,
    user_id: &str,
) -> Result<Option<Role>, sqlx::Error> {
    let tenant_owned = tenant.to_owned();
    let user_id = user_id.to_owned();
    let pool = pool.clone();
    let role: Option<String> =
        runtara_store_postgres::tenant_scope::scoped(tenant_owned.clone(), async move {
            sqlx::query_scalar(
                "SELECT role FROM workspace_members \
             WHERE org_id = $1 AND user_id = $2 AND removed_at IS NULL",
            )
            .bind(&tenant_owned)
            .bind(&user_id)
            .fetch_optional(&pool)
            .await
        })
        .await?;
    Ok(role.as_deref().and_then(Role::from_wire))
}

/// A tenant the caller belongs to, as the tenant picker shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MyTenant {
    pub id: String,
    pub name: Option<String>,
    pub role: Role,
}

/// Every tenant `user_id` is a member of, with their role and the tenant's
/// name. The one read across tenants, for the caller's own subject: it runs
/// in the platform's scope, so only the engine asks it.
pub async fn tenants_of(pool: &PgPool, user_id: &str) -> Result<Vec<MyTenant>, sqlx::Error> {
    let user_id = user_id.to_owned();
    let pool = pool.clone();
    let rows: Vec<(String, String, Option<String>)> =
        runtara_store_postgres::tenant_scope::system(async move {
            sqlx::query_as(
                "SELECT m.org_id, m.role, w.name FROM workspace_members m \
                 LEFT JOIN workspaces w ON w.org_id = m.org_id \
                 WHERE m.user_id = $1 AND m.removed_at IS NULL \
                 ORDER BY COALESCE(w.name, m.org_id), m.org_id",
            )
            .bind(&user_id)
            .fetch_all(&pool)
            .await
        })
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, role, name)| {
            Role::from_wire(&role).map(|role| MyTenant { id, name, role })
        })
        .collect())
}
