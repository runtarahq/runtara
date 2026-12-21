use std::sync::Arc;

use async_trait::async_trait;
use axum::http::HeaderMap;

use crate::auth::{
    AuthContext, AuthMethod, JwtConfig,
    jwks::JwksCache,
    jwt_validator,
    provider::{AuthError, AuthProvider, AuthProviderKind},
};

/// Validates incoming JWTs against a JWKS, issuer, and optional audience. The caller acts
/// for the tenant the request names (else the primary, if configured), if this process serves it.
pub struct OidcProvider {
    jwt_config: JwtConfig,
    jwks_cache: Arc<JwksCache>,
    tenant_id: Option<String>,
}

impl OidcProvider {
    pub fn new(
        jwt_config: JwtConfig,
        jwks_cache: Arc<JwksCache>,
        tenant_id: Option<String>,
    ) -> Self {
        Self {
            jwt_config,
            jwks_cache,
            tenant_id,
        }
    }
}

#[async_trait]
impl AuthProvider for OidcProvider {
    async fn authenticate(
        &self,
        headers: &HeaderMap,
        requested_tenant: Option<&str>,
    ) -> Result<AuthContext, AuthError> {
        let auth_header = headers
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .ok_or(AuthError::MissingToken)?;

        let token = auth_header.strip_prefix("Bearer ").unwrap_or(auth_header);
        if token.is_empty() {
            return Err(AuthError::EmptyToken);
        }

        let kid = jwt_validator::extract_kid(token).map_err(|e| {
            tracing::debug!(error = %e, "JWT header extraction failed");
            AuthError::InvalidToken
        })?;

        let decoding_key = self.jwks_cache.get_key(&kid).await.ok_or_else(|| {
            tracing::warn!(kid = %kid, "Unknown signing key");
            AuthError::InvalidToken
        })?;

        let claims = jwt_validator::validate_token(token, &decoding_key, &self.jwt_config)
            .map_err(|e| {
                tracing::debug!(error = %e, "JWT validation failed");
                AuthError::InvalidToken
            })?;

        // The tenant is the one the request names, else the primary when
        // configured: whether the caller may act there is its members' to say,
        // not the token's.
        let org_id = match requested_tenant {
            Some(tenant) => {
                if self.tenant_id.as_deref() != Some(tenant)
                    && !crate::config::is_served_tenant(tenant)
                {
                    return Err(AuthError::TenantMismatch(tenant.to_owned()));
                }
                tenant.to_owned()
            }
            None => self.tenant_id.clone().unwrap_or_default(),
        };

        Ok(AuthContext {
            org_id,
            user_id: claims.sub.unwrap_or_default(),
            auth_method: AuthMethod::Jwt,
            // Role is read from the tenant's Valkey, not the JWT — populated by the auth
            // middleware's membership lookup.
            role: None,
            // A JWT is the user themselves, not a narrowable credential: no scope to apply.
            api_key_scope: crate::authz::ApiKeyScope::Full,
            jti: claims.jti,
            email: claims.email,
            name: claims.name,
            issuer: claims.iss,
        })
    }

    fn kind(&self) -> AuthProviderKind {
        AuthProviderKind::Oidc
    }
}
