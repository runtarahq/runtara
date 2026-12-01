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
