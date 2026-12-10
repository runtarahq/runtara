//! The tenants a caller may act in: `GET /api/runtime/me/tenants`, and the
//! MCP `list_workspaces` tool, which answers the same.

use serde_json::{Value, json};

use crate::auth::{AuthContext, AuthMethod, AuthProviderKind, AuthState};

/// The caller's tenants could not be read; the caller is told to retry.
#[derive(Debug)]
pub struct MembershipUnavailable;

/// The tenants `auth` may act in, with their name and the caller's role in
/// each: a signed-in user's memberships, read by the engine. Any other caller
/// (an API key, or a provider without members) has one tenant, the one it
/// authenticated for, and is never answered about another.
pub async fn of_caller(
    auth_state: &AuthState,
    engine: &dyn crate::engine::Engine,
    auth: AuthContext,
) -> Result<Vec<Value>, MembershipUnavailable> {
    let by_membership =
        auth.auth_method == AuthMethod::Jwt && auth_state.provider.kind() == AuthProviderKind::Oidc;
    if !by_membership {
        return Ok(vec![only(&auth)]);
    }
    let mut tenants = engine.my_tenants(auth).await.map_err(|error| {
        tracing::warn!(%error, "listing the caller's tenants failed");
        MembershipUnavailable
    })?;
    // Where a provisioning plane says which tenants are ready, only those are offered.
    if crate::config::tenant_status_required() {
        let manager = auth_state.valkey.as_ref().ok_or(MembershipUnavailable)?;
        let mut ready = Vec::with_capacity(tenants.len());
        for tenant in tenants {
            match crate::valkey::auth::tenant_is_ready(manager, &tenant.id).await {
                Ok(true) => ready.push(tenant),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(tenant_id = %tenant.id, %error, "tenant status lookup failed");
                    return Err(MembershipUnavailable);
                }
            }
        }
        tenants = ready;
    }
    Ok(tenants.into_iter().map(|tenant| json!(tenant)).collect())
}

/// The one tenant a caller that is not answered by membership acts in.
pub fn only(auth: &AuthContext) -> Value {
    json!({ "id": auth.org_id, "name": null, "role": auth.role.map(|r| r.as_str()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_answered_with_its_own_tenant_only() {
        let mut auth = AuthContext::new("acme".into(), "auth0|u".into(), AuthMethod::ApiKey);
        auth.role = Some(crate::authz::Role::Admin);
        assert_eq!(
            only(&auth),
            json!({ "id": "acme", "name": null, "role": "admin" })
        );
    }
}
