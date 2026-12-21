use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::json;

use crate::auth::AuthContext;

/// Which auth provider is in use. Also governs the bind-address safety check at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthProviderKind {
    /// Validates JWTs via OIDC discovery / JWKS. Default.
    Oidc,
    /// No authentication inside RUNTARA — single-user airgapped deploy. Requires loopback bind.
    Local,
    /// Trusts a reverse proxy that has already terminated auth. Requires loopback bind.
    TrustProxy,
}

impl AuthProviderKind {
    /// Providers that disable in-process auth and therefore require a loopback listener.
    pub fn requires_loopback(self) -> bool {
        matches!(self, AuthProviderKind::Local | AuthProviderKind::TrustProxy)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AuthProviderKind::Oidc => "oidc",
            AuthProviderKind::Local => "local",
            AuthProviderKind::TrustProxy => "trust_proxy",
        }
    }
}

/// Errors an `AuthProvider` may return. Converts to a JSON response for the middleware.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("Missing Authorization header")]
    MissingToken,

    #[error("Empty bearer token")]
    EmptyToken,

    #[error("Invalid or expired token")]
    InvalidToken,

    #[error("Tenant '{0}' is not authorized for this runtime")]
    TenantMismatch(String),

    #[error("This server has no primary tenant; name a tenant in the request path")]
    TenantRequired,
}

impl AuthError {
    pub fn into_http_response(self) -> Response {
        let (status, error, message) = match &self {
            AuthError::MissingToken => (
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "Missing Authorization header".to_string(),
            ),
            AuthError::EmptyToken => (
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "Empty bearer token".to_string(),
            ),
            AuthError::InvalidToken => (
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "Invalid or expired token".to_string(),
            ),
            AuthError::TenantMismatch(id) => (
                StatusCode::FORBIDDEN,
                "Tenant mismatch",
                format!("The provided tenant '{id}' is not authorized for this runtime"),
            ),
            AuthError::TenantRequired => (
                StatusCode::BAD_REQUEST,
                "Tenant required",
                "This server has no primary tenant; name a tenant in the request path".to_string(),
            ),
        };
        (status, Json(json!({ "error": error, "message": message }))).into_response()
    }
}

/// How the engine verifies a caller's email when accepting a workspace invitation
/// (`POST /api/runtime/invitations/accept`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmailVouchPolicy {
    /// Standard OIDC: ask the issuer's `userinfo` endpoint using the
    /// `Authorization` bearer token presented by the caller.
    #[default]
    OidcUserinfo,
    /// Trust the verified JWT's `email` claim (`OAUTH2_TRUST_JWT_EMAIL=true`),
    /// requiring `auth_method == AuthMethod::Jwt`.
    ///
    /// When `require_verified_claim` is `true` (standard `Authorization` OIDC),
    /// the JWT must carry `email_verified: true`, matching `userinfo` strength.
    /// When `false` (custom proxy `OAUTH2_TOKEN_HEADER` such as GCP IAP or
    /// Cloudflare Access, whose JWTs omit `email_verified`), an absent claim is
    /// accepted while explicit `email_verified: false` is still refused.
    JwtClaim { require_verified_claim: bool },
    /// Invitations cannot be vouched in this auth configuration (e.g. `local`,
    /// `trust_proxy`, or `oidc` with a custom `OAUTH2_TOKEN_HEADER` and
    /// `OAUTH2_TRUST_JWT_EMAIL` disabled).
    Disabled,
}

/// Auth provider properties exposed to API handlers (`/me`, `/people`, invitations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthCapabilities {
    pub kind: AuthProviderKind,
    pub invitations_supported: bool,
    pub vouch_policy: EmailVouchPolicy,
}

impl AuthCapabilities {
    /// Default capabilities for `kind` (standard OIDC supports invitations via `userinfo`;
    /// `local` and `trust_proxy` do not).
    pub fn for_kind(kind: AuthProviderKind) -> Self {
        let vouch_policy = match kind {
            AuthProviderKind::Oidc => EmailVouchPolicy::OidcUserinfo,
            AuthProviderKind::Local | AuthProviderKind::TrustProxy => EmailVouchPolicy::Disabled,
        };
        Self {
            kind,
            invitations_supported: vouch_policy != EmailVouchPolicy::Disabled,
            vouch_policy,
        }
    }
}

/// A pluggable auth backend. Implementations inspect the incoming request headers and
/// either return a validated `AuthContext` or an error; the surrounding middleware is
/// responsible for the in-process bypass and the API-key fast path.
#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// `requested_tenant` is the tenant the request names (`/api/runtime/{tenant}/…`,
    /// `/mcp/{tenant}`), always one this process serves; `None` when it names none.
    async fn authenticate(
        &self,
        headers: &HeaderMap,
        requested_tenant: Option<&str>,
    ) -> Result<AuthContext, AuthError>;

    fn kind(&self) -> AuthProviderKind;

    /// The headers it authenticates by, other than `Authorization`. They are
    /// what an engine in another process is handed to verify a caller itself.
    fn also_reads(&self) -> Vec<axum::http::HeaderName> {
        Vec::new()
    }

    /// How the engine vouches for a caller's email during invitation acceptance.
    fn vouch_policy(&self) -> EmailVouchPolicy {
        AuthCapabilities::for_kind(self.kind()).vouch_policy
    }

    /// Capabilities exposed to API handlers (`/me`, `/people`, invitation routes).
    fn capabilities(&self) -> AuthCapabilities {
        let vouch_policy = self.vouch_policy();
        AuthCapabilities {
            kind: self.kind(),
            invitations_supported: vouch_policy != EmailVouchPolicy::Disabled,
            vouch_policy,
        }
    }
}

/// A pair of providers built from the environment: one for the public API and one for MCP.
///
/// In `oidc` mode the two providers may differ (separate audience validation for API vs MCP);
/// in `local` and `trust_proxy` modes both handles refer to the same `Arc`.
#[derive(Clone)]
pub struct AuthProviders {
    pub api: Arc<dyn AuthProvider>,
    pub mcp: Arc<dyn AuthProvider>,
    pub kind: AuthProviderKind,
    /// The JWKS cache backing `oidc` mode, so readiness can be reported. `None` in the modes
    /// that validate no signatures and therefore have nothing to load.
    jwks_cache: Option<Arc<crate::auth::jwks::JwksCache>>,
}

impl AuthProviders {
    /// Whether this process can actually validate the tokens it will be presented.
    ///
    /// In `oidc` mode that means the JWKS cache holds at least one signing key; an empty cache
    /// rejects every token regardless of how well-formed it is, which is indistinguishable
    /// from a healthy server to anything that only checks whether the port answers. The other
    /// modes verify no signatures, so they are always ready.
    pub async fn is_ready(&self) -> bool {
        match &self.jwks_cache {
            Some(cache) => cache.is_ready().await,
            None => true,
        }
    }

    /// Capabilities derived from the API auth provider.
    pub fn capabilities(&self) -> AuthCapabilities {
        self.api.capabilities()
    }

    /// Extra credential-bearing headers (beyond `Authorization`) that must be marked
    /// sensitive before `TraceLayer` or debug formatting sees a request.
    pub fn sensitive_headers(&self) -> Vec<axum::http::HeaderName> {
        if self.kind != AuthProviderKind::Oidc {
            return Vec::new();
        }
        let mut headers = self.api.also_reads();
        for h in self.mcp.also_reads() {
            if !headers.contains(&h) {
                headers.push(h);
            }
        }
        headers
    }
}

impl AuthProviders {
    /// Read `AUTH_PROVIDER` and build the matching providers. Panics on unknown values or
    /// missing required env vars (OIDC mode); this mirrors the fail-fast behavior the
    /// server uses for other required configuration.
    pub async fn from_env(tenant_id: Option<String>) -> Self {
        let provider_name = std::env::var("AUTH_PROVIDER").unwrap_or_else(|_| "oidc".to_string());
        match provider_name.as_str() {
            "oidc" => Self::oidc_from_env(tenant_id).await,
            "local" => {
                let tenant_id = tenant_id.unwrap_or_else(|| {
                    panic!(
                        "AUTH_PROVIDER=local requires TENANT_ID and cannot run in primary-less \
                         multi-tenant mode (RUNTARA_MULTI_TENANT=true)"
                    )
                });
                Self::local(tenant_id)
            }
            "trust_proxy" | "trust-proxy" => {
                let tenant_id = tenant_id.unwrap_or_else(|| {
                    panic!(
                        "AUTH_PROVIDER=trust_proxy requires TENANT_ID and cannot run in \
                         primary-less multi-tenant mode (RUNTARA_MULTI_TENANT=true)"
                    )
                });
                Self::trust_proxy_from_env(tenant_id)
            }
            other => panic!(
                "Unknown AUTH_PROVIDER value: '{other}'. \
                 Must be one of: oidc, local, trust_proxy"
            ),
        }
    }

    async fn oidc_from_env(tenant_id: Option<String>) -> Self {
        Self::oidc_from_lookup(tenant_id, |k| std::env::var(k).ok()).await
    }

    async fn oidc_from_lookup(
        tenant_id: Option<String>,
        get: impl Fn(&str) -> Option<String>,
    ) -> Self {
        use crate::auth::providers::OidcProvider;

        let jwks_uri = get("OAUTH2_JWKS_URI").expect("OAUTH2_JWKS_URI must be set");
        let issuer = get("OAUTH2_ISSUER").expect("OAUTH2_ISSUER must be set");
        let api_audience = get("OAUTH2_AUDIENCE")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mcp_audience = get("OAUTH2_MCP_AUDIENCE")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        // Optional custom header for proxy-signed JWTs (e.g. X-Goog-IAP-JWT-Assertion,
        // Cf-Access-Jwt-Assertion). Unset or "authorization" keeps the default
        // `Authorization: Bearer <jwt>` path.
        let token_header: Option<axum::http::HeaderName> = get("OAUTH2_TOKEN_HEADER")
            .map(|raw| raw.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .and_then(|name| {
                let parsed = axum::http::HeaderName::from_bytes(name.as_bytes())
                    .unwrap_or_else(|e| panic!("Invalid OAUTH2_TOKEN_HEADER '{name}': {e}"));
                (parsed != axum::http::header::AUTHORIZATION).then_some(parsed)
            });
        // Opt-in: trust the verified JWT's `email` claim for invitation acceptance
        // (for proxies like GCP IAP or Cloudflare Access that have no OIDC userinfo endpoint).
        let trust_jwt_email = get("OAUTH2_TRUST_JWT_EMAIL")
            .map(|v| {
                let trimmed = v.trim();
                trimmed.eq_ignore_ascii_case("true") || trimmed == "1"
            })
            .unwrap_or(false);
        // Opt-in strict MCP audience enforcement (SYN-523). Default OFF so existing
        // deployments keep today's lax behavior: audience validation is simply skipped
        // when OAUTH2_MCP_AUDIENCE is unset. When the flag is set, an unset audience is
        // a fatal misconfiguration — fail fast like the JWKS/issuer expect()s above.
        let require_mcp_audience = get("RUNTARA_MCP_REQUIRE_AUDIENCE")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        if api_audience.is_none() {
            if let Some(ref header) = token_header {
                panic!(
                    "OAUTH2_TOKEN_HEADER is set to '{header}' but OAUTH2_AUDIENCE is not set. \
                     Proxy-signed JWT issuers (such as GCP IAP and Cloudflare Access) share a \
                     global issuer/JWKS across backends, so OAUTH2_AUDIENCE must be pinned."
                );
            }
            tracing::warn!(
                "OAUTH2_AUDIENCE unset — API JWT audience validation disabled; \
                 any valid token from this issuer is accepted on the API"
            );
        }
        // When `OAUTH2_TOKEN_HEADER` is set (e.g. GCP IAP / Cloudflare Access), `/mcp`
        // shares the same global issuer and sits on the same listener, so leaving MCP
        // audience validation open would let a token from another backend hit `/mcp`.
        // Unless `OAUTH2_MCP_AUDIENCE` is explicitly set (or `RUNTARA_MCP_REQUIRE_AUDIENCE`
        // demands an explicit MCP audience), pin `/mcp` to `OAUTH2_AUDIENCE`.
        let effective_mcp_audience = if mcp_audience.is_none() {
            if require_mcp_audience {
                panic!(
                    "RUNTARA_MCP_REQUIRE_AUDIENCE is enabled but OAUTH2_MCP_AUDIENCE is not set. \
                     Set OAUTH2_MCP_AUDIENCE to the MCP resource audience (the token `aud` MCP \
                     clients request), or unset RUNTARA_MCP_REQUIRE_AUDIENCE to keep lax mode."
                );
            }
            if let Some(ref header) = token_header {
                tracing::info!(
                    header = %header,
                    "OAUTH2_MCP_AUDIENCE unset with OAUTH2_TOKEN_HEADER — pinning /mcp JWT audience to OAUTH2_AUDIENCE"
                );
                api_audience.clone()
            } else {
                tracing::warn!(
                    "OAUTH2_MCP_AUDIENCE unset — MCP JWT audience validation disabled; \
                     any valid token from this issuer is accepted on /mcp"
                );
                None
            }
        } else {
            mcp_audience
        };
        if let Some(ref header) = token_header
            && !trust_jwt_email
        {
            tracing::info!(
                header = %header,
                "OAUTH2_TOKEN_HEADER is set without OAUTH2_TRUST_JWT_EMAIL=true; \
                 workspace invitations are disabled (seat members with `runtara-server members add` \
                 or enable OAUTH2_TRUST_JWT_EMAIL=true if your proxy verifies emails)"
            );
        }

        // `new` arms the background refresher itself — it has to exist before the first
        // fetch, so that a failed one can still be recovered.
        let jwks_cache = crate::auth::jwks::JwksCache::new(jwks_uri.clone()).await;

        let mut api_provider = OidcProvider::new(
            crate::auth::JwtConfig {
                jwks_uri: jwks_uri.clone(),
                issuer: issuer.clone(),
                audience: api_audience,
                // Standard OIDC API path preserves pre-SYN-522 behavior; custom proxy JWT
                // headers (e.g. GCP IAP / Cloudflare Access) always require `aud` to be present.
                require_audience_present: token_header.is_some(),
            },
            jwks_cache.clone(),
            tenant_id.clone(),
        )
        .with_trust_jwt_email(trust_jwt_email);
        if let Some(ref header) = token_header {
            api_provider = api_provider.with_token_header(header.clone());
        }
        let api = Arc::new(api_provider) as Arc<dyn AuthProvider>;

        let mut mcp_provider = OidcProvider::new(
            crate::auth::JwtConfig {
                jwks_uri,
                issuer,
                audience: effective_mcp_audience,
                // Strict MCP posture (SYN-522): when RUNTARA_MCP_REQUIRE_AUDIENCE is on
                // (which already forced OAUTH2_MCP_AUDIENCE to be Some above), reject a
                // token that omits `aud`. Also always require `aud` when a custom proxy
                // token header is configured (pinned to OAUTH2_MCP_AUDIENCE or OAUTH2_AUDIENCE).
                require_audience_present: require_mcp_audience || token_header.is_some(),
            },
            jwks_cache.clone(),
            tenant_id,
        )
        .with_trust_jwt_email(trust_jwt_email);
        if let Some(header) = token_header {
            mcp_provider = mcp_provider.with_token_header(header);
        }
        let mcp = Arc::new(mcp_provider) as Arc<dyn AuthProvider>;

        Self {
            api,
            mcp,
            kind: AuthProviderKind::Oidc,
            jwks_cache: Some(jwks_cache),
        }
    }

    fn local(tenant_id: String) -> Self {
        use crate::auth::providers::LocalProvider;

        let provider = Arc::new(LocalProvider::new(tenant_id)) as Arc<dyn AuthProvider>;
        Self {
            api: provider.clone(),
            mcp: provider,
            kind: AuthProviderKind::Local,
            jwks_cache: None,
        }
    }

    fn trust_proxy_from_env(tenant_id: String) -> Self {
        Self::trust_proxy_from_lookup(tenant_id, |k| std::env::var(k).ok())
    }

    fn trust_proxy_from_lookup(tenant_id: String, get: impl Fn(&str) -> Option<String>) -> Self {
        use crate::auth::providers::TrustProxyProvider;

        let header_name =
            get("TRUST_PROXY_USER_HEADER").unwrap_or_else(|| "x-forwarded-user".to_string());
        let provider =
            Arc::new(TrustProxyProvider::new(tenant_id, header_name)) as Arc<dyn AuthProvider>;
        Self {
            api: provider.clone(),
            mcp: provider,
            kind: AuthProviderKind::TrustProxy,
            jwks_cache: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(provider: Arc<dyn AuthProvider>, kind: AuthProviderKind) -> Self {
        Self {
            api: provider.clone(),
            mcp: provider,
            kind,
            jwks_cache: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oidc_from_env_panics_when_strict_audience_flag_set_without_audience() {
        // SYN-523 strict mode: RUNTARA_MCP_REQUIRE_AUDIENCE=1 with no
        // OAUTH2_MCP_AUDIENCE must fail fast at startup. The panic fires
        // before the JWKS fetch, so dummy URIs never see the network.
        let err = match tokio::spawn(AuthProviders::oidc_from_lookup(
            Some("org_test".to_string()),
            |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("http://127.0.0.1:1/".to_string()),
                "RUNTARA_MCP_REQUIRE_AUDIENCE" => Some("1".to_string()),
                _ => None,
            },
        ))
        .await
        {
            Err(join_err) => join_err,
            Ok(_) => panic!("oidc_from_lookup must panic in strict mode"),
        };
        assert!(err.is_panic(), "expected a panic, got {err:?}");
        let payload = err.into_panic();
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .expect("panic payload is a string");
        assert!(
            msg.contains("OAUTH2_MCP_AUDIENCE"),
            "panic message must name the missing var, got: {msg}"
        );
    }

    /// Startup must survive an unreachable JWKS endpoint.
    ///
    /// This is the wiring the unit tests in `auth::jwks` cannot reach: they prove the cache
    /// retries, but `oidc_from_env` is what the server actually calls at boot, and it used to
    /// take the whole process down with it. `start_paused` lets the real 30s startup budget
    /// elapse against tokio's clock instead of the wall.
    #[tokio::test(start_paused = true)]
    async fn oidc_from_env_survives_an_unreachable_jwks_endpoint() {
        // Port 1 refuses immediately — an endpoint that is reachably broken, as in a boot race.
        let providers = match tokio::spawn(AuthProviders::oidc_from_lookup(
            Some("org_test".to_string()),
            |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("http://127.0.0.1:1/".to_string()),
                _ => None,
            },
        ))
        .await
        {
            Ok(providers) => providers,
            Err(e) => panic!("startup must not die when JWKS is unreachable, but it did: {e:?}"),
        };

        assert_eq!(providers.kind, AuthProviderKind::Oidc);

        // ...and it must report itself UNREADY rather than quietly serving as if it could
        // validate tokens. This is the signal that distinguishes it from a healthy process.
        assert!(
            !providers.is_ready().await,
            "a process with no signing keys must not report ready"
        );
    }

    /// The modes that verify no signatures have no JWKS to load, so readiness must not gate on
    /// one — otherwise a local or trust_proxy deployment would report unready forever.
    #[tokio::test]
    async fn signature_less_providers_are_always_ready() {
        for providers in [
            AuthProviders::local("org_test".to_string()),
            AuthProviders::trust_proxy_from_lookup("org_test".to_string(), |_| None),
        ] {
            assert!(
                providers.is_ready().await,
                "{:?} verifies no signatures and has nothing to load",
                providers.kind
            );
        }
    }

    #[tokio::test]
    async fn oidc_from_lookup_panics_when_custom_token_header_lacks_audience() {
        let err = match tokio::spawn(AuthProviders::oidc_from_lookup(
            Some("org_test".to_string()),
            |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("https://cloud.google.com/iap".to_string()),
                "OAUTH2_TOKEN_HEADER" => Some("x-goog-iap-jwt-assertion".to_string()),
                _ => None,
            },
        ))
        .await
        {
            Err(join_err) => join_err,
            Ok(_) => panic!("custom token header without OAUTH2_AUDIENCE must panic"),
        };
        assert!(err.is_panic());
        let payload = err.into_panic();
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .expect("panic payload");
        assert!(msg.contains("OAUTH2_AUDIENCE"), "got: {msg}");
    }

    #[tokio::test]
    async fn oidc_from_lookup_panics_on_invalid_token_header_name() {
        let err = match tokio::spawn(AuthProviders::oidc_from_lookup(
            Some("org_test".to_string()),
            |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("https://cloud.google.com/iap".to_string()),
                "OAUTH2_AUDIENCE" => Some("/projects/123/global/backendServices/456".to_string()),
                "OAUTH2_TOKEN_HEADER" => Some("bad header name".to_string()),
                _ => None,
            },
        ))
        .await
        {
            Err(join_err) => join_err,
            Ok(_) => panic!("invalid header name must panic"),
        };
        assert!(err.is_panic());
    }

    #[tokio::test(start_paused = true)]
    async fn oidc_custom_token_header_sets_also_reads_sensitive_headers_and_vouch_policy() {
        let without_trust =
            AuthProviders::oidc_from_lookup(Some("org_test".to_string()), |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("https://cloud.google.com/iap".to_string()),
                "OAUTH2_AUDIENCE" => Some("/projects/123/global/backendServices/456".to_string()),
                "OAUTH2_TOKEN_HEADER" => Some("X-Goog-IAP-JWT-Assertion".to_string()),
                _ => None,
            })
            .await;
        let expected = vec![axum::http::HeaderName::from_static(
            "x-goog-iap-jwt-assertion",
        )];
        assert_eq!(without_trust.api.also_reads(), expected);
        assert_eq!(without_trust.mcp.also_reads(), expected);
        assert_eq!(without_trust.sensitive_headers(), expected);
        assert_eq!(
            without_trust.capabilities().vouch_policy,
            EmailVouchPolicy::Disabled
        );
        assert!(!without_trust.capabilities().invitations_supported);

        let with_trust =
            AuthProviders::oidc_from_lookup(Some("org_test".to_string()), |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("https://cloud.google.com/iap".to_string()),
                "OAUTH2_AUDIENCE" => Some("/projects/123/global/backendServices/456".to_string()),
                "OAUTH2_TOKEN_HEADER" => Some("x-goog-iap-jwt-assertion".to_string()),
                "OAUTH2_TRUST_JWT_EMAIL" => Some("true".to_string()),
                _ => None,
            })
            .await;
        assert_eq!(
            with_trust.capabilities().vouch_policy,
            EmailVouchPolicy::JwtClaim {
                require_verified_claim: false
            }
        );
        assert!(with_trust.capabilities().invitations_supported);

        // Standard Authorization OIDC with OAUTH2_TRUST_JWT_EMAIL=true must still
        // require `email_verified: true` (matching userinfo strength).
        let standard_trust =
            AuthProviders::oidc_from_lookup(Some("org_test".to_string()), |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("http://127.0.0.1:1/".to_string()),
                "OAUTH2_TRUST_JWT_EMAIL" => Some("true".to_string()),
                _ => None,
            })
            .await;
        assert_eq!(
            standard_trust.capabilities().vouch_policy,
            EmailVouchPolicy::JwtClaim {
                require_verified_claim: true
            }
        );

        // Explicit "Authorization" normalizes to default behavior.
        let default_hdr =
            AuthProviders::oidc_from_lookup(Some("org_test".to_string()), |k| match k {
                "OAUTH2_JWKS_URI" => Some("http://127.0.0.1:1/jwks.json".to_string()),
                "OAUTH2_ISSUER" => Some("http://127.0.0.1:1/".to_string()),
                "OAUTH2_TOKEN_HEADER" => Some("Authorization".to_string()),
                _ => None,
            })
            .await;
        assert!(default_hdr.api.also_reads().is_empty());
        assert!(default_hdr.sensitive_headers().is_empty());
        assert_eq!(
            default_hdr.capabilities().vouch_policy,
            EmailVouchPolicy::OidcUserinfo
        );
    }
}
