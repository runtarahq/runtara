// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An authorization-code flow's steps, with nothing stored: the
//! authorization URL, the code exchange (and any hooks) and a refresh, as a
//! tool that develops a connection type outside the server runs them. The
//! server's flow (`OAuthService`) is these steps, with the flow kept in
//! Valkey and the connection in Postgres between them.
//!
//! Own binary: allows loopback egress (read-once).

use std::collections::HashMap;
use std::sync::Arc;

use runtara_connections::auth::provider_auth::resolve_connection_auth;
use runtara_connections::config::{ConnectionHostHooks, NoOpConnectionHostHooks};
use runtara_connections::sealed::testing::without_sealed;
use runtara_connections::sealed::{Allowances, MemoryKeySource, SealedCredentials, is_sealed};
use runtara_connections::service::oauth::{
    Authorized, CodeGrant, OAuthError, authorization_request, authorize,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TENANT: &str = "acme";
const CONNECTION: &str = "conn-without-storage";
const TYPE: &str = "http_oauth2_authorization_code";
const REDIRECT_URI: &str = "http://localhost:8765/callback";

fn sealed_for(server: &MockServer) -> Arc<SealedCredentials> {
    let address = server.address();
    Arc::new(
        SealedCredentials::in_process(
            Arc::new(MemoryKeySource::default()),
            &[7_u8; 32],
            Allowances {
                private_hosts: vec![format!("{}:{}", address.ip(), address.port())],
                plain_http_hosts: vec![address.ip().to_string()],
                ..Default::default()
            },
        )
        .unwrap(),
    )
}

fn params(server: &MockServer) -> Value {
    json!({
        "auth_url": format!("{}/oauth/authorize", server.uri()),
        "token_url": format!("{}/oauth/token", server.uri()),
        "base_url": format!("{}/api", server.uri()),
        "client_id": "cid",
        "client_secret": "csec-CANARY",
        "scopes": "read write",
    })
}

fn query(url: &str) -> HashMap<String, String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

#[test]
fn the_authorization_url_is_the_declared_one_and_keeps_nothing() {
    let params = json!({
        "auth_url": "https://provider.example.com/oauth/authorize",
        "token_url": "https://provider.example.com/oauth/token",
        "client_id": "cid",
        "client_secret": "csec",
        "scopes": "read write",
    });
    let request = authorization_request(TYPE, &params, REDIRECT_URI, None).unwrap();
    assert!(
        request
            .url
            .starts_with("https://provider.example.com/oauth/authorize?"),
        "{}",
        request.url
    );
    let query = query(&request.url);
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], "cid");
    assert_eq!(query["redirect_uri"], REDIRECT_URI);
    assert_eq!(query["scope"], "read write");
    assert_eq!(query["state"], request.state);
    assert_eq!(request.provider_redirect_uri, REDIRECT_URI);

    // Each flow its own state.
    let again = authorization_request(TYPE, &params, REDIRECT_URI, None).unwrap();
    assert_ne!(again.state, request.state);
}

#[test]
fn a_type_that_takes_no_oauth_has_no_authorization_url() {
    let refused = authorization_request("stripe_api_key", &json!({}), REDIRECT_URI, None);
    assert!(
        matches!(refused, Err(OAuthError::NotOAuthIntegration(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_code_is_exchanged_and_refreshed_through_seal_with_nothing_stored() {
    runtara_connections::net::allow_loopback_private_hosts_for_tests();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=code-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at-1-CANARY",
            "refresh_token": "rt-1-CANARY",
            "expires_in": 3600,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let host_hooks: Arc<dyn ConnectionHostHooks> = Arc::new(NoOpConnectionHostHooks);

    // The connection as saved: its client secret sealed.
    let saved = sealed
        .seal_parameters(TENANT, CONNECTION, TYPE, &params(&server), None)
        .await
        .unwrap()
        .expect("the client secret is sealed");
    assert!(is_sealed(&saved["client_secret"]));

    let request = authorization_request(TYPE, &saved, REDIRECT_URI, None).unwrap();
    let callback = HashMap::from([("state".to_owned(), request.state.clone())]);
    let Authorized {
        fields, account, ..
    } = authorize(
        &sealed,
        &host_hooks,
        CodeGrant {
            tenant_id: TENANT,
            connection_id: CONNECTION,
            integration_id: TYPE,
            params: &saved,
            app: None,
            code: "code-1",
            redirect_uri: &request.provider_redirect_uri,
            code_verifier: request.code_verifier.as_deref(),
            callback_params: &callback,
            confirmed_later: false,
        },
    )
    .await
    .unwrap();
    assert!(account.is_none());
    assert!(is_sealed(&fields["access_token"]), "{fields:?}");
    assert!(is_sealed(&fields["refresh_token"]), "{fields:?}");
    assert!(fields["token_expires_at"].is_string(), "{fields:?}");
    assert!(fields["authorized_at"].is_string(), "{fields:?}");
    let clear = without_sealed(&Value::Object(fields.clone())).to_string();
    assert!(!clear.contains("CANARY"), "{clear}");

    // Refreshed once the access token has run out: forced by its expiry.
    let mut connection = saved.clone();
    connection
        .as_object_mut()
        .unwrap()
        .extend(fields.into_iter());
    connection["token_expires_at"] =
        json!((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=rt-1-CANARY"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at-2-CANARY",
            "refresh_token": "rt-2-CANARY",
            "expires_in": 3600,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let resolved = resolve_connection_auth(
        TENANT,
        CONNECTION,
        TYPE,
        &connection,
        &mut HashMap::new(),
        &Default::default(),
        &sealed,
    )
    .await
    .map_err(|error| error.message)
    .unwrap();
    let rotated = resolved.rotated_sealed.expect("a refresh was made");
    assert!(is_sealed(&rotated.access_token));
    assert_ne!(rotated.access_token, connection["access_token"]);
}
