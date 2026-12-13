//! A connection whose OAuth client secret is sealed: seal sends the token
//! request, the access token comes back sealed for the connection's API, and
//! this process never reads either.
//!
//! Own binary: sets the loopback egress allowlist (read-once env).

use std::collections::HashMap;
use std::sync::Arc;

use runtara_connections::auth::provider_auth::resolve_connection_auth;
use runtara_connections::sealed::testing::without_sealed;
use runtara_connections::sealed::{
    Allowances, MemoryKeySource, SealedCredentials, SendError, is_sealed,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TENANT: &str = "acme";
const SECRET: &str = "client-secret-CANARY";
const TOKEN: &str = "access-token-CANARY";

fn allow_loopback() {
    runtara_connections::net::allow_loopback_private_hosts_for_tests();
}

fn sealed_for(server: &MockServer, stand_in_for: &[&str]) -> SealedCredentials {
    let address = server.address();
    SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[7_u8; 32],
        Allowances {
            private_hosts: vec![format!("{}:{}", address.ip(), address.port())],
            plain_http_hosts: vec![address.ip().to_string()],
            api_bases: stand_in_for
                .iter()
                .map(|integration_id| ((*integration_id).to_owned(), server.uri()))
                .collect(),
            ..Default::default()
        },
    )
    .unwrap()
}

/// The connection's parameters as a request presents them: with the access
/// token got through seal.
async fn presenting(
    sealed: &SealedCredentials,
    connection: &str,
    integration_id: &str,
    stored: &Value,
) -> Result<Value, String> {
    let mut headers = HashMap::new();
    let resolved = resolve_connection_auth(
        TENANT,
        connection,
        integration_id,
        stored,
        &mut headers,
        &Default::default(),
        sealed,
    )
    .await
    .map_err(|error| format!("{} (permanent: {})", error.message, error.permanent))?;
    // No credential is this process's to attach.
    assert!(headers.is_empty(), "{:?}", headers.keys());
    Ok(resolved
        .sealed_parameters
        .expect("a sealed client secret gets a sealed token"))
}

async fn token_endpoint(server: &MockServer, route: &str, token: &str) {
    Mock::given(method("POST"))
        .and(path(route))
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": token, "token_type": "Bearer", "expires_in": 3600
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_sealed_client_secret_gets_a_token_only_the_api_ever_sees() {
    allow_loopback();
    let server = MockServer::start().await;
    token_endpoint(&server, "/form/token", TOKEN).await;
    Mock::given(method("GET"))
        .and(path("/api/orders"))
        .and(header("Authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("orders"))
        .expect(2)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server, &[]);
    let integration_id = "http_oauth2_client_credentials";
    let connection = "conn-sealed-form";
    let stored = sealed
        .seal_parameters(
            TENANT,
            connection,
            integration_id,
            &json!({
                "token_url": format!("{}/form/token", server.uri()),
                "base_url": format!("{}/api", server.uri()),
                "client_id": "cid",
                "client_secret": SECRET,
                "scope": "read",
            }),
            None,
        )
        .await
        .unwrap()
        .expect("the connection is sealed");
    assert!(is_sealed(&stored["client_secret"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // Twice: the token is got once, and kept.
    for _ in 0..2 {
        let parameters = presenting(&sealed, connection, integration_id, &stored)
            .await
            .unwrap();
        assert!(is_sealed(&parameters["access_token"]));
        assert!(!without_sealed(&parameters).to_string().contains(TOKEN));
        let response = sealed
            .send_bounded(
                TENANT,
                connection,
                integration_id,
                &parameters,
                "GET",
                &format!("{}/api/orders", server.uri()),
                // An agent's own credential is dropped.
                [("Authorization".to_owned(), "Bearer forged".to_owned())],
                None,
                64 * 1024,
            )
            .await
            .unwrap();
        assert_eq!(
            (response.status, response.body.as_slice()),
            (200, &b"orders"[..])
        );
    }

    // The secret reached the token endpoint, put there by seal.
    let requests = server.received_requests().await.unwrap();
    let token_request = requests
        .iter()
        .find(|request| request.url.path() == "/form/token")
        .unwrap();
    let body = String::from_utf8_lossy(&token_request.body);
    assert!(body.contains(&format!("client_secret={SECRET}")), "{body}");
    assert!(
        body.contains("client_id=cid") && body.contains("scope=read"),
        "{body}"
    );

    // The token goes to the API, and nowhere else.
    let parameters = presenting(&sealed, connection, integration_id, &stored)
        .await
        .unwrap();
    let outside = sealed
        .send_bounded(
            TENANT,
            connection,
            integration_id,
            &parameters,
            "GET",
            &format!("{}/elsewhere", server.uri()),
            [],
            None,
            64 * 1024,
        )
        .await;
    assert!(matches!(outside, Err(SendError::Seal(_))), "{outside:?}");
}

#[tokio::test]
async fn a_sealed_client_secret_is_sent_as_the_type_sends_it() {
    allow_loopback();
    let server = MockServer::start().await;
    // "cid:client-secret-CANARY", and not in the body.
    Mock::given(method("POST"))
        .and(path("/basic/token"))
        .and(header(
            "Authorization",
            "Basic Y2lkOmNsaWVudC1zZWNyZXQtQ0FOQVJZ",
        ))
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN, "expires_in": "3600"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server, &[]);
    let integration_id = "http_oauth2_client_credentials";
    let connection = "conn-sealed-basic";
    let stored = sealed
        .seal_parameters(
            TENANT,
            connection,
            integration_id,
            &json!({
                "token_url": format!("{}/basic/token", server.uri()),
                "base_url": format!("{}/api", server.uri()),
                "client_id": "cid",
                "client_secret": SECRET,
                "token_auth": "basic",
            }),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    let parameters = presenting(&sealed, connection, integration_id, &stored)
        .await
        .unwrap();
    assert!(is_sealed(&parameters["access_token"]));
    let token_request = &server.received_requests().await.unwrap()[0];
    assert!(!String::from_utf8_lossy(&token_request.body).contains(SECRET));
}

#[tokio::test]
async fn a_token_endpoints_refusal_is_reported_as_before() {
    allow_loopback();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/denied/token"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": "invalid_client", "error_description": "bad secret",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/down/token"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"error": "unavailable"})))
        .mount(&server)
        .await;
    let sealed = sealed_for(&server, &[]);
    let integration_id = "http_oauth2_client_credentials";
    for (route, connection, permanent) in [
        ("denied", "conn-sealed-denied", true),
        ("down", "conn-sealed-down", false),
    ] {
        let stored = sealed
            .seal_parameters(
                TENANT,
                connection,
                integration_id,
                &json!({
                    "token_url": format!("{}/{route}/token", server.uri()),
                    "base_url": format!("{}/api", server.uri()),
                    "client_id": "cid",
                    "client_secret": SECRET,
                }),
                None,
            )
            .await
            .unwrap()
            .unwrap();
        let refused = presenting(&sealed, connection, integration_id, &stored)
            .await
            .unwrap_err();
        assert!(
            refused.contains(&format!("permanent: {permanent}")),
            "{refused}"
        );
        assert!(!refused.contains(SECRET));
    }
}

#[tokio::test]
async fn a_teams_bots_app_password_gets_a_token_for_the_bot_connector() {
    allow_loopback();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .and(body_string_contains("client_id=app-1"))
        .and(body_string_contains(
            format!("client_secret={SECRET}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN, "expires_in": 3600
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/amer/v3/conversations/c-1/activities"))
        .and(header("Authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_string("{}"))
        .expect(1)
        .mount(&server)
        .await;
    // The mock server stands in for the Bot Connector, as a host the
    // operator allowlisted for egress may.
    let sealed = sealed_for(&server, &[]);
    let connection = "conn-sealed-teams";
    let stored = sealed
        .seal_parameters(
            TENANT,
            connection,
            "teams_bot",
            &json!({
                "app_id": "app-1",
                "app_password": SECRET,
                "azure_tenant_id": "tenant-1",
                "authority_host": server.uri(),
            }),
            None,
        )
        .await
        .unwrap()
        .expect("teams_bot is sealed");
    assert!(is_sealed(&stored["app_password"]));

    let parameters = presenting(&sealed, connection, "teams_bot", &stored)
        .await
        .unwrap();
    let response = sealed
        .send_bounded(
            TENANT,
            connection,
            "teams_bot",
            &parameters,
            "POST",
            &format!("{}/amer/v3/conversations/c-1/activities", server.uri()),
            [("content-type".to_owned(), "application/json".to_owned())],
            Some(b"{\"type\":\"message\"}".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 201);
}

/// A self-hosted store's client credentials: the token endpoint under the
/// store's own address, and the token for a few of its API's paths only.
const STORE: &str = "example_store";

fn register_store() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let declaration = serde_json::from_value(json!({
            "integrationId": STORE,
            "displayName": "Example Store",
            "rateLimitOptOut": "a test type",
            "authType": "oauth2_client_credentials",
            "fields": [
                {"name": "store_url", "displayName": "Store URL", "required": true},
                {"name": "client_id", "displayName": "Client ID", "required": true, "trim": true},
                {"name": "client_secret", "displayName": "Client Secret", "secret": true,
                 "required": true, "trim": true, "access": "write"},
                {"name": "scope", "displayName": "Scope", "optional": true,
                 "default": "product_read"}
            ],
            "values": [
                {"name": "store", "field": {"from": "store_url",
                    "steps": [{"storeOrigin": {"apiPath": "/admin-api"}}],
                    "error": "Invalid store URL"}},
                {"name": "client", "field": {"from": "client_id", "steps": ["trim"]}},
                {"name": "scopes", "field": {"from": "scope", "steps": ["trim"],
                    "default": "product_read"}}
            ],
            "baseUrl": "{store}",
            "secrets": [{"field": "client_secret", "clientSecret": null}],
            "clientCredentials": {
                "secretField": "client_secret",
                "tokenUrl": "{store}/admin-api/access_token",
                "body": "form",
                "bodyFields": [
                    {"name": "grant_type", "value": "client_credentials"},
                    {"name": "client_id", "value": "{client}"},
                    {"name": "client_secret", "value": "{secret}"},
                    {"name": "scope", "value": "{scopes}"}
                ],
                "headerPrefix": "Bearer ",
                "cacheKey": ["{store}", "{client}", "{scopes}"],
                "apiPaths": ["/admin-api/products", "/admin-api/categories"]
            }
        }))
        .expect("example_store declaration");
        runtara_connections::conformance::add_declared(declaration)
            .expect("example_store registers");
    });
}

#[tokio::test]
async fn a_declared_client_secret_mints_a_subpath_scoped_token() {
    allow_loopback();
    register_store();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/shop/admin-api/access_token"))
        .and(body_string_contains("grant_type=client_credentials"))
        .and(body_string_contains("client_id=store-client"))
        .and(body_string_contains(
            format!("client_secret={SECRET}").as_str(),
        ))
        .and(body_string_contains("scope=product_read%20category_read"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN,
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/shop/admin-api/products"))
        .and(header("Authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[]}"#))
        .expect(1)
        .mount(&server)
        .await;

    let sealed = sealed_for(&server, &[]);
    let connection = "conn-sealed-store";
    let stored = sealed
        .seal_parameters(
            TENANT,
            connection,
            STORE,
            &json!({
                "store_url": format!("{}/shop/admin-api/", server.uri()),
                "client_id": "store-client",
                "client_secret": SECRET,
                "scope": "product_read category_read",
            }),
            None,
        )
        .await
        .unwrap()
        .expect("the store type is sealed");
    assert!(is_sealed(&stored["client_secret"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // Minting goes through seal's form-body client_secret injection, and the
    // returned access token stays sealed inside seal.
    let parameters = presenting(&sealed, connection, STORE, &stored)
        .await
        .unwrap();
    assert!(!without_sealed(&parameters).to_string().contains(TOKEN));

    // An allowed subpath receives the minted Bearer token.
    let response = sealed
        .send_bounded(
            TENANT,
            connection,
            STORE,
            &parameters,
            "GET",
            &format!("{}/shop/admin-api/products", server.uri()),
            [],
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 200);

    // Same-host credential/admin routes and wrong subpaths are refused by seal.
    for (case, disallowed_path) in [
        ("api_clients", "/shop/admin-api/api-clients"),
        ("modules", "/shop/admin-api/modules/upload-archive"),
        ("wrong_subpath", "/admin-api/products"),
        ("prefix_lookalike", "/shop/admin-api/products-evil"),
    ] {
        let error = sealed
            .send_bounded(
                TENANT,
                connection,
                STORE,
                &parameters,
                "GET",
                &format!("{}{disallowed_path}", server.uri()),
                [],
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert!(!e.detail.contains(TOKEN), "{case}");
                assert!(!e.detail.contains(SECRET), "{case}");
            }
            other => panic!("{case}: expected seal policy refusal, got {other:?}"),
        }
    }
}
