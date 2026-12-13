//! OAuth flows started without a browser, which a member confirms in the
//! console, against real Postgres and Valkey and a wiremock provider.
//!
//! - A link flow (an API key or an MCP tool) completes at the provider with no
//!   cookie; the connection then waits as `PENDING_CONFIRMATION`, and its
//!   tokens are held where nothing that makes requests finds them.
//! - Only a member at the console may confirm or reject, within 15 minutes of
//!   the callback; rejecting, or the time running out, drops the tokens and
//!   revokes them at the provider.
//!
//! Own binary: sets the loopback egress allowlist (read-once env).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use runtara_connections::CallerChannel;
use runtara_connections::config::{EveryTenant, OAuthOptions};
use runtara_connections::oauth_callback_router;
use runtara_connections::service::oauth::{OAuthError, StartBinding};
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod oauth_support;
mod pg_support;
mod valkey_support;
use oauth_support::*;

fn unique_conn(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

async fn post(api: &Router, uri: &str) -> (StatusCode, Value) {
    post_json(api, uri, None).await
}

async fn post_json(api: &Router, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    let response = api
        .clone()
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert!(
        response.headers().get(header::SET_COOKIE).is_none(),
        "{uri}: no cookie"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn get(api: &Router, uri: &str) -> Value {
    let response = api
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// A connection with a revocation endpoint, and the provider's mocks: the
/// token endpoint answers `code-1`, and revocation is expected `revocations`
/// times.
async fn revocable(fixture: &Fixture, id: &str, revocations: u64) -> MockServer {
    let provider = MockServer::start().await;
    provider_issuing(&provider, "code-1", "at-pending").await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .and(body_string_contains("rt-at-pending"))
        .respond_with(ResponseTemplate::new(200))
        .expect(revocations)
        .mount(&provider)
        .await;
    let mut params = params(&provider, Some("tenantless"));
    params["revocation_url"] = json!(format!("{}/oauth/revoke", provider.uri()));
    fixture.insert(id, "acme", params).await;
    provider
}

/// Start a link flow as an API key and complete it at the tenant-less
/// callback, with no cookie: the connection is left pending.
async fn link_and_return(fixture: &Fixture, id: &str) {
    let (status, link) = post(
        &api_as(fixture, "acme", CallerChannel::ApiKey),
        &format!("/connections/{id}/oauth/link"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    assert!(link["expiresAt"].is_string());
    let url = link["authorizationUrl"].as_str().unwrap();
    let state = query_param(url, "state").unwrap();
    let callbacks = oauth_callback_router(fixture.config(Arc::new(EveryTenant)));
    let response = call_back(
        &callbacks,
        &format!("/callback?code=code-1&state={state}"),
        None,
    )
    .await;
    assert_eq!(
        response.headers()[header::LOCATION],
        format!("https://app.example.com/ui/oauth-complete.html?result=pending&connection={id}")
    );
}

/// A member's decision on connection `id`'s pending authorization, the one
/// the console shows now.
async fn decide(fixture: &Fixture, channel: CallerChannel, id: &str, decision: &str) -> StatusCode {
    let pending_id = fixture
        .service()
        .pending_confirmation("acme", id)
        .await
        .unwrap()
        .map(|pending| pending.id)
        .unwrap_or_default();
    post_json(
        &api_as(fixture, "acme", channel),
        &format!("/connections/{id}/oauth/{decision}"),
        Some(json!({ "pendingId": pending_id })),
    )
    .await
    .0
}

/// Move a pending connection's deadline into the past.
async fn expire(fixture: &Fixture, id: &str) {
    sqlx::query(
        "UPDATE connection_data_entity SET connection_parameters = jsonb_set(\
         connection_parameters, '{pending_oauth,pending_until}', '\"2020-01-01T00:00:00Z\"') \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_link_flow_waits_unusable_until_a_member_confirms() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("confirm");
    let provider = revocable(&fixture, &conn_id, 0).await;
    link_and_return(&fixture, &conn_id).await;

    let (stored, status) = fixture.stored(&conn_id).await;
    assert_eq!(status, "PENDING_CONFIRMATION");
    for live in ["access_token", "refresh_token", "authorized_at"] {
        assert!(stored.get(live).is_none(), "{live} is held apart: {stored}");
    }
    // Sealed as the provider issued it, even while it waits.
    assert!(runtara_connections::sealed::is_sealed(
        &stored["pending_oauth"]["fields"]["access_token"]
    ));
    assert!(
        !runtara_connections::sealed::testing::without_sealed(&stored)
            .to_string()
            .contains("at-pending"),
        "{stored}"
    );

    // Nothing that makes requests with the connection finds a token.
    let mut headers = HashMap::new();
    let resolved = runtara_connections::auth::provider_auth::resolve_connection_auth(
        "acme",
        &conn_id,
        "http_oauth2_authorization_code",
        &stored,
        &mut headers,
        &runtara_connections::events::ConnectionEvents::default(),
        &fixture.sealed,
    )
    .await;
    assert!(resolved.is_err(), "a pending connection resolves no auth");
    assert!(
        !headers.values().any(|value| value.contains("at-pending")),
        "{headers:?}"
    );

    // The console shows who started it and until when, without a secret.
    let pending = get(
        &api_for(&fixture, "acme"),
        &format!("/connections/{conn_id}/oauth/pending"),
    )
    .await;
    assert_eq!(pending["pending"]["startedBy"], "api_key:user-1");
    let until =
        chrono::DateTime::parse_from_rfc3339(pending["pending"]["pendingUntil"].as_str().unwrap())
            .unwrap();
    let left = until
        .signed_duration_since(chrono::Utc::now())
        .num_seconds();
    assert!((14 * 60..=15 * 60).contains(&left), "{left}");
    assert!(!pending.to_string().contains("at-pending"), "{pending}");

    // Neither an API key nor an MCP client may confirm.
    for channel in [CallerChannel::ApiKey, CallerChannel::Mcp] {
        for decision in ["confirm", "reject"] {
            assert_eq!(
                decide(&fixture, channel, &conn_id, decision).await,
                StatusCode::FORBIDDEN,
                "{channel:?} {decision}"
            );
        }
    }
    assert_eq!(fixture.stored(&conn_id).await.1, "PENDING_CONFIRMATION");

    // A decision names the authorization it is for.
    let (status, _) = post_json(
        &api_for(&fixture, "acme"),
        &format!("/connections/{conn_id}/oauth/confirm"),
        Some(json!({ "pendingId": "not-this-one" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Any member who may edit connections may.
    assert_eq!(
        decide(&fixture, CallerChannel::Member, &conn_id, "confirm").await,
        StatusCode::OK
    );
    let (stored, status) = fixture.stored(&conn_id).await;
    assert_eq!(status, "ACTIVE");
    assert_eq!(
        fixture.access_token("acme", &conn_id, &provider).await,
        "at-pending"
    );
    assert!(runtara_connections::sealed::is_sealed(
        &stored["refresh_token"]
    ));
    assert!(stored.get("pending_oauth").is_none());

    // Nothing is left to confirm.
    assert_eq!(
        decide(&fixture, CallerChannel::Member, &conn_id, "confirm").await,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn rejecting_drops_and_revokes_the_tokens() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("reject");
    let provider = revocable(&fixture, &conn_id, 1).await;
    link_and_return(&fixture, &conn_id).await;

    assert_eq!(
        decide(&fixture, CallerChannel::Member, &conn_id, "reject").await,
        StatusCode::OK
    );
    let (stored, status) = fixture.stored(&conn_id).await;
    assert_ne!(status, "PENDING_CONFIRMATION");
    assert_ne!(status, "ACTIVE");
    assert!(stored.get("pending_oauth").is_none());
    assert!(stored.get("access_token").is_none());
    provider.verify().await;
}

#[tokio::test]
async fn confirming_after_fifteen_minutes_is_refused_and_drops_the_tokens() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("expired");
    let provider = revocable(&fixture, &conn_id, 1).await;
    link_and_return(&fixture, &conn_id).await;
    expire(&fixture, &conn_id).await;

    assert_eq!(
        decide(&fixture, CallerChannel::Member, &conn_id, "confirm").await,
        StatusCode::GONE
    );
    let (stored, status) = fixture.stored(&conn_id).await;
    assert_ne!(status, "ACTIVE");
    assert!(stored.get("pending_oauth").is_none());
    assert!(stored.get("access_token").is_none());
    provider.verify().await;
}

#[tokio::test]
async fn the_sweep_drops_only_expired_authorizations() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let late = unique_conn("late");
    let fresh_id = unique_conn("fresh");
    let expired = revocable(&fixture, &late, 1).await;
    let fresh = revocable(&fixture, &fresh_id, 0).await;
    link_and_return(&fixture, &late).await;
    link_and_return(&fixture, &fresh_id).await;
    expire(&fixture, &late).await;

    // Only the tenants a process serves are swept.
    assert_eq!(
        fixture
            .service()
            .expire_pending(&["beta".to_string()])
            .await
            .unwrap(),
        0
    );
    assert_eq!(fixture.stored(&late).await.1, "PENDING_CONFIRMATION");
    assert_eq!(
        fixture
            .service()
            .expire_pending(&["acme".to_string()])
            .await
            .unwrap(),
        1
    );
    assert_ne!(fixture.stored(&late).await.1, "PENDING_CONFIRMATION");
    assert_eq!(fixture.stored(&fresh_id).await.1, "PENDING_CONFIRMATION");
    expired.verify().await;
    fresh.verify().await;
}

#[tokio::test]
async fn a_reconnection_keeps_the_old_tokens_until_confirmed() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("reconn");
    let provider = MockServer::start().await;
    provider_issuing(&provider, "code-1", "at-new").await;
    let mut params = params(&provider, Some("tenantless"));
    params["access_token"] = json!("at-old");
    fixture.insert(&conn_id, "acme", params).await;
    sqlx::query("UPDATE connection_data_entity SET status = 'ACTIVE' WHERE id = $1")
        .bind(&conn_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    link_and_return(&fixture, &conn_id).await;

    assert_eq!(
        fixture.access_token("acme", &conn_id, &provider).await,
        "at-old"
    );
    let service = fixture.service();
    let pending = service
        .pending_confirmation("acme", &conn_id)
        .await
        .unwrap()
        .unwrap();
    service
        .confirm("acme", &conn_id, &pending.id)
        .await
        .unwrap();
    assert_eq!(
        fixture.access_token("acme", &conn_id, &provider).await,
        "at-new"
    );

    // Rejecting a later reconnection restores the status it had.
    provider_issuing(&provider, "code-2", "at-newer").await;
    let flow = service
        .start(
            &conn_id,
            "acme",
            StartBinding::Confirm {
                started_by: "mcp:user-1".into(),
            },
        )
        .await
        .unwrap();
    service
        .complete("acme", &flow.state, "code-2", &HashMap::new(), None)
        .await
        .unwrap();
    let pending = service
        .pending_confirmation("acme", &conn_id)
        .await
        .unwrap()
        .unwrap();
    service.reject("acme", &conn_id, &pending.id).await.unwrap();
    let (_, status) = fixture.stored(&conn_id).await;
    assert_eq!(status, "ACTIVE");
    assert_eq!(
        fixture.access_token("acme", &conn_id, &provider).await,
        "at-new"
    );
}

#[tokio::test]
async fn a_flows_binding_is_fixed_when_it_starts() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("binding");
    let provider = MockServer::start().await;
    provider_issuing(&provider, "code-1", "at-1").await;
    fixture
        .insert(&conn_id, "acme", params(&provider, Some("tenantless")))
        .await;
    let service = fixture.service();

    // A browser flow stays one: without its cookie it is refused, not left
    // pending for someone to confirm.
    let flow = service
        .start(&conn_id, "acme", StartBinding::Browser)
        .await
        .unwrap();
    assert!(matches!(
        service
            .complete("acme", &flow.state, "code-1", &HashMap::new(), None)
            .await,
        Err(OAuthError::BrowserMismatch)
    ));
    // A link flow stays one: a cookie does not make it active.
    let flow = service
        .start(
            &conn_id,
            "acme",
            StartBinding::Confirm {
                started_by: "api_key:user-1".into(),
            },
        )
        .await
        .unwrap();
    assert!(flow.browser_nonce.is_none());
    let completed = service
        .complete("acme", &flow.state, "code-1", &HashMap::new(), Some("any"))
        .await
        .unwrap();
    assert!(completed.pending_confirmation);
}

#[tokio::test]
async fn without_browser_binding_console_flows_wait_for_confirmation() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("nobind");
    let provider = MockServer::start().await;
    provider_issuing(&provider, "code-1", "at-1").await;
    fixture
        .insert(&conn_id, "acme", params(&provider, Some("tenantless")))
        .await;
    let mut config = fixture.config(Arc::new(EveryTenant));
    config.oauth = OAuthOptions {
        browser_binding: false,
        ..OAuthOptions::default()
    };
    let api = runtara_connections::connections_router(config).layer(axum::middleware::from_fn(
        |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
            request
                .extensions_mut()
                .insert(runtara_connections::TenantId("acme".to_string()));
            next.run(request).await
        },
    ));
    let response = api
        .oneshot(
            Request::get(format!("/connections/{conn_id}/oauth/authorize"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let state = query_param(body["authorizationUrl"].as_str().unwrap(), "state").unwrap();
    let completed = fixture
        .service()
        .complete("acme", &state, "code-1", &HashMap::new(), None)
        .await
        .unwrap();
    assert!(completed.pending_confirmation);
    let pending = fixture
        .service()
        .pending_confirmation("acme", &conn_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.started_by, "unknown");
}

#[tokio::test]
async fn a_later_flow_is_never_confirmed_unseen() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("later");
    let provider = MockServer::start().await;
    provider_issuing(&provider, "code-1", "at-first").await;
    provider_issuing(&provider, "code-2", "at-second").await;
    fixture
        .insert(&conn_id, "acme", params(&provider, Some("tenantless")))
        .await;
    let service = fixture.service();
    let link = |code: &'static str| {
        let service = &service;
        let conn_id = &conn_id;
        async move {
            let flow = service
                .start(
                    conn_id,
                    "acme",
                    StartBinding::Confirm {
                        started_by: "api_key:user-1".into(),
                    },
                )
                .await
                .unwrap();
            service
                .complete("acme", &flow.state, code, &HashMap::new(), None)
                .await
                .unwrap();
        }
    };
    link("code-1").await;
    let reviewed = service
        .pending_confirmation("acme", &conn_id)
        .await
        .unwrap()
        .unwrap();
    // Someone completes another flow before the member decides.
    link("code-2").await;
    assert!(matches!(
        service.confirm("acme", &conn_id, &reviewed.id).await,
        Err(OAuthError::PendingChanged)
    ));
    assert!(
        fixture
            .stored(&conn_id)
            .await
            .0
            .get("access_token")
            .is_none()
    );
    let current = service
        .pending_confirmation("acme", &conn_id)
        .await
        .unwrap()
        .unwrap();
    service
        .confirm("acme", &conn_id, &current.id)
        .await
        .unwrap();
    assert_eq!(
        fixture.access_token("acme", &conn_id, &provider).await,
        "at-second"
    );
}

#[tokio::test]
async fn a_change_of_client_drops_the_authorization_waiting() {
    allow_loopback_endpoints();
    let fixture = Fixture::start().await;
    let conn_id = unique_conn("client-change");
    let _provider = revocable(&fixture, &conn_id, 0).await;
    link_and_return(&fixture, &conn_id).await;
    let api = api_for(&fixture, "acme");
    let response = api
        .clone()
        .oneshot(
            Request::get(format!("/connections/{conn_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let got: Value = serde_json::from_slice(&body).unwrap();
    let version = got["connection"]["editProjection"]["version"]
        .as_str()
        .expect("version")
        .to_string();
    let response = api
        .oneshot(
            Request::put(format!("/connections/{conn_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "version": version,
                        "connectionParameterPatch": { "set": { "client_id": "another-client" } }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (stored, status) = fixture.stored(&conn_id).await;
    assert_eq!(status, "REQUIRES_RECONNECTION");
    assert!(stored.get("pending_oauth").is_none(), "{stored}");
}
