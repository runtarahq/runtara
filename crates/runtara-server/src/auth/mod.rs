pub mod jwks;
pub mod jwt_validator;
pub mod presented;
pub mod provider;
pub mod providers;

use std::sync::Arc;

use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::authz::{ApiKeyScope, Role};

pub use provider::{
    AuthCapabilities, AuthError, AuthProvider, AuthProviderKind, AuthProviders, EmailVouchPolicy,
};

/// JWT configuration consumed by `OidcProvider`. Parsed in the provider factory; other
/// modes ignore these fields entirely.
#[derive(Debug, Clone)]
pub struct JwtConfig {
    pub jwks_uri: String,
    pub issuer: String,
    pub audience: Option<String>,
    /// When true, a JWT that *omits* the `aud` claim is rejected (in addition to the
    /// default present-but-must-match behavior). Only set on the MCP provider when the
    /// strict flag `RUNTARA_MCP_REQUIRE_AUDIENCE` is on — which already guarantees
    /// `audience` is `Some`. Off (default) everywhere else, including the whole API path,
    /// so a missing `aud` keeps today's lax pass-through. See SYN-522.
    pub require_audience_present: bool,
}

/// Authentication context inserted into request extensions after successful auth.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthContext {
    pub org_id: String,
    pub user_id: String,
    pub auth_method: AuthMethod,
    /// Caller's role in this tenant, from the tenant's members ([`crate::members`]); set by
    /// the provider in the modes without an identity provider. `None` only for trusted
    /// in-process calls. A token never carries the role.
    pub role: Option<Role>,
    /// How much of `role` this credential may actually exercise. [`ApiKeyScope::Full`] for JWTs
    /// and for every unscoped API key — the scope narrows an API key's inherited role and can
    /// never widen it. Enforced in [`crate::middleware::authorization`] ahead of the role gate,
    /// and inherited by MCP tool calls, which run their in-process API calls under a clone of
    /// this context.
    #[serde(default)]
    pub api_key_scope: ApiKeyScope,
    /// Token identity (`jti` claim / API-key token id). Key for the revocation denylist.
    pub jti: Option<String>,
    /// Identity claims passed through from the JWT, for logging and the `/me` response.
    pub email: Option<String>,
    /// Whether the identity provider marked `email` as verified in the JWT (`None` when the
    /// issuer omits the claim, e.g. GCP IAP / Cloudflare Access). Used by `OAUTH2_TRUST_JWT_EMAIL`
    /// to refuse explicitly unverified emails (`Some(false)`).
    #[serde(default)]
    pub email_verified: Option<bool>,
    pub name: Option<String>,
    /// The JWT's issuer. With the subject it is the caller's identity; one deployment
    /// trusts one issuer, so membership is keyed by the subject alone.
    #[serde(default)]
    pub issuer: Option<String>,
}

impl AuthContext {
    /// Construct an `AuthContext` with no enriched identity (no role, jti, email or
    /// name). Used by non-JWT auth paths and trusted internal callers; the JWT path
    /// builds the struct directly so it can thread the token claims.
    pub fn new(org_id: String, user_id: String, auth_method: AuthMethod) -> Self {
        Self {
            org_id,
            user_id,
            auth_method,
            role: None,
            api_key_scope: ApiKeyScope::Full,
            jti: None,
            email: None,
            email_verified: None,
            name: None,
            issuer: None,
        }
    }
}

/// How the request was authenticated.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum AuthMethod {
    Jwt,
    ApiKey,
    /// No per-request auth was performed inside RUNTARA — request was either trusted
    /// unconditionally (`local`) or trusted because it arrived through a reverse proxy
    /// that terminated auth upstream (`trust_proxy`).
    Unauthenticated,
}

impl AuthMethod {
    /// Stable lowercase identifier for structured logs and metric attributes. Kept distinct
    /// from the `Debug` form so log/metric consumers have a contract that does not move with
    /// the enum's `derive(Debug)` output.
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMethod::Jwt => "jwt",
            AuthMethod::ApiKey => "api_key",
            AuthMethod::Unauthenticated => "unauthenticated",
        }
    }
}

/// Shared authentication state passed to the middleware. The middleware handles the
/// in-process bypass and the API-key fast path, then defers to `provider` for
/// everything else.
#[derive(Clone)]
pub struct AuthState {
    /// Which way in this state authenticates callers of.
    pub door: presented::Door,
    pub provider: Arc<dyn AuthProvider>,
    pub pool: PgPool,
    /// Valkey, where a tenant's status is read from. `None` when it is not configured.
    pub valkey: Option<ConnectionManager>,
}

#[cfg(test)]
mod tests {
    use super::AuthMethod;

    #[test]
    fn auth_method_as_str_is_stable() {
        // Structured logs and metric attributes depend on these exact strings; they must not
        // drift with the enum's derived Debug form.
        assert_eq!(AuthMethod::Jwt.as_str(), "jwt");
        assert_eq!(AuthMethod::ApiKey.as_str(), "api_key");
        assert_eq!(AuthMethod::Unauthenticated.as_str(), "unauthenticated");
    }
}
