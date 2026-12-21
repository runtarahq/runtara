//! Integration tests for `OidcProvider` — end-to-end JWKS fetch + signature
//! verification + tenant enforcement, using `wiremock` as a stand-in IdP and a
//! freshly generated RSA keypair for signing.

use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::RsaPrivateKey;
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use runtara_server::auth::{
    AuthProvider, JwtConfig, jwks::JwksCache, provider::AuthError, providers::OidcProvider,
};

struct TestIdp {
    server: MockServer,
    encoding_key: EncodingKey,
    kid: String,
    issuer: String,
}

impl TestIdp {
    async fn start() -> Self {
        let server = MockServer::start().await;
        let kid = "test-kid".to_string();

        let mut rng = rand::thread_rng();
        let private_key = RsaPrivateKey::new(&mut rng, 2048).expect("rsa keygen");
        let pem = private_key
            .to_pkcs1_pem(rsa::pkcs1::LineEnding::LF)
            .expect("pkcs1 pem")
            .to_string();
        let encoding_key = EncodingKey::from_rsa_pem(pem.as_bytes()).expect("encoding key");

        let public = private_key.to_public_key();
        let n = URL_SAFE_NO_PAD.encode(public.n().to_bytes_be());
        let e = URL_SAFE_NO_PAD.encode(public.e().to_bytes_be());

        let jwks = json!({
            "keys": [{
                "kty": "RSA",
                "use": "sig",
                "alg": "RS256",
                "kid": kid,
                "n": n,
                "e": e,
            }]
        });

        Mock::given(method("GET"))
            .and(path("/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&jwks))
            .mount(&server)
            .await;

        let issuer = format!("{}/", server.uri());
        Self {
            server,
            encoding_key,
            kid,
            issuer,
        }
    }

    fn jwks_uri(&self) -> String {
        format!("{}/jwks.json", self.server.uri())
    }

    fn sign(&self, claims: &serde_json::Value) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.kid.clone());
        encode(&header, claims, &self.encoding_key).expect("sign jwt")
    }

    fn sign_with_kid(&self, claims: &serde_json::Value, kid: &str) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        encode(&header, claims, &self.encoding_key).expect("sign jwt")
    }
}

async fn build_provider(idp: &TestIdp, tenant_id: &str) -> OidcProvider {
    build_provider_with_audience(idp, tenant_id, None).await
}

async fn build_provider_with_audience(
    idp: &TestIdp,
    tenant_id: &str,
    audience: Option<&str>,
) -> OidcProvider {
    build_provider_full(idp, tenant_id, audience, false).await
}

async fn build_provider_full(
    idp: &TestIdp,
    tenant_id: &str,
    audience: Option<&str>,
    require_audience_present: bool,
) -> OidcProvider {
    let jwks_cache = JwksCache::new(idp.jwks_uri()).await;
    OidcProvider::new(
        JwtConfig {
            jwks_uri: idp.jwks_uri(),
            issuer: idp.issuer.clone(),
            audience: audience.map(str::to_string),
            require_audience_present,
        },
        jwks_cache,
        Some(tenant_id.to_string()),
    )
}

fn bearer(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    headers
}

#[tokio::test]
async fn accepts_valid_token_with_matching_tenant() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.user_id, "user-1");
}

#[tokio::test]
async fn rejects_missing_authorization_header() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    match provider.authenticate(&HeaderMap::new(), None).await {
        Err(AuthError::MissingToken) => {}
        other => panic!("expected MissingToken, got {other:?}"),
    }
}

#[tokio::test]
async fn rejects_empty_bearer_token() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    let mut headers = HeaderMap::new();
    headers.insert("Authorization", "Bearer ".parse().unwrap());
    match provider.authenticate(&headers, None).await {
        Err(AuthError::EmptyToken) => {}
        other => panic!("expected EmptyToken, got {other:?}"),
    }
}

#[tokio::test]
async fn rejects_token_signed_with_unknown_kid() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    let token = idp.sign_with_kid(
        &json!({
            "sub": "user-1",
            "iss": idp.issuer,
            "exp": chrono::Utc::now().timestamp() + 3600,
        }),
        "unknown-kid",
    );

    match provider.authenticate(&bearer(&token), None).await {
        Err(AuthError::InvalidToken) => {}
        other => panic!("expected InvalidToken, got {other:?}"),
    }
}

#[tokio::test]
async fn rejects_expired_token() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    // jsonwebtoken allows 60s of clock skew by default; sign an obviously-expired
    // token to land safely past the leeway window.
    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() - 3600,
    }));

    match provider.authenticate(&bearer(&token), None).await {
        Err(AuthError::InvalidToken) => {}
        other => panic!("expected InvalidToken for expired token, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_token_with_namespaced_claims() {
    // Auth0 may emit custom claims only under the namespaced key. runtara normalizes them,
    // so a token carrying `https://runtara.io/jti` authenticates exactly like a raw one.
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "https://runtara.io/jti": "jti-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.user_id, "user-1");
}

// ── Audience matrix (SYN-523: MCP JWT audience posture) ─────────────────

const MCP_AUDIENCE: &str = "https://mcp.syncmyorders.com/mcp";

#[tokio::test]
async fn accepts_token_with_matching_audience() {
    // Audience configured (OAUTH2_MCP_AUDIENCE posture) + token carrying the
    // matching `aud` → an AuthContext is produced.
    let idp = TestIdp::start().await;
    let provider = build_provider_with_audience(&idp, "org_123", Some(MCP_AUDIENCE)).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "aud": MCP_AUDIENCE,
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.user_id, "user-1");
}

#[tokio::test]
async fn rejects_token_with_wrong_audience() {
    let idp = TestIdp::start().await;
    let provider = build_provider_with_audience(&idp, "org_123", Some(MCP_AUDIENCE)).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "aud": "https://some-other-api.example.com",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    match provider.authenticate(&bearer(&token), None).await {
        Err(AuthError::InvalidToken) => {}
        other => panic!("expected InvalidToken for wrong audience, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_token_without_aud_claim_even_when_audience_configured() {
    // Documents today's actual behavior (not an endorsement): jsonwebtoken
    // only compares `aud` when the claim is present — a token *omitting*
    // `aud` entirely passes even with an audience configured. Only a
    // present-but-wrong `aud` is rejected (see rejects_token_with_wrong_audience).
    // If this test starts failing, audience enforcement was tightened —
    // update the SYN-523 posture docs accordingly.
    let idp = TestIdp::start().await;
    let provider = build_provider_with_audience(&idp, "org_123", Some(MCP_AUDIENCE)).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
}

#[tokio::test]
async fn rejects_token_without_aud_claim_under_strict_audience() {
    // SYN-522 strict posture: RUNTARA_MCP_REQUIRE_AUDIENCE on (which guarantees an
    // audience is configured) makes the `aud` claim mandatory. A token that omits `aud`
    // entirely — accepted under the lax default, see
    // accepts_token_without_aud_claim_even_when_audience_configured — is now rejected,
    // closing the fail-open.
    let idp = TestIdp::start().await;
    let provider = build_provider_full(&idp, "org_123", Some(MCP_AUDIENCE), true).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    match provider.authenticate(&bearer(&token), None).await {
        Err(AuthError::InvalidToken) => {}
        other => panic!("expected InvalidToken for missing aud under strict mode, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_token_with_correct_aud_under_strict_audience() {
    // The strict flag only adds a presence requirement; a token carrying the correct
    // `aud` still authenticates.
    let idp = TestIdp::start().await;
    let provider = build_provider_full(&idp, "org_123", Some(MCP_AUDIENCE), true).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "aud": MCP_AUDIENCE,
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.user_id, "user-1");
}

#[tokio::test]
async fn accepts_token_with_any_audience_when_unconfigured() {
    // Documents today's lax default: with no audience configured
    // (OAUTH2_MCP_AUDIENCE unset), any valid token from the issuer is
    // accepted regardless of its `aud`. The startup warn in
    // `oidc_from_env` exists precisely because of this posture.
    let idp = TestIdp::start().await;
    let provider = build_provider_with_audience(&idp, "org_123", None).await;

    let token = idp.sign(&json!({
        "sub": "user-1",
        "aud": "https://an-audience-nobody-asked-for.example.com",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
}

#[tokio::test]
async fn a_token_acts_for_the_requested_tenant() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;
    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider
        .authenticate(&bearer(&token), Some("org_123"))
        .await
        .unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.issuer.as_deref(), Some(idp.issuer.as_str()));

    // Naming no tenant, it acts for the primary.
    let ctx = provider.authenticate(&bearer(&token), None).await.unwrap();
    assert_eq!(ctx.org_id, "org_123");
}

#[tokio::test]
async fn a_request_for_a_tenant_this_process_does_not_serve_is_refused() {
    let idp = TestIdp::start().await;
    let provider = build_provider(&idp, "org_123").await;
    let token = idp.sign(&json!({
        "sub": "user-1",
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    match provider
        .authenticate(&bearer(&token), Some("org_other"))
        .await
    {
        Err(AuthError::TenantMismatch(id)) => assert_eq!(id, "org_other"),
        other => panic!("expected TenantMismatch, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_token_with_audience_array_for_requested_tenant_under_strict_audience() {
    // Auth0 emits `aud` as an array `[mcp_audience, userinfo_endpoint]` when
    // `openid` is requested. Strict MCP audience enforcement must accept any
    // token whose `aud` array contains `OAUTH2_MCP_AUDIENCE`.
    let idp = TestIdp::start().await;
    let provider = build_provider_full(&idp, "org_123", Some(MCP_AUDIENCE), true).await;

    let token = idp.sign(&json!({
        "sub": "auth0|user-1",
        "aud": [MCP_AUDIENCE, format!("{}userinfo", idp.issuer)],
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    let ctx = provider
        .authenticate(&bearer(&token), Some("org_123"))
        .await
        .unwrap();
    assert_eq!(ctx.org_id, "org_123");
    assert_eq!(ctx.user_id, "auth0|user-1");
}

#[tokio::test]
async fn rejects_token_with_non_matching_audience_array_under_strict_audience() {
    let idp = TestIdp::start().await;
    let provider = build_provider_full(&idp, "org_123", Some(MCP_AUDIENCE), true).await;

    let token = idp.sign(&json!({
        "sub": "auth0|user-1",
        "aud": ["https://api.example.com", format!("{}userinfo", idp.issuer)],
        "iss": idp.issuer,
        "exp": chrono::Utc::now().timestamp() + 3600,
    }));

    match provider
        .authenticate(&bearer(&token), Some("org_123"))
        .await
    {
        Err(AuthError::InvalidToken) => {}
        other => panic!("expected InvalidToken for wrong aud array, got {other:?}"),
    }
}

#[tokio::test]
async fn authorization_server_discovery_proxy_works_behind_tenant_stripper() {
    use axum::{Router, body::Body, http::Request, routing::get};
    use runtara_server::api::handlers::oidc_discovery::{
        OidcDiscoveryCache, openid_configuration_handler,
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    let idp = TestIdp::start().await;
    let discovery_doc = json!({
        "issuer": idp.issuer,
        "authorization_endpoint": format!("{}authorize", idp.issuer),
        "token_endpoint": format!("{}oauth/token", idp.issuer),
        "registration_endpoint": format!("{}oidc/register", idp.issuer),
        "code_challenge_methods_supported": ["S256", "plain"],
    });
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&discovery_doc))
        .mount(&idp.server)
        .await;

    let cache = Arc::new(OidcDiscoveryCache::new(idp.issuer.clone()));
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(openid_configuration_handler),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(openid_configuration_handler),
        )
        .with_state(cache);
    let app = tower::Layer::layer(
        &tower::util::MapRequestLayer::new(
            runtara_server::middleware::tenant_path::strip_tenant_segment::<Body>,
        ),
        app,
    );

    for uri in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/openid-configuration",
    ] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK, "GET {uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["issuer"], idp.issuer);
        assert_eq!(
            body["registration_endpoint"],
            format!("{}oidc/register", idp.issuer)
        );
    }
}
