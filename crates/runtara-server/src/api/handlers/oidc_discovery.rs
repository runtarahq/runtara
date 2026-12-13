use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::Instant;

/// Cache for the OIDC discovery response proxied from the authorization server.
pub struct OidcDiscoveryCache {
    cached: RwLock<Option<(String, Instant)>>,
    client: reqwest::Client,
    discovery_url: String,
    ttl: Duration,
}

impl OidcDiscoveryCache {
    pub fn new(issuer_uri: String) -> Self {
        let base = issuer_uri.trim_end_matches('/');
        let discovery_url = format!("{base}/.well-known/openid-configuration");

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("failed to build reqwest client");

        Self {
            cached: RwLock::new(None),
            client,
            discovery_url,
            ttl: Duration::from_secs(3600),
        }
    }

    /// Return the cached discovery document, fetching from upstream if expired or missing.
    pub async fn get_or_fetch(&self) -> Result<String, String> {
        // Fast path: read lock
        {
            let guard = self.cached.read().await;
            if let Some((ref body, fetched_at)) = *guard
                && fetched_at.elapsed() < self.ttl
            {
                return Ok(body.clone());
            }
        }

        // Slow path: write lock with double-check
        let mut guard = self.cached.write().await;
        if let Some((ref body, fetched_at)) = *guard
            && fetched_at.elapsed() < self.ttl
        {
            return Ok(body.clone());
        }

        let res = self
            .client
            .get(&self.discovery_url)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch OIDC discovery: {e}"))?;

        if !res.status().is_success() {
            return Err(format!("OIDC discovery returned status {}", res.status()));
        }

        let body = res
            .text()
            .await
            .map_err(|e| format!("Failed to read OIDC discovery body: {e}"))?;

        *guard = Some((body.clone(), Instant::now()));
        Ok(body)
    }
}

/// Effective OAuth protected-resource env values (`MCP_RESOURCE_URI`,
/// `MCP_RESOURCE_BASE_URL`, `OAUTH2_ISSUER`). Passed explicitly or scoped via
/// `with_test_protected_resource_env` in tests so no test mutates process env.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProtectedResourceEnv {
    pub(crate) resource_uri: Option<String>,
    pub(crate) resource_base_url: Option<String>,
    pub(crate) issuer_uri: Option<String>,
}

impl ProtectedResourceEnv {
    pub(crate) fn from_env() -> Self {
        #[cfg(test)]
        if let Ok(overridden) = TEST_PROTECTED_RESOURCE_ENV.try_with(Clone::clone) {
            return overridden;
        }
        Self {
            resource_uri: non_empty_env("MCP_RESOURCE_URI"),
            resource_base_url: non_empty_env("MCP_RESOURCE_BASE_URL"),
            issuer_uri: non_empty_env("OAUTH2_ISSUER"),
        }
    }

    fn normalized(raw: Option<&str>) -> Option<String> {
        let trimmed = raw?.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn resource_uri(&self) -> Option<String> {
        Self::normalized(self.resource_uri.as_deref())
    }

    fn resource_base_url(&self) -> Option<String> {
        let raw = Self::normalized(self.resource_base_url.as_deref())?;
        let trimmed = raw.trim_end_matches('/');
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn issuer_uri(&self) -> Option<String> {
        Self::normalized(self.issuer_uri.as_deref())
    }
}

#[cfg(test)]
tokio::task_local! {
    static TEST_PROTECTED_RESOURCE_ENV: ProtectedResourceEnv;
}

/// Scope `oidc_discovery`'s protected-resource settings on the current Tokio
/// task so tests run in parallel without mutating process env.
#[cfg(test)]
pub(crate) async fn with_test_protected_resource_env<F: std::future::Future>(
    env: ProtectedResourceEnv,
    work: F,
) -> F::Output {
    TEST_PROTECTED_RESOURCE_ENV.scope(env, work).await
}

fn non_empty_env(name: &str) -> Option<String> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn protected_resource_response(
    resource_uri: String,
    issuer_uri: String,
) -> axum::response::Response {
    let body = json!({
        "resource": resource_uri,
        "authorization_servers": [issuer_uri],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["openid", "profile", "email"]
    });

    (
        [(header::CACHE_CONTROL, "public, max-age=3600")],
        Json(body),
    )
        .into_response()
}

/// Build the RFC 9728 protected-resource metadata URL advertised in
/// `WWW-Authenticate` on MCP 401 responses, or `None` when the matching
/// metadata endpoint is not configured (so the header never points at a 404).
fn mcp_resource_metadata_url_with(
    requested_tenant: Option<&str>,
    env: &ProtectedResourceEnv,
) -> Option<String> {
    env.issuer_uri()?;
    match requested_tenant {
        Some(tenant) if !tenant.is_empty() => {
            let base = env.resource_base_url()?;
            Some(format!(
                "{base}/.well-known/oauth-protected-resource/mcp/{tenant}"
            ))
        }
        None => match env.resource_uri() {
            Some(resource_uri) => {
                let parsed = url::Url::parse(&resource_uri).ok()?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return None;
                }
                let origin = parsed.origin().ascii_serialization();
                if origin == "null" {
                    return None;
                }
                Some(format!("{origin}/.well-known/oauth-protected-resource"))
            }
            // The resource is `{base}/mcp`: its metadata is at the RFC 9728
            // §3.1 path-inserted URL.
            None => Some(format!(
                "{}/.well-known/oauth-protected-resource/mcp",
                env.resource_base_url()?
            )),
        },
        Some(_) => None,
    }
}

/// Build the `WWW-Authenticate` header value for an unauthenticated MCP
/// request (RFC 9728 §5.1, MCP Authorization 2025-06-18), or `None` when
/// protected-resource metadata is not configured for this request.
pub(crate) fn www_authenticate_header(requested_tenant: Option<&str>) -> Option<HeaderValue> {
    www_authenticate_header_with(requested_tenant, &ProtectedResourceEnv::from_env())
}

fn www_authenticate_header_with(
    requested_tenant: Option<&str>,
    env: &ProtectedResourceEnv,
) -> Option<HeaderValue> {
    let url = mcp_resource_metadata_url_with(requested_tenant, env)?;
    if url.contains(['"', '\\']) || url.chars().any(char::is_whitespace) {
        return None;
    }
    HeaderValue::from_str(&format!(r#"Bearer resource_metadata="{url}""#)).ok()
}

/// The MCP resource that names no tenant, `/mcp`: `MCP_RESOURCE_URI` where it
/// is set, else `{MCP_RESOURCE_BASE_URL}/mcp`.
fn root_mcp_resource_uri(env: &ProtectedResourceEnv) -> Option<String> {
    env.resource_uri()
        .or_else(|| Some(format!("{}/mcp", env.resource_base_url()?)))
}

/// GET /.well-known/oauth-protected-resource
/// GET /.well-known/oauth-protected-resource/mcp
///
/// Returns OAuth 2.0 Protected Resource Metadata (RFC 9728) for the MCP
/// resource that names no tenant. Requires `OAUTH2_ISSUER` and either
/// `MCP_RESOURCE_URI` or `MCP_RESOURCE_BASE_URL`; when they are missing the
/// metadata simply doesn't exist for this deployment, so respond 404 instead
/// of panicking the worker (SYN-523).
pub async fn oauth_protected_resource_handler() -> axum::response::Response {
    oauth_protected_resource_with(&ProtectedResourceEnv::from_env())
}

fn oauth_protected_resource_with(env: &ProtectedResourceEnv) -> axum::response::Response {
    let Some(resource_uri) = root_mcp_resource_uri(env) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "OAuth protected resource metadata is not configured (MCP_RESOURCE_URI and MCP_RESOURCE_BASE_URL unset)"})),
        )
            .into_response();
    };
    let Some(issuer_uri) = env.issuer_uri() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "OAuth protected resource metadata is not configured (OAUTH2_ISSUER unset)"})),
        )
            .into_response();
    };

    protected_resource_response(resource_uri, issuer_uri)
}

/// GET /.well-known/oauth-protected-resource/mcp/{tenant}
///
/// Returns per-tenant OAuth 2.0 Protected Resource Metadata (RFC 9728 §3.1
/// path-inserted form) for a served tenant. Unserved tenants and unconfigured
/// deployments (`MCP_RESOURCE_BASE_URL` or `OAUTH2_ISSUER` unset) answer 404.
pub async fn oauth_protected_resource_tenant_handler(
    Path(tenant): Path<String>,
) -> axum::response::Response {
    oauth_protected_resource_for_tenant(&tenant, crate::config::is_served_tenant)
}

pub(crate) fn oauth_protected_resource_for_tenant(
    tenant: &str,
    is_served: impl Fn(&str) -> bool,
) -> axum::response::Response {
    oauth_protected_resource_for_tenant_with(tenant, is_served, &ProtectedResourceEnv::from_env())
}

fn oauth_protected_resource_for_tenant_with(
    tenant: &str,
    is_served: impl Fn(&str) -> bool,
    env: &ProtectedResourceEnv,
) -> axum::response::Response {
    if tenant.is_empty() || !is_served(tenant) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Tenant not found"})),
        )
            .into_response();
    }
    let Some(base_url) = env.resource_base_url() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "OAuth protected resource metadata is not configured (MCP_RESOURCE_BASE_URL unset)"})),
        )
            .into_response();
    };
    let Some(issuer_uri) = env.issuer_uri() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "OAuth protected resource metadata is not configured (OAUTH2_ISSUER unset)"})),
        )
            .into_response();
    };

    protected_resource_response(format!("{base_url}/mcp/{tenant}"), issuer_uri)
}

/// GET /.well-known/openid-configuration
/// GET /.well-known/oauth-authorization-server
///
/// Proxies to the upstream authorization server with 1-hour caching.
pub async fn openid_configuration_handler(
    State(cache): State<Arc<OidcDiscoveryCache>>,
) -> impl IntoResponse {
    match cache.get_or_fetch().await {
        Ok(body) => (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
                (header::CONTENT_TYPE, "application/json".to_string()),
            ],
            body,
        )
            .into_response(),
        Err(_) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "Failed to fetch authorization server metadata"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("parse JSON body")
    }

    #[tokio::test]
    async fn protected_resource_returns_404_when_env_unset() {
        // Regression guard for SYN-523: with MCP_RESOURCE_URI / OAUTH2_ISSUER
        // unset the handler must answer 404 — not panic the worker task.
        let mut env = ProtectedResourceEnv::default();

        let resp = oauth_protected_resource_with(&env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_json(resp).await;
        assert!(body["error"].as_str().unwrap().contains("MCP_RESOURCE_URI"));

        // Partial config (resource set, issuer missing) is still 404.
        env.resource_uri = Some("https://mcp.example.com/mcp".to_string());
        let resp = oauth_protected_resource_with(&env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_json(resp).await;
        assert!(body["error"].as_str().unwrap().contains("OAUTH2_ISSUER"));
    }

    #[tokio::test]
    async fn protected_resource_returns_metadata_when_configured() {
        let env = ProtectedResourceEnv {
            resource_uri: Some("https://mcp.example.com/mcp".to_string()),
            resource_base_url: None,
            issuer_uri: Some("https://idp.example.com/".to_string()),
        };

        let resp = oauth_protected_resource_with(&env);
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["resource"], "https://mcp.example.com/mcp");
        assert_eq!(body["authorization_servers"][0], "https://idp.example.com/");
    }

    #[tokio::test]
    async fn root_protected_resource_derives_from_the_base_url() {
        let mut env = ProtectedResourceEnv {
            resource_uri: None,
            resource_base_url: Some("https://mcp.example.com/".to_string()),
            issuer_uri: Some("https://idp.example.com/".to_string()),
        };

        let resp = oauth_protected_resource_with(&env);
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["resource"], "https://mcp.example.com/mcp");

        // MCP_RESOURCE_URI, where set, still names the resource.
        env.resource_uri = Some("https://other.example.com/mcp".to_string());
        let body = body_json(oauth_protected_resource_with(&env)).await;
        assert_eq!(body["resource"], "https://other.example.com/mcp");

        // Without the issuer there is no metadata.
        env.issuer_uri = None;
        let resp = oauth_protected_resource_with(&env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn per_tenant_protected_resource_returns_metadata_for_served_tenant() {
        let env = ProtectedResourceEnv {
            resource_uri: None,
            resource_base_url: Some("https://mcp.example.com/".to_string()),
            issuer_uri: Some("https://idp.example.com/".to_string()),
        };

        let resp =
            oauth_protected_resource_for_tenant_with("acme", |t| t == "acme" || t == "beta", &env);
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=3600")
        );
        let body = body_json(resp).await;
        assert_eq!(body["resource"], "https://mcp.example.com/mcp/acme");
        assert_eq!(
            body["authorization_servers"],
            json!(["https://idp.example.com/"])
        );
        assert_eq!(body["bearer_methods_supported"], json!(["header"]));
        assert_eq!(
            body["scopes_supported"],
            json!(["openid", "profile", "email"])
        );
    }

    #[tokio::test]
    async fn per_tenant_protected_resource_returns_404_for_unserved_tenant() {
        let env = ProtectedResourceEnv {
            resource_uri: None,
            resource_base_url: Some("https://mcp.example.com".to_string()),
            issuer_uri: Some("https://idp.example.com/".to_string()),
        };

        let resp = oauth_protected_resource_for_tenant_with("other", |t| t == "acme", &env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn per_tenant_protected_resource_returns_404_when_unconfigured() {
        let mut env = ProtectedResourceEnv::default();

        let resp = oauth_protected_resource_for_tenant_with("acme", |_| true, &env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        env.resource_base_url = Some("https://mcp.example.com".to_string());
        let resp = oauth_protected_resource_for_tenant_with("acme", |_| true, &env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        env.resource_base_url = Some("   ".to_string());
        env.issuer_uri = Some("https://idp.example.com/".to_string());
        let resp = oauth_protected_resource_for_tenant_with("acme", |_| true, &env);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn www_authenticate_header_follows_configuration() {
        let mut env = ProtectedResourceEnv::default();

        assert!(www_authenticate_header_with(Some("acme"), &env).is_none());
        assert!(www_authenticate_header_with(None, &env).is_none());

        env.resource_base_url = Some("https://mcp.example.com/".to_string());
        // Still absent without OAUTH2_ISSUER.
        assert!(www_authenticate_header_with(Some("acme"), &env).is_none());

        env.issuer_uri = Some("https://idp.example.com/".to_string());
        assert_eq!(
            www_authenticate_header_with(Some("acme"), &env)
                .unwrap()
                .to_str()
                .unwrap(),
            r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp/acme""#
        );
        // Without MCP_RESOURCE_URI, a request naming no tenant points at
        // the metadata of `{base}/mcp`.
        assert_eq!(
            www_authenticate_header_with(None, &env)
                .unwrap()
                .to_str()
                .unwrap(),
            r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp""#
        );

        env.resource_uri = Some("https://mcp.example.com/mcp".to_string());
        assert_eq!(
            www_authenticate_header_with(None, &env)
                .unwrap()
                .to_str()
                .unwrap(),
            r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource""#
        );
    }
}
