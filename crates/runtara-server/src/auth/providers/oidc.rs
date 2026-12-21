use std::sync::Arc;

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderName, header};

use crate::auth::{
    AuthContext, AuthMethod, JwtConfig,
    jwks::JwksCache,
    jwt_validator,
    provider::{AuthError, AuthProvider, AuthProviderKind, EmailVouchPolicy},
};

/// Validates incoming JWTs against a JWKS, issuer, and optional audience. The caller acts
/// for the tenant the request names (else the primary, if configured), if this process serves it.
pub struct OidcProvider {
    jwt_config: JwtConfig,
    jwks_cache: Arc<JwksCache>,
    tenant_id: Option<String>,
    /// Optional custom request header holding a raw proxy-signed JWT (e.g.
    /// `x-goog-iap-jwt-assertion`, `cf-access-jwt-assertion`). `None` reads
    /// `Authorization` (stripping an optional `Bearer ` prefix).
    token_header: Option<HeaderName>,
    /// Opt-in (`OAUTH2_TRUST_JWT_EMAIL=true`): allow invitation acceptance to vouch
    /// using the verified JWT's `email` claim instead of calling OIDC `userinfo`.
    trust_jwt_email: bool,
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
            token_header: None,
            trust_jwt_email: false,
        }
    }

    /// Read raw JWTs exclusively from `header` instead of `Authorization`.
    pub fn with_token_header(mut self, header: HeaderName) -> Self {
        self.token_header = (header != header::AUTHORIZATION).then_some(header);
        self
    }

    /// Trust the verified JWT's `email` claim during invitation acceptance.
    pub fn with_trust_jwt_email(mut self, trust: bool) -> Self {
        self.trust_jwt_email = trust;
        self
    }
}

#[async_trait]
impl AuthProvider for OidcProvider {
    async fn authenticate(
        &self,
        headers: &HeaderMap,
        requested_tenant: Option<&str>,
    ) -> Result<AuthContext, AuthError> {
        let token = match &self.token_header {
            None => {
                let auth_header = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(AuthError::MissingToken)?;

                let token = auth_header.strip_prefix("Bearer ").unwrap_or(auth_header);
                if token.is_empty() {
                    return Err(AuthError::EmptyToken);
                }
                token
            }
            Some(header_name) => {
                let mut values = headers.get_all(header_name).iter();
                let first = values.next().ok_or(AuthError::MissingToken)?;
                if values.next().is_some() {
                    tracing::warn!(
                        header = %header_name,
                        "Rejected request with multiple values for OAUTH2_TOKEN_HEADER"
                    );
                    return Err(AuthError::InvalidToken);
                }
                let raw = first.to_str().map_err(|_| AuthError::InvalidToken)?.trim();
                if raw.is_empty() {
                    return Err(AuthError::EmptyToken);
                }
                raw
            }
        };

        let kid = jwt_validator::extract_kid(token).map_err(|e| {
            tracing::debug!(error = %e, "JWT header extraction failed");
            AuthError::InvalidToken
        })?;

        let cached_key = self.jwks_cache.get_key(&kid).await.ok_or_else(|| {
            tracing::warn!(kid = %kid, "Unknown signing key");
            AuthError::InvalidToken
        })?;

        let claims =
            jwt_validator::validate_token(token, &cached_key, &self.jwt_config).map_err(|e| {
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
            // Role is read from the tenant's members, not the JWT — populated by the auth
            // middleware's membership lookup.
            role: None,
            // A JWT is the user themselves, not a narrowable credential: no scope to apply.
            api_key_scope: crate::authz::ApiKeyScope::Full,
            jti: claims.jti,
            email: claims.email,
            email_verified: claims.email_verified,
            name: claims.name,
            issuer: claims.iss,
        })
    }

    fn kind(&self) -> AuthProviderKind {
        AuthProviderKind::Oidc
    }

    fn also_reads(&self) -> Vec<HeaderName> {
        self.token_header.clone().into_iter().collect()
    }

    fn vouch_policy(&self) -> EmailVouchPolicy {
        if self.trust_jwt_email {
            EmailVouchPolicy::JwtClaim {
                // Proxy-signed headers (GCP IAP, Cloudflare Access) omit `email_verified`;
                // standard Authorization OIDC tokens must explicitly assert `email_verified: true`.
                require_verified_claim: self.token_header.is_none(),
            }
        } else if self.token_header.is_some() {
            EmailVouchPolicy::Disabled
        } else {
            EmailVouchPolicy::OidcUserinfo
        }
    }
}
