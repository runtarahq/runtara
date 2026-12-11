use std::sync::Arc;

use http_body_util::BodyExt;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::testing::without_sealed;
use super::*;

const TENANT: &str = "acme";
const CONNECTION: &str = "6f1c5f0e-2a55-4b1c-9d0a-0d6a6a2f8f10";
const SECRET: &str = "s3cr3t-CANARY-token";

/// seal in this process with keys in memory, allowed to reach a local mock
/// server over plain HTTP.
fn sealed_for(server: &MockServer) -> SealedCredentials {
    sealed_standing_in(server, &[])
}

/// [`sealed_for`], with the mock server standing in for the APIs of `types`.
fn sealed_standing_in(server: &MockServer, types: &[&str]) -> SealedCredentials {
    let address = server.address();
    let allowances = Allowances {
        private_hosts: vec![format!("{}:{}", address.ip(), address.port())],
        plain_http_hosts: vec![address.ip().to_string()],
        api_bases: types
            .iter()
            .map(|integration_id| ((*integration_id).to_owned(), server.uri()))
            .collect(),
        ..Default::default()
    };
    SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[7_u8; 32],
        allowances,
    )
    .unwrap()
}

fn bearer_params(server: &MockServer) -> Value {
    json!({"token": SECRET, "base_url": format!("{}/api", server.uri())})
}

async fn seal(sealed: &SealedCredentials, connection: &str, params: &Value) -> Value {
    sealed
        .seal_parameters(TENANT, connection, "http_bearer", params, None)
        .await
        .unwrap()
        .expect("http_bearer is sealed")
}

fn get(url: String) -> http::Request<Option<Vec<u8>>> {
    http::Request::builder()
        .method("GET")
        .uri(url)
        .body(None)
        .unwrap()
}

async fn text(response: SealedResponse) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn a_secret_is_stored_as_a_marker_and_nothing_else_changes() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = bearer_params(&server);

    let stored = seal(&sealed, CONNECTION, &params).await;

    assert_eq!(stored["base_url"], params["base_url"]);
    assert!(is_sealed(&stored["token"]));
    assert!(has_sealed_values(&stored));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));
    assert_eq!(stored["token"][SEALED_MARKER]["envelope"]["keyset"], TENANT);
    assert_eq!(sealed.mode(), "in_process");
}

#[tokio::test]
async fn seal_attaches_the_secret_and_sends_the_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/orders"))
        .and(header("Authorization", format!("Bearer {SECRET}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("orders"))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    let response = sealed
        .send(
            TENANT,
            CONNECTION,
            "http_bearer",
            &stored,
            get(format!("{}/api/orders", server.uri())),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(text(response).await, "orders");
}

#[tokio::test]
async fn an_api_keys_value_format_puts_text_around_the_key_seal_sends() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/orders"))
        .and(header(
            "Authorization",
            format!("Device {SECRET}:project").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let params = json!({
        "api_key": SECRET,
        "header_name": "Authorization",
        "value_format": "Device {}:project",
        "base_url": format!("{}/api", server.uri()),
    });
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "http_api_key", &params, None)
        .await
        .unwrap()
        .expect("http_api_key is sealed");
    assert!(is_sealed(&stored["api_key"]));
    assert_eq!(stored["value_format"], "Device {}:project");

    let response = sealed
        .send(
            TENANT,
            CONNECTION,
            "http_api_key",
            &stored,
            get(format!("{}/api/orders", server.uri())),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn a_request_body_is_sent_as_given() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/orders"))
        .and(wiremock::matchers::body_string("{\"n\":1}"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("{}/api/orders", server.uri()))
        .header("content-type", "application/json")
        .body(Some(b"{\"n\":1}".to_vec()))
        .unwrap();

    let response = sealed
        .send(TENANT, CONNECTION, "http_bearer", &stored, request)
        .await
        .unwrap();

    assert_eq!(response.status(), 201);
}

#[tokio::test]
async fn seal_refuses_a_destination_outside_the_connections_base_url() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    for url in [
        // Another path on the same host.
        format!("{}/other", server.uri()),
        format!("{}/apiary", server.uri()),
        // Another host.
        format!("{}/api/orders", elsewhere.uri()),
        "https://example.com/api/orders".to_owned(),
    ] {
        let error = sealed
            .send(TENANT, CONNECTION, "http_bearer", &stored, get(url.clone()))
            .await
            .expect_err(&url);
        assert_eq!(error.code, SealErrorCode::PolicyDenied, "{url}");
        assert!(!error.detail.contains(SECRET));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_sealed_value_opens_only_for_its_own_connection_and_tenant() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let url = format!("{}/api/orders", server.uri());

    // Presented as another connection of the same tenant.
    let error = sealed
        .send(
            TENANT,
            "another-connection",
            "http_bearer",
            &stored,
            get(url.clone()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, SealErrorCode::OpenFailed);

    // Presented by another tenant, which has keys of its own.
    seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    sealed
        .seal_parameters(
            "globex",
            "c-2",
            "http_bearer",
            &bearer_params(&server),
            None,
        )
        .await
        .unwrap();
    let error = sealed
        .send("globex", CONNECTION, "http_bearer", &stored, get(url))
        .await
        .unwrap_err();
    assert_eq!(error.code, SealErrorCode::PolicyDenied);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_type_seal_does_not_know_is_refused_with_whatever_it_holds() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = json!({"host": "db.example.com", "password": SECRET});

    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "not_a_sealed_type", &params, None)
        .await
        .unwrap_err();

    assert!(matches!(error, SealingError::CannotSeal { .. }), "{error}");
    assert!(!error.to_string().contains(SECRET));
    // With nothing in it, there is nothing to refuse.
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "not_a_sealed_type", &json!({}), None)
        .await
        .unwrap();
    assert_eq!(stored, None);
}

#[tokio::test]
async fn an_oauth_connection_not_yet_authorized_has_its_client_secret_sealed() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = json!({"client_id": "id", "client_secret": SECRET});

    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "quickbooks_online", &params, None)
        .await
        .unwrap()
        .expect("the client secret is sealed");

    // It has no tokens yet; its client secret is seal's to send with a code.
    assert!(is_sealed(&stored["client_secret"]));
    assert_eq!(stored["client_id"], "id");
    assert!(!without_sealed(&stored).to_string().contains(SECRET));
    assert!(stored.get("access_token").is_none());

    // On a platform OAuth app it holds no client secret, and nothing is sealed.
    let on_app = json!({"oauth_app": "intuit"});
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "quickbooks_online", &on_app, None)
        .await
        .unwrap();
    assert_eq!(stored, Some(on_app));
}

#[tokio::test]
async fn a_secret_not_entered_yet_is_left_empty() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = json!({"base_url": format!("{}/api", server.uri())});

    let stored = seal(&sealed, CONNECTION, &params).await;

    assert_eq!(stored, params);
}

#[tokio::test]
async fn an_update_that_leaves_the_destination_keeps_the_sealed_secret() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    // The secret was not entered again: the update carries its marker.
    let mut update = stored.clone();
    update["note"] = json!("renamed");
    let updated = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &update, Some(&stored))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(updated["token"], stored["token"]);
    assert_eq!(updated["note"], "renamed");
}

#[tokio::test]
async fn an_update_that_moves_the_destination_needs_the_secret_again() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    let mut moved = stored.clone();
    moved["base_url"] = json!(format!("{}/elsewhere", server.uri()));
    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &moved, Some(&stored))
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::SecretRequired { ref field } if field == "token"));

    // To a destination that cannot be sealed at all: it does not fall back to
    // being stored unsealed with a marker it can no longer use.
    moved["base_url"] = json!("http://not-allowed.example.com");
    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &moved, Some(&stored))
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::SecretRequired { .. }));

    // With the secret entered again, the move is sealed under the new policy.
    moved["base_url"] = json!(format!("{}/elsewhere", server.uri()));
    moved["token"] = json!(SECRET);
    let updated = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &moved, Some(&stored))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(updated["token"], stored["token"]);
    assert_ne!(
        updated["token"][SEALED_MARKER]["policy"],
        stored["token"][SEALED_MARKER]["policy"]
    );
}

#[tokio::test]
async fn a_marker_the_connection_does_not_hold_is_refused() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let other = seal(&sealed, "another-connection", &bearer_params(&server)).await;
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    // Another connection's marker, submitted for this one.
    let mut forged = stored.clone();
    forged["token"] = other["token"].clone();
    for held in [Some(&stored), None] {
        let error = sealed
            .seal_parameters(TENANT, CONNECTION, "http_bearer", &forged, held)
            .await
            .unwrap_err();
        assert!(matches!(error, SealingError::SecretRequired { .. }));
    }

    // A marker in a field that is not a secret.
    let mut misplaced = bearer_params(&server);
    misplaced["base_url_note"] = stored["token"].clone();
    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &misplaced, Some(&stored))
        .await
        .unwrap_err();
    assert!(
        matches!(error, SealingError::SecretRequired { ref field } if field == "base_url_note")
    );
}

#[tokio::test]
async fn sealing_the_same_secret_twice_gives_different_envelopes_under_one_policy() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let first = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let second = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    assert_ne!(
        first["token"][SEALED_MARKER]["envelope"],
        second["token"][SEALED_MARKER]["envelope"]
    );
    assert_eq!(
        first["token"][SEALED_MARKER]["policy"],
        second["token"][SEALED_MARKER]["policy"]
    );
    // One key was made for the tenant, and both are sealed to it.
    assert_eq!(
        first["token"][SEALED_MARKER]["envelope"]["kid"],
        second["token"][SEALED_MARKER]["envelope"]["kid"]
    );
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[tokio::test]
async fn the_proxys_request_keeps_its_headers_but_not_one_seal_sets() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/orders"))
        .and(header("Authorization", format!("Bearer {SECRET}").as_str()))
        .and(header("x-trace", "t-1"))
        .and(wiremock::matchers::body_string("body"))
        .respond_with(
            ResponseTemplate::new(202)
                .insert_header("x-request-id", "r-9")
                .set_body_string("accepted"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;

    let response = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "http_bearer",
            &stored,
            "POST",
            &format!("{}/api/orders", server.uri()),
            // What an agent might send: its own credential, and headers that
            // describe a request other than the one seal makes.
            headers(&[
                ("authorization", "Bearer agent-supplied"),
                ("Host", "elsewhere.example.com"),
                ("Content-Length", "999"),
                ("x-trace", "t-1"),
            ]),
            Some(b"body".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();

    assert_eq!(response.status, 202);
    assert_eq!(response.body, b"accepted");
    assert!(
        response
            .headers
            .iter()
            .any(|(name, value)| name == "x-request-id" && value == "r-9")
    );
}

#[tokio::test]
async fn a_response_over_the_limit_is_refused_whole() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4096]))
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let url = format!("{}/api/big", server.uri());
    let send = |limit| {
        sealed.send_bounded(
            TENANT,
            CONNECTION,
            "http_bearer",
            &stored,
            "GET",
            &url,
            headers(&[]),
            None,
            limit,
        )
    };

    assert!(matches!(send(1024).await, Err(SendError::TooLarge)));
    // Not even room for the headers.
    assert!(matches!(send(8).await, Err(SendError::TooLarge)));
    assert_eq!(send(64 * 1024).await.unwrap().body.len(), 4096);
}

#[tokio::test]
async fn a_refusal_names_seals_code_and_an_invalid_request_is_not_sent() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let send = |method: &'static str, url: String| {
        let (sealed, stored) = (&sealed, &stored);
        async move {
            sealed
                .send_bounded(
                    TENANT,
                    CONNECTION,
                    "http_bearer",
                    stored,
                    method,
                    &url,
                    headers(&[]),
                    None,
                    1024,
                )
                .await
        }
    };

    let refused = send("GET", format!("{}/outside", server.uri())).await;
    assert!(
        matches!(&refused, Err(SendError::Seal(error)) if error.code == SealErrorCode::PolicyDenied),
        "{refused:?}"
    );
    let invalid = send("NOT A METHOD", format!("{}/api", server.uri())).await;
    assert!(
        matches!(invalid, Err(SendError::InvalidRequest)),
        "{invalid:?}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

fn hmac_sha256(key: &str, message: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

#[tokio::test]
async fn a_signing_secret_checks_a_webhooks_signature_without_being_read() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = json!({"bot_token": "xoxb-CANARY", "signing_secret": SECRET});
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "slack_bot", &params, None)
        .await
        .unwrap()
        .expect("slack_bot is sealed");
    assert!(is_sealed(&stored["bot_token"]) && is_sealed(&stored["signing_secret"]));
    assert!(!without_sealed(&stored).to_string().contains("CANARY"));

    let message = b"v0:1700000000:{\"type\":\"event_callback\"}".to_vec();
    let signature = hmac_sha256(SECRET, &message);
    let check = |message: Vec<u8>, mac: Vec<u8>| {
        sealed.verify(TENANT, CONNECTION, &stored, "signing_secret", message, mac)
    };

    assert!(check(message.clone(), signature.clone()).await.unwrap());
    // Another message, another secret's code, or a shortened code: no.
    assert!(
        !check(b"v0:1700000001:{}".to_vec(), signature.clone())
            .await
            .unwrap()
    );
    assert!(
        !check(message.clone(), hmac_sha256("other", &message))
            .await
            .unwrap()
    );
    assert!(
        !check(message.clone(), signature[..16].to_vec())
            .await
            .unwrap()
    );

    // A secret that is sent cannot be made to check messages, and one the
    // connection does not hold sealed cannot be asked about at all.
    let token = sealed
        .verify(
            TENANT,
            CONNECTION,
            &stored,
            "bot_token",
            message.clone(),
            signature.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(token.code, SealErrorCode::PolicyDenied);
    let missing = sealed
        .verify(
            TENANT,
            CONNECTION,
            &params,
            "signing_secret",
            message.clone(),
            signature.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.code, SealErrorCode::BadRequest);
    // Nor does it check for another connection.
    let other = sealed
        .verify(
            TENANT,
            "another-connection",
            &stored,
            "signing_secret",
            message,
            signature,
        )
        .await
        .unwrap_err();
    assert_eq!(other.code, SealErrorCode::OpenFailed);

    // Requests present the token only: the signing secret goes nowhere.
    assert_eq!(request_fields("slack_bot", &stored), ["bot_token"]);
}

#[tokio::test]
async fn a_request_presents_only_the_secret_the_connections_settings_use() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("Authorization", "Bearer bearer-CANARY"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    // Both secrets are held; the mode names the bearer token.
    let params = json!({
        "url": format!("{}/mcp", server.uri()),
        "auth_mode": "bearer",
        "bearer_token": "bearer-CANARY",
        "api_key_value": "key-CANARY",
    });
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "mcp", &params, None)
        .await
        .unwrap()
        .expect("mcp is sealed");
    assert!(is_sealed(&stored["bearer_token"]) && is_sealed(&stored["api_key_value"]));
    assert_eq!(request_fields("mcp", &stored), ["bearer_token"]);

    let response = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "mcp",
            &stored,
            "POST",
            &format!("{}/mcp", server.uri()),
            headers(&[]),
            Some(b"{}".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    let received = &server.received_requests().await.unwrap()[0];
    assert!(!received.headers.contains_key("x-api-key"));

    // With no auth mode, nothing is presented: the request needs no seal.
    let mut open = stored.clone();
    open["auth_mode"] = json!("none");
    assert!(request_fields("mcp", &open).is_empty());
    // And a connection whose secrets are not sealed presents nothing either.
    assert!(request_fields("mcp", &params).is_empty());
}

/// The extra headers of an MCP connection are secrets of their own: seal
/// sets each on the connection's requests, and nothing else holds a value.
#[tokio::test]
async fn an_mcp_connections_extra_headers_are_sent_by_seal() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("Authorization", "Bearer bearer-CANARY"))
        .and(header("X-Team", "team-CANARY"))
        .and(header("X-Api-Key", "key-CANARY"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/open"))
        .and(header("X-Team", "team-CANARY"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    let send = |connection: &'static str, stored: Value, route: &'static str| {
        let (sealed, url) = (&sealed, format!("{}{route}", server.uri()));
        async move {
            sealed
                .send_bounded(
                    TENANT,
                    connection,
                    "mcp",
                    &stored,
                    "POST",
                    &url,
                    headers(&[]),
                    Some(b"{}".to_vec()),
                    64 * 1024,
                )
                .await
        }
    };

    let stored = sealed
        .seal_parameters(
            TENANT,
            CONNECTION,
            "mcp",
            &json!({
                "url": format!("{}/mcp", server.uri()),
                "auth_mode": "bearer",
                "bearer_token": "bearer-CANARY",
                "extra_headers": {"X-Team": "team-CANARY", "X-Api-Key": "key-CANARY"},
            }),
            None,
        )
        .await
        .unwrap()
        .expect("mcp is sealed");
    assert!(!without_sealed(&stored).to_string().contains("CANARY"));
    assert_eq!(
        request_fields("mcp", &stored),
        [
            "bearer_token",
            "extra_headers.X-Api-Key",
            "extra_headers.X-Team"
        ]
    );
    assert_eq!(
        send(CONNECTION, stored.clone(), "/mcp")
            .await
            .unwrap()
            .status,
        200
    );
    // They go to the connection's server, and nowhere else.
    let elsewhere = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "mcp",
            &stored,
            "POST",
            "https://elsewhere.example.com/mcp",
            headers(&[]),
            None,
            64 * 1024,
        )
        .await;
    assert!(
        matches!(elsewhere, Err(SendError::Seal(_))),
        "{elsewhere:?}"
    );

    // With no auth mode, the headers are still seal's to send.
    let open = sealed
        .seal_parameters(
            TENANT,
            "c-open",
            "mcp",
            &json!({
                "url": format!("{}/open", server.uri()),
                "auth_mode": "none",
                "extra_headers": {"X-Team": "team-CANARY"},
            }),
            None,
        )
        .await
        .unwrap()
        .expect("its headers are sealed");
    assert!(has_sealed_values(&open));
    assert_eq!(request_fields("mcp", &open), ["extra_headers.X-Team"]);
    assert_eq!(send("c-open", open, "/open").await.unwrap().status, 200);
}

#[test]
fn the_wrapping_key_is_its_own_setting_and_required() {
    use base64::Engine;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let own = encode(&[1_u8; 32]);

    assert_eq!(*wrapping_key(Some(&own)).unwrap(), [1_u8; 32]);
    assert_eq!(
        *wrapping_key(Some(&format!(" {own}\n"))).unwrap(),
        [1_u8; 32]
    );
    for own in [
        None,
        Some("  "),
        Some("not base64!"),
        Some(encode(&[1_u8; 16]).as_str()),
    ] {
        let error = wrapping_key(own).unwrap_err();
        assert!(error.contains("RUNTARA_SEAL_WRAPPING_KEY"), "{error}");
    }
}

#[test]
fn only_a_lone_marker_object_is_a_sealed_value() {
    assert!(is_sealed(&json!({ SEALED_MARKER: {} })));
    for value in [
        json!("text"),
        json!(null),
        json!({}),
        json!({ SEALED_MARKER: {}, "other": 1 }),
        json!({ "envelope": {} }),
        json!([{ SEALED_MARKER: {} }]),
    ] {
        assert!(!is_sealed(&value), "{value}");
    }
    assert!(!has_sealed_values(&json!({"a": "b"})));
    assert!(!has_sealed_values(&json!("text")));
}

#[tokio::test]
async fn a_telegram_token_is_put_in_the_path_by_seal() {
    let token = "123456:ABC-DEF_canary";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{token}/sendMessage")))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"ok\":true}"))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_standing_in(&server, &["telegram_bot"]);
    let stored = sealed
        .seal_parameters(
            TENANT,
            CONNECTION,
            "telegram_bot",
            &json!({"bot_token": token}),
            None,
        )
        .await
        .unwrap()
        .expect("telegram_bot is sealed");
    assert!(!without_sealed(&stored).to_string().contains(token));

    // The request names the method only.
    let response = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "telegram_bot",
            &stored,
            "POST",
            &format!("{}/sendMessage", server.uri()),
            [("content-type".to_owned(), "application/json".to_owned())],
            Some(b"{\"chat_id\":\"1\",\"text\":\"hi\"}".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert!(!format!("{response:?}").contains(token));

    // The token goes nowhere but the Bot API.
    let elsewhere = MockServer::start().await;
    let refused = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "telegram_bot",
            &stored,
            "POST",
            &format!("{}/sendMessage", elsewhere.uri()),
            [],
            None,
            64 * 1024,
        )
        .await;
    assert!(matches!(refused, Err(SendError::Seal(_))), "{refused:?}");
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

fn received_headers(request: &wiremock::Request) -> Vec<(String, String)> {
    request
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect()
}

#[tokio::test]
async fn an_azure_account_key_signs_the_request_seal_sends() {
    use base64::Engine;
    let account_key = base64::engine::general_purpose::STANDARD.encode("account-key-CANARY");
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);
    // An endpoint addressed by path, as Azurite's is.
    let params = json!({
        "account_name": "devstore",
        "account_key": account_key,
        "endpoint_override": server.uri(),
    });
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "azure_blob_storage", &params, None)
        .await
        .unwrap()
        .expect("azure_blob_storage is sealed");
    assert!(is_sealed(&stored["account_key"]));
    assert!(!without_sealed(&stored).to_string().contains(&account_key));

    let url = format!("{}/devstore/container/blob.txt", server.uri());
    let response = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "azure_blob_storage",
            &stored,
            "PUT",
            &url,
            [
                ("content-type".to_owned(), "text/plain".to_owned()),
                ("x-ms-blob-type".to_owned(), "BlockBlob".to_owned()),
                // What an agent might send of its own is not seal's signature.
                (
                    "Authorization".to_owned(),
                    "SharedKey devstore:forged".to_owned(),
                ),
                (
                    "x-ms-date".to_owned(),
                    "Thu, 01 Jan 1970 00:00:00 GMT".to_owned(),
                ),
            ],
            Some(b"hello".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 201);

    let received = &server.received_requests().await.unwrap()[0];
    let headers = received_headers(received);
    testing::check_shared_key(
        "PUT",
        &url.parse().unwrap(),
        &headers,
        b"hello",
        "devstore",
        &account_key,
    )
    .unwrap();
    assert!(!format!("{headers:?}").contains("forged"));

    // The key signs for the account's endpoint only.
    let elsewhere = MockServer::start().await;
    let refused = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "azure_blob_storage",
            &stored,
            "GET",
            &format!("{}/devstore/container/blob.txt", elsewhere.uri()),
            [],
            None,
            64 * 1024,
        )
        .await;
    assert!(matches!(refused, Err(SendError::Seal(_))), "{refused:?}");
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

/// An AWS connection with temporary credentials, whose endpoint is the mock
/// server.
fn aws_params(server: &MockServer, service: &str) -> Value {
    json!({
        "aws_access_key_id": "AKIAIOSFODNN7EXAMPLE",
        "aws_secret_access_key": SECRET,
        "aws_session_token": "session-CANARY",
        "aws_region": "eu-west-1",
        "endpoint": server.uri(),
        "service": service,
    })
}

#[tokio::test]
async fn an_aws_key_signs_the_request_seal_sends() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = aws_params(&server, "sqs");
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "aws_credentials", &params, None)
        .await
        .unwrap();
    // seal before it took `X-Amz-Target` cannot call SQS, so the connection
    // is left readable.
    let Some(stored) = stored else {
        assert!(!policy::seal_takes_amz_target());
        return;
    };
    assert!(is_sealed(&stored["aws_secret_access_key"]));
    assert!(is_sealed(&stored["aws_session_token"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));
    assert!(
        !without_sealed(&stored)
            .to_string()
            .contains("session-CANARY")
    );

    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(1)
        .mount(&server)
        .await;
    let body = b"{\"MaxResults\":10}".to_vec();
    let response = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "aws_credentials",
            &stored,
            "POST",
            &format!("{}/", server.uri()),
            [
                (
                    "Content-Type".to_owned(),
                    "application/x-amz-json-1.0".to_owned(),
                ),
                ("X-Amz-Target".to_owned(), "AmazonSQS.ListQueues".to_owned()),
                // An agent's own signing headers are dropped, not sent on.
                (
                    "Authorization".to_owned(),
                    "AWS4-HMAC-SHA256 forged".to_owned(),
                ),
                ("X-Amz-Date".to_owned(), "19700101T000000Z".to_owned()),
                ("X-Amz-Security-Token".to_owned(), "forged".to_owned()),
                ("X-Amz-Content-Sha256".to_owned(), "forged".to_owned()),
            ],
            Some(body.clone()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 200);

    let received = &server.received_requests().await.unwrap()[0];
    let headers = received_headers(received);
    let scope = testing::check_sigv4("POST", "/", None, &headers, &body, SECRET).unwrap();
    assert_eq!(scope.access_key_id, "AKIAIOSFODNN7EXAMPLE");
    assert_eq!(
        (scope.region.as_str(), scope.service.as_str()),
        ("eu-west-1", "sqs")
    );
    for signed in ["host", "x-amz-target", "x-amz-security-token", "x-amz-date"] {
        assert!(
            scope.signed_headers.iter().any(|name| name == signed),
            "{signed}"
        );
    }
    let token = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-amz-security-token"))
        .map(|(_, value)| value.as_str());
    assert_eq!(token, Some("session-CANARY"));
    assert!(!format!("{headers:?}").contains("forged"));
}

#[tokio::test]
async fn an_s3_key_signs_requests_and_copies_between_buckets() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let params = json!({
        "access_key_id": "AKIAIOSFODNN7EXAMPLE",
        "secret_access_key": SECRET,
        "region": "us-east-1",
        "endpoint": server.uri(),
    });
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "s3_compatible", &params, None)
        .await
        .unwrap();
    // seal before it let a whole endpoint copy between buckets cannot do what
    // the storage agent does, so the connection is left readable.
    let Some(stored) = stored else {
        assert!(!policy::seal_copies_from_any_bucket());
        return;
    };
    assert!(is_sealed(&stored["secret_access_key"]));

    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let send = |method: &'static str, path: &'static str, headers: Vec<(String, String)>| {
        let (sealed, stored, url) = (&sealed, &stored, format!("{}{path}", server.uri()));
        async move {
            sealed
                .send_bounded(
                    TENANT,
                    CONNECTION,
                    "s3_compatible",
                    stored,
                    method,
                    &url,
                    headers,
                    None,
                    64 * 1024,
                )
                .await
        }
    };
    send("GET", "/bucket/object.txt", Vec::new()).await.unwrap();
    // A method no URL is presigned for goes by the connection's other rule.
    send("POST", "/bucket/object.txt?uploads", Vec::new())
        .await
        .unwrap();
    send(
        "PUT",
        "/bucket/copy.txt",
        vec![(
            "x-amz-copy-source".to_owned(),
            "/other-bucket/original.txt".to_owned(),
        )],
    )
    .await
    .unwrap();

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 3);
    for request in &received {
        let headers = received_headers(request);
        let scope = testing::check_sigv4(
            request.method.as_str(),
            request.url.path(),
            request.url.query(),
            &headers,
            &[],
            SECRET,
        )
        .unwrap();
        assert_eq!(scope.service, "s3");
    }
    assert!(
        received_headers(&received[2])
            .iter()
            .any(|(name, value)| name == "x-amz-copy-source"
                && value == "/other-bucket/original.txt")
    );
}

#[tokio::test]
async fn a_database_url_is_stored_as_its_sealed_password_and_its_target() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let url = format!("postgres://app:{SECRET}@db.example.com:6432/orders?sslmode=verify-full");

    let stored = sealed
        .seal_parameters(
            TENANT,
            CONNECTION,
            "postgres",
            &json!({"database_url": url}),
            None,
        )
        .await
        .unwrap()
        .expect("a verified Postgres connection is sealed");
    assert!(is_sealed(&stored["database_url"]));
    assert_eq!(
        stored["database_target"],
        "postgres://app@db.example.com:6432/orders"
    );
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // Saved again untouched, it stays as it is.
    let again = sealed
        .seal_parameters(TENANT, CONNECTION, "postgres", &stored, Some(&stored))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again, stored);

    // A URL seal could not log in for is refused: it is not stored whole.
    let odd = json!({
        "database_url": format!(
            "postgres://app:{SECRET}@db.example.com/orders?sslmode=verify-full&sslrootcert=/ca.pem"
        ),
    });
    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "postgres", &odd, None)
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::CannotSeal { .. }), "{error}");
    assert!(!error.to_string().contains(SECRET));

    // A URL that does not ask for a verified server is sealed for what it
    // asks, by a seal that can log in so; an earlier seal leaves it whole.
    let unverified = json!({
        "database_url": format!("postgres://app:{SECRET}@db.example.com/orders?sslmode=require"),
    });
    let stored = sealed
        .seal_parameters(TENANT, CONNECTION, "postgres", &unverified, None)
        .await
        .unwrap();
    match stored {
        Some(stored) => {
            assert!(policy::seal_logs_in_unverified());
            assert!(is_sealed(&stored["database_url"]));
            assert_eq!(
                stored["database_target"],
                "postgres://app@db.example.com:5432/orders?sslmode=require"
            );
            assert!(!without_sealed(&stored).to_string().contains(SECRET));
        }
        None => assert!(!policy::seal_logs_in_unverified()),
    }
}

#[tokio::test]
async fn a_webhooks_secret_token_registers_one_url_and_is_checked_without_being_read() {
    let token = "123456:ABC-DEF_canary";
    let secret = "0123456789abcdef-webhook-CANARY";
    let webhook_url = "https://runtime.example.com/api/events/acme/webhook/telegram/c-1";
    let server = MockServer::start().await;
    // seal puts the bot token in the path and the secret token in the form.
    Mock::given(method("POST"))
        .and(path(format!("/bot{token}/setWebhook")))
        .and(wiremock::matchers::body_string_contains(format!(
            "secret_token={secret}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"ok\":true}"))
        .expect(1)
        .mount(&server)
        .await;
    let sealed = sealed_standing_in(&server, &["telegram_bot"]);
    let mut connection = sealed
        .seal_parameters(
            TENANT,
            CONNECTION,
            "telegram_bot",
            &json!({"bot_token": token}),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    let marker = sealed
        .seal_webhook_secret(TENANT, CONNECTION, Some(webhook_url), secret)
        .await
        .unwrap();
    assert!(is_sealed(&marker));
    assert!(!marker.to_string().contains(secret));
    assert!(sealed.webhook_secret_is_current(CONNECTION, Some(webhook_url), &marker));
    // Another connection's, or one for a URL since changed, is not.
    assert!(!sealed.webhook_secret_is_current("another-connection", Some(webhook_url), &marker));
    assert!(!sealed.webhook_secret_is_current(
        CONNECTION,
        Some("https://elsewhere.example.com/hook"),
        &marker
    ));
    assert!(!sealed.webhook_secret_is_current(CONNECTION, None, &marker));

    // Sealed with no URL to register, a token is only ever checked: it can
    // be sent nowhere, registration included.
    let checked_only = sealed
        .seal_webhook_secret(TENANT, CONNECTION, None, secret)
        .await
        .unwrap();
    assert!(sealed.webhook_secret_is_current(CONNECTION, None, &checked_only));
    assert!(!sealed.webhook_secret_is_current(CONNECTION, Some(webhook_url), &checked_only));
    assert_eq!(
        sealed
            .verify_webhook_secret(TENANT, CONNECTION, &checked_only, secret)
            .await,
        Ok(true)
    );
    assert_eq!(
        sealed
            .verify_webhook_secret(TENANT, CONNECTION, &checked_only, "another-token")
            .await,
        Ok(false)
    );

    // Registration presents both, for that URL only.
    connection[policy::WEBHOOK_SECRET_FIELD] = marker.clone();
    let register = |url: &'static str| {
        let (sealed, connection, endpoint) =
            (&sealed, &connection, format!("{}/setWebhook", server.uri()));
        async move {
            let form = format!(
                "url={}&allowed_updates=%5B%22message%22%5D",
                urlencoding::encode(url)
            );
            sealed
                .send_bounded(
                    TENANT,
                    CONNECTION,
                    "telegram_bot",
                    connection,
                    "POST",
                    &endpoint,
                    [(
                        "content-type".to_owned(),
                        "application/x-www-form-urlencoded".to_owned(),
                    )],
                    Some(form.into_bytes()),
                    64 * 1024,
                )
                .await
        }
    };
    assert_eq!(register(webhook_url).await.unwrap().status, 200);
    // Telegram would send the token to whatever URL is registered.
    let elsewhere = register("https://attacker.example.com/hook").await;
    assert!(
        matches!(elsewhere, Err(SendError::Seal(_))),
        "{elsewhere:?}"
    );

    // A call's token is checked against it; nothing reads it.
    let check = |presented: &'static str| {
        let (sealed, marker) = (&sealed, &marker);
        async move {
            sealed
                .verify_webhook_secret(TENANT, CONNECTION, marker, presented)
                .await
        }
    };
    assert_eq!(check(secret).await, Ok(true));
    assert_eq!(check("0123456789abcdef-webhook-CANARX").await, Ok(false));
    assert_eq!(check("").await, Ok(false));
    // It is this connection's: presented for another, it does not open.
    assert!(
        sealed
            .verify_webhook_secret(TENANT, "another-connection", &marker, secret)
            .await
            .is_err()
    );
    // A request that is not the webhook's registration does not present it.
    let reply = sealed
        .send_bounded(
            TENANT,
            CONNECTION,
            "telegram_bot",
            &connection,
            "POST",
            &format!("{}/sendMessage", server.uri()),
            [],
            None,
            64 * 1024,
        )
        .await;
    assert!(matches!(reply, Err(SendError::Seal(_))), "{reply:?}");
}

/// seal in this process gives an answer as long as the host gives the
/// request: a model answering a long prompt is not cut off at seal's 60 s.
#[test]
fn seal_waits_as_long_as_the_host_lets_a_request_wait() {
    let mut limits = seal_broker::broker::Limits::default();
    super::allow_the_callers_deadline(&mut limits);
    assert_eq!(limits.first_byte_timeout, super::REQUEST_DEADLINE);
    assert_eq!(limits.buffered_total_timeout, super::REQUEST_DEADLINE);
    // A longer one is kept.
    limits.first_byte_timeout = std::time::Duration::from_secs(600);
    super::allow_the_callers_deadline(&mut limits);
    assert_eq!(
        limits.first_byte_timeout,
        std::time::Duration::from_secs(600)
    );
}

// ---- Secrets sealed where they are entered ---------------------------------

/// What a caller does with secrets it enters: marks each in the parameters,
/// asks for an offer, seals them under it, and saves with the envelope.
async fn entered_and_saved(
    sealed: &SealedCredentials,
    connection: &str,
    integration_id: &str,
    readable: &Value,
) -> Result<Value, SealingError> {
    let (mut parameters, secrets) = testing::enter(integration_id, readable);
    // As the service takes a database's target from a caller.
    if let Some(target) = parameters
        .get(policy::PG_TARGET_FIELD)
        .and_then(Value::as_str)
    {
        parameters[policy::PG_TARGET_FIELD] =
            json!(policy::target_as_entered(target).expect("a target"));
    }
    let offered = sealed
        .offer(TENANT, connection, integration_id, &parameters)
        .await?
        .expect("a secret was entered");
    let intake = testing::seal_under(
        &serde_json::to_value(&offered.offer).unwrap(),
        &offered.fields,
        &secrets,
    );
    sealed
        .admit_parameters(
            TENANT,
            connection,
            integration_id,
            &parameters,
            None,
            Some(&intake),
        )
        .await
        .map(|stored| stored.expect("the connection is sealed"))
}

#[tokio::test]
async fn a_secret_sealed_where_it_was_entered_is_stored_and_sent_by_seal() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/orders"))
        .and(header("authorization", format!("Bearer {SECRET}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("orders"))
        .mount(&server)
        .await;
    let sealed = sealed_for(&server);

    let stored = entered_and_saved(&sealed, CONNECTION, "http_bearer", &bearer_params(&server))
        .await
        .unwrap();

    assert!(is_sealed(&stored["token"]));
    assert!(!has_entered_values(&stored));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));
    // What seal made is what sealing here makes: the same policy.
    let here = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    assert_eq!(
        stored["token"][SEALED_MARKER]["policy"],
        here["token"][SEALED_MARKER]["policy"]
    );
    let response = sealed
        .send(
            TENANT,
            CONNECTION,
            "http_bearer",
            &stored,
            get(format!("{}/api/orders", server.uri())),
        )
        .await
        .unwrap();
    assert_eq!(text(response).await, "orders");
}

#[tokio::test]
async fn a_readable_secret_from_a_caller_is_refused() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);

    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &bearer_params(&server),
            None,
            None,
        )
        .await
        .unwrap_err();

    assert!(
        matches!(&error, SealingError::MustBeSealed { field } if field == "token"),
        "{error}"
    );
    assert!(!error.to_string().contains(SECRET));
}

#[tokio::test]
async fn an_offer_names_the_connection_and_one_policy_for_each_secret() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let (parameters, _) = testing::enter("http_bearer", &bearer_params(&server));

    let offered = sealed
        .offer(TENANT, CONNECTION, "http_bearer", &parameters)
        .await
        .unwrap()
        .unwrap();

    let offer = serde_json::to_value(&offered.offer).unwrap();
    assert_eq!(offer["keyset"], TENANT);
    assert_eq!(offer["item"], CONNECTION);
    assert_eq!(offer["field"], seal_format::INTAKE_FIELD);
    assert_eq!(
        offer["policy"]["intake"]["outputs"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["token"]
    );
    assert_eq!(
        offered.fields.get("token").map(String::as_str),
        Some("token")
    );
    assert!(!offer.to_string().contains(SECRET));

    // Parameters that enter no secret need no offer.
    assert!(
        sealed
            .offer(
                TENANT,
                CONNECTION,
                "http_bearer",
                &json!({"base_url": "https://api.example.com"})
            )
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn secrets_sealed_for_one_destination_are_not_stored_for_another() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let (parameters, secrets) = testing::enter("http_bearer", &bearer_params(&server));
    let offered = sealed
        .offer(TENANT, CONNECTION, "http_bearer", &parameters)
        .await
        .unwrap()
        .unwrap();
    let intake = testing::seal_under(
        &serde_json::to_value(&offered.offer).unwrap(),
        &offered.fields,
        &secrets,
    );

    // The envelope, saved beside another base URL: a captured request with
    // its destination changed.
    let mut moved = parameters.clone();
    moved["base_url"] = json!(format!("{}/elsewhere", server.uri()));
    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &moved,
            None,
            Some(&intake),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Stale), "{error}");

    // Nor for another connection, or another tenant.
    let other = "0b0e2c1a-58a1-4f0e-8f0b-1d4d6f1f3a55";
    let error = sealed
        .admit_parameters(
            TENANT,
            other,
            "http_bearer",
            &parameters,
            None,
            Some(&intake),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");
    let error = sealed
        .admit_parameters(
            "another-tenant",
            CONNECTION,
            "http_bearer",
            &parameters,
            None,
            Some(&intake),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");

    // As it was offered, it is stored.
    sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &parameters,
            None,
            Some(&intake),
        )
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_envelope_and_the_secrets_marked_as_entered_go_together() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let (parameters, secrets) = testing::enter("http_bearer", &bearer_params(&server));
    let offered = sealed
        .offer(TENANT, CONNECTION, "http_bearer", &parameters)
        .await
        .unwrap()
        .unwrap();
    let offer = serde_json::to_value(&offered.offer).unwrap();
    let intake = testing::seal_under(&offer, &offered.fields, &secrets);

    // Marked as entered, and no envelope.
    let error = sealed
        .admit_parameters(TENANT, CONNECTION, "http_bearer", &parameters, None, None)
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");

    // An envelope, and nothing marked as entered.
    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &json!({"base_url": parameters["base_url"]}),
            None,
            Some(&intake),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");

    // An envelope that leaves out a secret marked as entered.
    let empty = testing::seal_under(&offer, &offered.fields, &Default::default());
    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &parameters,
            None,
            Some(&empty),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");

    // What is not an envelope at all.
    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &parameters,
            None,
            Some(&json!({"token": SECRET})),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");
    assert!(!error.to_string().contains(SECRET));

    // A stored value is no intake envelope: it cannot be given a new policy.
    let stored = seal(&sealed, CONNECTION, &bearer_params(&server)).await;
    let error = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "http_bearer",
            &parameters,
            None,
            Some(&stored["token"][SEALED_MARKER]["envelope"]),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");

    // A secret entered at the engine is readable there, and a marker is not
    // a secret.
    let error = sealed
        .seal_parameters(TENANT, CONNECTION, "http_bearer", &parameters, None)
        .await
        .unwrap_err();
    assert!(matches!(error, SealingError::Intake(_)), "{error}");
}

#[tokio::test]
async fn an_update_enters_one_secret_and_keeps_another_sealed() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let readable = json!({"bot_token": "xoxb-first", "signing_secret": SECRET});
    let stored = entered_and_saved(&sealed, CONNECTION, "slack_bot", &readable)
        .await
        .unwrap();
    assert!(is_sealed(&stored["bot_token"]) && is_sealed(&stored["signing_secret"]));

    // The token is entered again; the signing secret stays as it is held.
    let mut merged = stored.clone();
    merged["bot_token"] = entered();
    let offered = sealed
        .offer(TENANT, CONNECTION, "slack_bot", &merged)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offered.fields.keys().collect::<Vec<_>>(), ["bot_token"]);
    let intake = testing::seal_under(
        &serde_json::to_value(&offered.offer).unwrap(),
        &offered.fields,
        &[("bot_token".to_owned(), "xoxb-second".to_owned())].into(),
    );
    let updated = sealed
        .admit_parameters(
            TENANT,
            CONNECTION,
            "slack_bot",
            &merged,
            Some(&stored),
            Some(&intake),
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(updated["signing_secret"], stored["signing_secret"]);
    assert!(is_sealed(&updated["bot_token"]));
    assert_ne!(updated["bot_token"], stored["bot_token"]);
}

#[tokio::test]
async fn a_database_password_is_entered_beside_where_it_may_go() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let url = format!("postgres://app:{SECRET}@db.example.com:5432/orders?sslmode=verify-full");

    // A caller splits the URL: the password is the secret.
    let (parameters, secrets) = testing::enter("postgres", &json!({"database_url": url}));
    assert!(is_entered(&parameters["database_url"]));
    assert_eq!(
        secrets.get("database_url").map(String::as_str),
        Some(SECRET)
    );
    assert!(!parameters.to_string().contains(SECRET));
    // The URL goes beside it without the password, as it was typed, and is
    // held to the rules of a whole one.
    assert_eq!(
        parameters["database_target"],
        "postgres://app@db.example.com:5432/orders?sslmode=verify-full"
    );
    let target = policy::target_as_entered(parameters["database_target"].as_str().unwrap());
    assert_eq!(
        target.as_deref(),
        Ok("postgres://app@db.example.com:5432/orders")
    );
    assert_eq!(
        policy::target_as_entered(&url),
        Err(policy::TargetRefused::HoldsThePassword)
    );
    for refused in [
        // Does not say how its session is protected, or asks for what seal
        // has no mode for.
        "postgres://app@db.example.com/orders",
        "postgres://app@db.example.com/orders?sslmode=prefer",
        "postgres://app@db.example.com/orders?sslmode=require&options=x",
        "https://app@db.example.com/orders?sslmode=require",
        "postgres://db.example.com/orders?sslmode=require",
    ] {
        assert_eq!(
            policy::target_as_entered(refused),
            Err(policy::TargetRefused::NotATarget),
            "{refused}"
        );
    }

    let stored = entered_and_saved(
        &sealed,
        CONNECTION,
        "postgres",
        &json!({"database_url": url}),
    )
    .await
    .unwrap();
    assert!(is_sealed(&stored["database_url"]));
    assert_eq!(stored["database_target"], target.unwrap());
    // As the engine stores one entered at the server.
    let here = sealed
        .seal_parameters(
            TENANT,
            CONNECTION,
            "postgres",
            &json!({"database_url": url}),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["database_target"], here["database_target"]);
    assert_eq!(
        stored["database_url"][SEALED_MARKER]["policy"],
        here["database_url"][SEALED_MARKER]["policy"]
    );
}

#[tokio::test]
async fn an_mcp_connections_extra_headers_are_entered_under_names_the_offer_gives() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let readable = json!({
        "url": format!("{}/mcp", server.uri()),
        "auth_mode": "bearer",
        "bearer_token": SECRET,
        "extra_headers": {"X-Tenant-Key": "header-CANARY"},
    });
    let (parameters, secrets) = testing::enter("mcp", &readable);
    assert!(is_entered(&parameters["extra_headers"]["X-Tenant-Key"]));
    assert_eq!(secrets.len(), 2);

    let offered = sealed
        .offer(TENANT, CONNECTION, "mcp", &parameters)
        .await
        .unwrap()
        .unwrap();
    let field = &offered.fields["extra_headers.X-Tenant-Key"];
    assert_eq!(field, &policy::extra_header_field("X-Tenant-Key"));

    let stored = entered_and_saved(&sealed, CONNECTION, "mcp", &readable)
        .await
        .unwrap();
    assert!(is_sealed(&stored["bearer_token"]));
    assert!(is_sealed(&stored["extra_headers"]["X-Tenant-Key"]));
    let clear = without_sealed(&stored).to_string();
    assert!(!clear.contains(SECRET) && !clear.contains("header-CANARY"));
}

#[tokio::test]
async fn one_save_enters_no_more_secrets_than_an_envelope_holds() {
    let server = MockServer::start().await;
    let sealed = sealed_for(&server);
    let headers: serde_json::Map<String, Value> = (0..=MAX_ENTERED_SECRETS)
        .map(|n| (format!("X-Header-{n}"), entered()))
        .collect();
    let parameters = json!({
        "url": format!("{}/mcp", server.uri()),
        "auth_mode": "none",
        "extra_headers": headers,
    });

    let error = sealed
        .offer(TENANT, CONNECTION, "mcp", &parameters)
        .await
        .unwrap_err();

    assert!(matches!(error, SealingError::Intake(_)), "{error}");
}

#[tokio::test]
async fn a_sendgrid_api_key_is_sent_only_to_its_regions_allowed_paths() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v3/mail/send"))
        .and(header("Authorization", format!("Bearer {SECRET}").as_str()))
        .and(header("on-behalf-of", "subuser-1"))
        .respond_with(ResponseTemplate::new(202).insert_header("x-message-id", "msg-123"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v3/templates/d-123"))
        .and(header("Authorization", format!("Bearer {SECRET}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":"d-123"}"#))
        .expect(1)
        .mount(&server)
        .await;

    let standing_in = sealed_standing_in(&server, &["sendgrid_api_key"]);
    let stored = entered_and_saved(
        &standing_in,
        CONNECTION,
        "sendgrid_api_key",
        &json!({
            "api_key": SECRET,
            "region": "global",
            "default_from": "noreply@example.com",
        }),
    )
    .await
    .unwrap();
    assert!(is_sealed(&stored["api_key"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // Allowed exact and subpath endpoints succeed with seal-injected Bearer auth.
    let response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "sendgrid_api_key",
            &stored,
            "POST",
            &format!("{}/v3/mail/send", server.uri()),
            headers(&[
                ("authorization", "Bearer agent-supplied"),
                ("on-behalf-of", "subuser-1"),
            ]),
            Some(b"{}".to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(response.status, 202);
    assert!(
        response
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-message-id") && value == "msg-123")
    );

    let tpl_response = standing_in
        .send(
            TENANT,
            CONNECTION,
            "sendgrid_api_key",
            &stored,
            get(format!("{}/v3/templates/d-123", server.uri())),
        )
        .await
        .unwrap();
    assert_eq!(tpl_response.status(), 200);

    // Credential-management, admin, traversal, and lookalike paths on the same
    // host are refused by seal before anything leaves the host.
    for (case, method_name, suffix, expected_code) in [
        (
            "create_api_key",
            "POST",
            "/v3/api_keys",
            SealErrorCode::PolicyDenied,
        ),
        (
            "list_api_keys",
            "GET",
            "/v3/api_keys",
            SealErrorCode::PolicyDenied,
        ),
        (
            "subusers",
            "POST",
            "/v3/subusers",
            SealErrorCode::PolicyDenied,
        ),
        (
            "teammates",
            "POST",
            "/v3/teammates",
            SealErrorCode::PolicyDenied,
        ),
        (
            "path_traversal",
            "POST",
            "/v3/mail/send/../../api_keys",
            SealErrorCode::BadRequest,
        ),
        (
            "prefix_lookalike",
            "GET",
            "/v3/templates_evil",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let error = standing_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "sendgrid_api_key",
                &stored,
                method_name,
                &format!("{}{suffix}", server.uri()),
                headers(&[]),
                Some(b"{\"name\":\"workflow-key\"}".to_vec()),
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(SECRET));
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    // Real region and path pinning without a stand-in: a global key cannot
    // reach `/v3/api_keys`, the EU host, or an arbitrary host, and an EU key
    // cannot reach `/v3/api_keys` or the global host.
    let real = SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[9_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let global_stored = entered_and_saved(
        &real,
        CONNECTION,
        "sendgrid_api_key",
        &json!({"api_key": SECRET, "region": "global"}),
    )
    .await
    .unwrap();
    for (case, url, expected_code) in [
        (
            "global_api_keys",
            "https://api.sendgrid.com/v3/api_keys",
            SealErrorCode::PolicyDenied,
        ),
        (
            "global_subusers",
            "https://api.sendgrid.com/v3/subusers",
            SealErrorCode::PolicyDenied,
        ),
        (
            "global_teammates",
            "https://api.sendgrid.com/v3/teammates",
            SealErrorCode::PolicyDenied,
        ),
        (
            "global_traversal",
            "https://api.sendgrid.com/v3/mail/send/../../api_keys",
            SealErrorCode::BadRequest,
        ),
        (
            "global_to_eu",
            "https://api.eu.sendgrid.com/v3/mail/send",
            SealErrorCode::PolicyDenied,
        ),
        (
            "global_to_other",
            "https://elsewhere.example.com/v3/mail/send",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let error = real
            .send(
                TENANT,
                CONNECTION,
                "sendgrid_api_key",
                &global_stored,
                get(url.to_owned()),
            )
            .await
            .expect_err(case);
        assert_eq!(error.code, expected_code, "{case}");
        assert!(!error.detail.contains(SECRET));
    }

    let eu_stored = entered_and_saved(
        &real,
        "1f2c5f0e-2a55-4b1c-9d0a-0d6a6a2f8f11",
        "sendgrid_api_key",
        &json!({"api_key": SECRET, "region": "eu"}),
    )
    .await
    .unwrap();
    for (case, url) in [
        ("eu_api_keys", "https://api.eu.sendgrid.com/v3/api_keys"),
        ("eu_to_global", "https://api.sendgrid.com/v3/mail/send"),
        ("eu_to_other", "https://elsewhere.example.com/v3/mail/send"),
    ] {
        let error = real
            .send(
                TENANT,
                "1f2c5f0e-2a55-4b1c-9d0a-0d6a6a2f8f11",
                "sendgrid_api_key",
                &eu_stored,
                get(url.to_owned()),
            )
            .await
            .expect_err(case);
        assert_eq!(error.code, SealErrorCode::PolicyDenied, "{case}");
        assert!(!error.detail.contains(SECRET));
    }

    // Changing `default_from` preserves the sealed key; changing `region`
    // moves the destination and requires re-entering `api_key`.
    let mut updated_from = global_stored.clone();
    updated_from["default_from"] = json!("support@example.com");
    let kept = real
        .admit_parameters(
            TENANT,
            CONNECTION,
            "sendgrid_api_key",
            &updated_from,
            Some(&global_stored),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept["api_key"], global_stored["api_key"]);

    let mut moved_region = global_stored.clone();
    moved_region["region"] = json!("eu");
    let error = real
        .admit_parameters(
            TENANT,
            CONNECTION,
            "sendgrid_api_key",
            &moved_region,
            Some(&global_stored),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        SealingError::SecretRequired { ref field } if field == "api_key"
    ));
}

#[tokio::test]
async fn a_twilio_credential_is_allowed_only_on_its_scoped_subpaths() {
    use base64::Engine;

    let account_sid = "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let other_sid = "ACbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let expected_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{account_sid}:{SECRET}"))
    );
    let params = json!({
        "account_sid": account_sid,
        "auth_token": SECRET,
    });

    // Under production policy (no api_bases stand-in), seal refuses the bare
    // Account resource (which echoes AuthToken), Keys.json, other accounts,
    // and prefix-boundary bypass attempts without touching the network.
    let server = MockServer::start().await;
    let prod_sealed = sealed_for(&server);
    let prod_stored = entered_and_saved(&prod_sealed, CONNECTION, "twilio_credentials", &params)
        .await
        .unwrap();
    assert!(is_sealed(&prod_stored["auth_token"]));
    assert!(!without_sealed(&prod_stored).to_string().contains(SECRET));

    for (case, refused_url) in [
        (
            "bare account xml",
            format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}"),
        ),
        (
            "account json",
            format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}.json"),
        ),
        (
            "keys endpoint",
            format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Keys.json"),
        ),
        (
            "other account",
            format!("https://api.twilio.com/2010-04-01/Accounts/{other_sid}/Messages.json"),
        ),
        (
            "messages json suffix bypass",
            format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json.evil"),
        ),
        (
            "messages prefix boundary bypass",
            format!(
                "https://api.twilio.com/2010-04-01/Accounts/{account_sid}/MessagesExtra/SM1.json"
            ),
        ),
        (
            "untrusted host",
            format!("https://evil.example.com/2010-04-01/Accounts/{account_sid}/Messages.json"),
        ),
    ] {
        let error = prod_sealed
            .send_bounded(
                TENANT,
                CONNECTION,
                "twilio_credentials",
                &prod_stored,
                "GET",
                &refused_url,
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        assert!(
            matches!(&error, SendError::Seal(seal_err) if seal_err.code == SealErrorCode::PolicyDenied),
            "{case}: {error:?}"
        );
    }

    // Against a local stand-in server, allowed sub-paths get HTTP Basic auth
    // attached by seal while disallowed account-root/key paths are denied.
    for allowed_path in [
        "/Messages.json",
        "/Messages/SMaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json",
        "/Calls.json",
        "/IncomingPhoneNumbers.json",
    ] {
        Mock::given(path(allowed_path))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
    }

    let stand_in_sealed = sealed_standing_in(&server, &["twilio_credentials"]);
    let stand_in_stored =
        entered_and_saved(&stand_in_sealed, CONNECTION, "twilio_credentials", &params)
            .await
            .unwrap();

    for (verb, allowed_path) in [
        ("GET", "/Messages.json?PageSize=5"),
        ("GET", "/Messages/SMaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json"),
        ("POST", "/Calls.json"),
        ("GET", "/IncomingPhoneNumbers.json"),
    ] {
        let response = stand_in_sealed
            .send_bounded(
                TENANT,
                CONNECTION,
                "twilio_credentials",
                &stand_in_stored,
                verb,
                &format!("{}{allowed_path}", server.uri()),
                headers(&[("Authorization", "Basic Zm9yZ2VkOmZvcmdlZA==")]),
                None,
                64 * 1024,
            )
            .await
            .unwrap_or_else(|err| panic!("{verb} {allowed_path}: {err:?}"));
        assert_eq!(response.status, 200, "{verb} {allowed_path}");
    }

    for (verb, refused_path) in [
        ("GET", "/"),
        ("GET", "/.json"),
        ("POST", "/Keys.json"),
        ("GET", "/MessagesExtra/SM1.json"),
    ] {
        let error = stand_in_sealed
            .send_bounded(
                TENANT,
                CONNECTION,
                "twilio_credentials",
                &stand_in_stored,
                verb,
                &format!("{}{refused_path}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(refused_path);
        assert!(
            matches!(&error, SendError::Seal(seal_err) if seal_err.code == SealErrorCode::PolicyDenied),
            "{verb} {refused_path}: {error:?}"
        );
    }

    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_zapier_client_secret_and_token_stay_on_allowed_endpoints() {
    let server = MockServer::start().await;
    let params = json!({
        "client_id": "cid-zapier-test",
        "client_secret": SECRET,
    });

    // Under production policy (no api_bases stand-in), client_secret is sealed,
    // plaintext never leaks, and missing/blank client_id fails closed.
    let real = SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[11_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let stored = entered_and_saved(&real, CONNECTION, "zapier_client_credentials", &params)
        .await
        .unwrap();
    assert!(is_sealed(&stored["client_secret"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));
    assert_eq!(
        request_fields("zapier_client_credentials", &stored),
        Vec::<String>::new()
    );

    let blank_id_err = real
        .seal_parameters(
            TENANT,
            CONNECTION,
            "zapier_client_credentials",
            &json!({"client_id": "   ", "client_secret": SECRET}),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(blank_id_err, SealingError::CannotSeal { .. }));

    // seal refuses sending client_secret anywhere other than the exact
    // Zapier OAuth token endpoint before touching the network.
    for (case, url) in [
        ("api_host", "https://api.zapier.com/v2/zaps"),
        ("token_extra_path", "https://zapier.com/oauth/token/extra"),
        ("oauth_authorize", "https://zapier.com/oauth/authorize"),
        ("evil_host", "https://evil.example.com/oauth/token"),
    ] {
        let err = real
            .token_request(
                TENANT,
                CONNECTION,
                &stored,
                &["client_secret"],
                url,
                "application/x-www-form-urlencoded",
                None,
                b"grant_type=client_credentials&client_id=cid-zapier-test&scope=external&audience=zapier.com"
                    .to_vec(),
            )
            .await
            .err()
            .expect(case);
        assert!(err.permanent, "{case}");
        assert!(
            err.message.contains(SealErrorCode::PolicyDenied.as_str()),
            "{case}"
        );
        assert!(!err.message.contains(SECRET), "{case}");
    }

    // Seal a synthetic access_token under the exact `api` definition produced
    // for `zapier_client_credentials` (matching what seal mints from the token
    // endpoint response), and verify runtime path-prefix enforcement both
    // against production URLs and against a local stand-in server.
    async fn seal_minted_token(sealed: &SealedCredentials, params: &Value, token: &str) -> Value {
        let policies =
            policy::policies("zapier_client_credentials", params, &sealed.allowances).unwrap();
        let api_def = policies["client_secret"]
            .definitions
            .get(&seal_format::PolicyName::new("api").unwrap())
            .unwrap()
            .clone();
        let token_policy = seal_format::Policy {
            rules: api_def.rules,
            definitions: BTreeMap::new(),
            shared: false,
            verify: None,
            intake: None,
        };
        let (keyset, kid, public) = sealed.sealing_key(TENANT).await.unwrap();
        let item_id = seal_format::ItemId::new(CONNECTION).unwrap();
        let field = seal_format::FieldName::new(policy::ACCESS_TOKEN_FIELD).unwrap();
        let envelope = seal_format::seal(
            &public,
            &kid,
            seal_format::Binding {
                keyset: &keyset,
                item: &item_id,
                field: &field,
            },
            token.as_bytes(),
            &token_policy,
        )
        .unwrap();
        oauth::marker_of(&serde_json::to_string(&envelope).unwrap()).unwrap()
    }

    let minted_canary = "zapier-access-CANARY";
    let mut real_presenting = stored.clone();
    real_presenting[policy::ACCESS_TOKEN_FIELD] =
        seal_minted_token(&real, &params, minted_canary).await;
    assert_eq!(
        request_fields("zapier_client_credentials", &real_presenting),
        ["access_token"]
    );

    for (case, url, expected_code) in [
        (
            "workflow_profile_disallowed",
            "https://api.zapier.com/v1/profiles/me",
            SealErrorCode::PolicyDenied,
        ),
        (
            "workflow_zaps_disallowed",
            "https://api.zapier.com/v2/zaps",
            SealErrorCode::PolicyDenied,
        ),
        (
            "authentications",
            "https://api.zapier.com/v2/authentications",
            SealErrorCode::PolicyDenied,
        ),
        (
            "authorize",
            "https://api.zapier.com/v2/authorize",
            SealErrorCode::PolicyDenied,
        ),
        (
            "sdk_client_credentials",
            "https://api.zapier.com/sdk/v1/client-credentials",
            SealErrorCode::PolicyDenied,
        ),
        (
            "connections_admin",
            "https://api.zapier.com/connections/v1/webhooks",
            SealErrorCode::PolicyDenied,
        ),
        (
            "prefix_lookalike_inboxes",
            "https://api.zapier.com/trigger-inbox/v1/inboxes_admin",
            SealErrorCode::PolicyDenied,
        ),
        (
            "prefix_lookalike_tables",
            "https://api.zapier.com/tables/v2/tables_export",
            SealErrorCode::PolicyDenied,
        ),
        (
            "path_traversal",
            "https://api.zapier.com/tables/v2/tables/../../../v2/authentications",
            SealErrorCode::BadRequest,
        ),
        (
            "token_host_not_api",
            "https://zapier.com/oauth/token",
            SealErrorCode::PolicyDenied,
        ),
        (
            "other_host",
            "https://elsewhere.example.com/tables/v2/tables",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let error = real
            .send_bounded(
                TENANT,
                CONNECTION,
                "zapier_client_credentials",
                &real_presenting,
                "GET",
                url,
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(minted_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    // Against a local stand-in server, allowed operational routes get the
    // sealed Bearer token (replacing any agent-supplied Authorization header),
    // while disallowed routes on the same host are denied by seal.
    for (verb, allowed_path) in [
        ("GET", "/actions/v1/stored-actions"),
        ("GET", "/actions/v2/runs/r1"),
        ("GET", "/tables/v2/tables"),
        ("POST", "/tables/v2/tables/t1/records/query"),
        ("GET", "/trigger-inbox/v1/inboxes"),
    ] {
        Mock::given(method(verb))
            .and(path(allowed_path))
            .and(header(
                "Authorization",
                format!("Bearer {minted_canary}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
    }

    let stand_in = sealed_standing_in(&server, &["zapier_client_credentials"]);
    let mut stand_in_presenting =
        entered_and_saved(&stand_in, CONNECTION, "zapier_client_credentials", &params)
            .await
            .unwrap();
    stand_in_presenting[policy::ACCESS_TOKEN_FIELD] =
        seal_minted_token(&stand_in, &params, minted_canary).await;

    for (verb, allowed_path) in [
        ("GET", "/actions/v1/stored-actions"),
        ("GET", "/actions/v2/runs/r1"),
        ("GET", "/tables/v2/tables"),
        ("POST", "/tables/v2/tables/t1/records/query"),
        ("GET", "/trigger-inbox/v1/inboxes"),
    ] {
        let response = stand_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "zapier_client_credentials",
                &stand_in_presenting,
                verb,
                &format!("{}{allowed_path}", server.uri()),
                headers(&[("Authorization", "Bearer agent-forged")]),
                None,
                64 * 1024,
            )
            .await
            .expect("allowed Zapier path should succeed");
        assert_eq!(response.status, 200);
    }

    for (case, verb, refused_path, expected_code) in [
        (
            "stand_in_zaps",
            "GET",
            "/v2/zaps",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_authentications",
            "GET",
            "/v2/authentications",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_authorize",
            "POST",
            "/v2/authorize",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_client_credentials",
            "POST",
            "/sdk/v1/client-credentials",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_traversal",
            "GET",
            "/tables/v2/tables/../../../v2/authentications",
            SealErrorCode::BadRequest,
        ),
        (
            "stand_in_lookalike",
            "GET",
            "/tables/v2/tables_export",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let error = stand_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "zapier_client_credentials",
                &stand_in_presenting,
                verb,
                &format!("{}{refused_path}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(minted_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

#[tokio::test]
async fn a_freshdesk_api_key_is_sent_as_basic_username_only_to_allowed_paths() {
    use base64::Engine as _;

    let server = MockServer::start().await;
    let expected_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{SECRET}:X"))
    );
    Mock::given(method("GET"))
        .and(path("/api/v2/tickets"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/tickets/42/reply"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"id":1}"#))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/agents/me"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":7}"#))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/search/tickets"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"results":[],"total":0}"#))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v2/contacts/42"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":42}"#))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/ticket_fields"))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .expect(1)
        .mount(&server)
        .await;

    let standing_in = sealed_standing_in(&server, &["freshdesk_api_key"]);
    let stored = entered_and_saved(
        &standing_in,
        CONNECTION,
        "freshdesk_api_key",
        &json!({
            "subdomain": "acme",
            "api_key": SECRET,
        }),
    )
    .await
    .unwrap();
    assert!(is_sealed(&stored["api_key"]));
    assert!(is_sealed(&stored[policy::FRESHDESK_BASIC_PASSWORD_FIELD]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // Allowed prefix and exact endpoints receive seal-injected Basic auth
    // (`api_key:X`), overriding any agent-supplied Authorization header.
    let list_response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "GET",
            &format!("{}/api/v2/tickets", server.uri()),
            headers(&[("authorization", "Basic Zm9yZ2VkOmZvcmdlZA==")]),
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(list_response.status, 200);

    let reply_response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "POST",
            &format!("{}/api/v2/tickets/42/reply", server.uri()),
            headers(&[("content-type", "application/json")]),
            Some(br#"{"body":"hello"}"#.to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(reply_response.status, 201);

    let me_response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "GET",
            &format!("{}/api/v2/agents/me", server.uri()),
            headers(&[]),
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(me_response.status, 200);

    let search_response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "GET",
            &format!(
                "{}/api/v2/search/tickets?query=%22status%3A2%22",
                server.uri()
            ),
            headers(&[]),
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(search_response.status, 200);

    let contact_update = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "PUT",
            &format!("{}/api/v2/contacts/42", server.uri()),
            headers(&[("content-type", "application/json")]),
            Some(br#"{"job_title":"Support"}"#.to_vec()),
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(contact_update.status, 200);

    let fields_response = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            "GET",
            &format!("{}/api/v2/ticket_fields?type=default_status", server.uri()),
            headers(&[]),
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(fields_response.status, 200);

    // Agent-management (including contact-to-agent promotion), mutating
    // metadata requests, admin routes, traversal, lookalike, and child-of-exact
    // paths on the same host are refused before leaving the host.
    for (case, method_name, suffix, expected_code) in [
        (
            "contact_make_agent",
            "PUT",
            "/api/v2/contacts/42/make_agent",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_make_agent_post",
            "POST",
            "/api/v2/contacts/42/make_agent",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_make_agent_trailing_slash",
            "PUT",
            "/api/v2/contacts/42/make_agent/",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_make_agent_encoded_char",
            "PUT",
            "/api/v2/contacts/42/%6dake_agent",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_make_agent_encoded_slash",
            "PUT",
            "/api/v2/contacts/42%2fmake_agent",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_send_invite",
            "POST",
            "/api/v2/contacts/42/send_invite",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_hard_delete",
            "DELETE",
            "/api/v2/contacts/42/hard_delete",
            SealErrorCode::PolicyDenied,
        ),
        (
            "contact_merge",
            "POST",
            "/api/v2/contacts/merge",
            SealErrorCode::PolicyDenied,
        ),
        (
            "groups_create",
            "POST",
            "/api/v2/groups",
            SealErrorCode::PolicyDenied,
        ),
        (
            "groups_update",
            "PUT",
            "/api/v2/groups/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "groups_delete",
            "DELETE",
            "/api/v2/groups/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "groups_child",
            "GET",
            "/api/v2/groups/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "ticket_fields_create",
            "POST",
            "/api/v2/ticket_fields",
            SealErrorCode::PolicyDenied,
        ),
        (
            "ticket_fields_update",
            "PUT",
            "/api/v2/ticket_fields/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "ticket_fields_delete",
            "DELETE",
            "/api/v2/ticket_fields/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "agents_me_put",
            "PUT",
            "/api/v2/agents/me",
            SealErrorCode::PolicyDenied,
        ),
        (
            "agents_me_delete",
            "DELETE",
            "/api/v2/agents/me",
            SealErrorCode::PolicyDenied,
        ),
        (
            "search_tickets_post",
            "POST",
            "/api/v2/search/tickets",
            SealErrorCode::PolicyDenied,
        ),
        (
            "search_tickets_child",
            "GET",
            "/api/v2/search/tickets/extra",
            SealErrorCode::PolicyDenied,
        ),
        (
            "ticket_reply_wrong_method",
            "GET",
            "/api/v2/tickets/42/reply",
            SealErrorCode::PolicyDenied,
        ),
        (
            "list_agents",
            "GET",
            "/api/v2/agents",
            SealErrorCode::PolicyDenied,
        ),
        (
            "create_agent",
            "POST",
            "/api/v2/agents",
            SealErrorCode::PolicyDenied,
        ),
        (
            "update_agent",
            "PUT",
            "/api/v2/agents/1",
            SealErrorCode::PolicyDenied,
        ),
        (
            "agents_me_child",
            "GET",
            "/api/v2/agents/me/extra",
            SealErrorCode::PolicyDenied,
        ),
        (
            "agents_me_trailing_slash",
            "GET",
            "/api/v2/agents/me/",
            SealErrorCode::PolicyDenied,
        ),
        (
            "agents_me_lookalike",
            "GET",
            "/api/v2/agents/me_evil",
            SealErrorCode::PolicyDenied,
        ),
        ("roles", "GET", "/api/v2/roles", SealErrorCode::PolicyDenied),
        (
            "automations",
            "POST",
            "/api/v2/automations/1/rules",
            SealErrorCode::PolicyDenied,
        ),
        (
            "settings",
            "GET",
            "/api/v2/settings/helpdesk",
            SealErrorCode::PolicyDenied,
        ),
        (
            "email_configs",
            "GET",
            "/api/v2/email_configs",
            SealErrorCode::PolicyDenied,
        ),
        (
            "sla_policies",
            "GET",
            "/api/v2/sla_policies",
            SealErrorCode::PolicyDenied,
        ),
        (
            "account",
            "GET",
            "/api/v2/account",
            SealErrorCode::PolicyDenied,
        ),
        (
            "traversal_agents",
            "POST",
            "/api/v2/tickets/../agents",
            SealErrorCode::BadRequest,
        ),
        (
            "prefix_lookalike",
            "GET",
            "/api/v2/tickets_evil",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let outcome = standing_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "freshdesk_api_key",
                &stored,
                method_name,
                &format!("{}{suffix}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await;
        match outcome {
            Err(SendError::Seal(e)) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(SECRET), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    assert_eq!(server.received_requests().await.unwrap().len(), 6);

    // Unchanged update preserves both sealed markers cleanly.
    let kept = standing_in
        .admit_parameters(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &stored,
            Some(&stored),
            None,
        )
        .await
        .expect("unchanged update should preserve sealed values")
        .unwrap();
    assert_eq!(kept["api_key"], stored["api_key"]);
    assert_eq!(
        kept[policy::FRESHDESK_BASIC_PASSWORD_FIELD],
        stored[policy::FRESHDESK_BASIC_PASSWORD_FIELD]
    );

    // Rotating api_key on the same subdomain reuses basic_password's sealed
    // envelope and sends the rotated `new_key:X` Basic header.
    const ROTATED_SECRET: &str = "fd_rotated_api_key_fixture";
    let rotated_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{ROTATED_SECRET}:X"))
    );
    let mut same_sub = stored.clone();
    same_sub["api_key"] = json!(ROTATED_SECRET);
    let (same_sub_params, same_sub_secrets) = testing::enter("freshdesk_api_key", &same_sub);
    let same_sub_offer = standing_in
        .offer(TENANT, CONNECTION, "freshdesk_api_key", &same_sub_params)
        .await
        .unwrap()
        .expect("rotating api_key produces an offer");
    let same_sub_intake = testing::seal_under(
        &serde_json::to_value(&same_sub_offer.offer).unwrap(),
        &same_sub_offer.fields,
        &same_sub_secrets,
    );
    let rotated_same_sub = standing_in
        .admit_parameters(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &same_sub_params,
            Some(&stored),
            Some(&same_sub_intake),
        )
        .await
        .unwrap()
        .unwrap();
    assert_ne!(rotated_same_sub["api_key"], stored["api_key"]);
    assert_eq!(
        rotated_same_sub[policy::FRESHDESK_BASIC_PASSWORD_FIELD],
        stored[policy::FRESHDESK_BASIC_PASSWORD_FIELD]
    );
    Mock::given(method("GET"))
        .and(path("/api/v2/groups"))
        .and(header("Authorization", rotated_auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .expect(1)
        .mount(&server)
        .await;
    let rotated_resp = standing_in
        .send_bounded(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &rotated_same_sub,
            "GET",
            &format!("{}/api/v2/groups", server.uri()),
            headers(&[]),
            None,
            64 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(rotated_resp.status, 200);

    // Callers can never enter, supply readable, or forge basic_password —
    // whether the subdomain is valid or invalid/missing.
    let offer_synth = standing_in
        .offer(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &json!({
                "subdomain": "acme",
                "api_key": entered(),
                policy::FRESHDESK_BASIC_PASSWORD_FIELD: entered(),
            }),
        )
        .await;
    assert!(matches!(offer_synth, Err(SealingError::CannotSeal { .. })));

    let forged_marker = json!({ SEALED_MARKER: { "envelope": {}, "policy": "forged" } });
    for (case, subdomain, supplied_synth) in [
        ("readable_valid_subdomain", "acme", json!("forged")),
        (
            "forged_marker_valid_subdomain",
            "acme",
            forged_marker.clone(),
        ),
        ("readable_invalid_subdomain", "", json!("forged")),
        ("forged_marker_invalid_subdomain", "", forged_marker),
    ] {
        let params = json!({
            "subdomain": subdomain,
            policy::FRESHDESK_BASIC_PASSWORD_FIELD: supplied_synth,
        });
        let admit_err = standing_in
            .admit_parameters(TENANT, CONNECTION, "freshdesk_api_key", &params, None, None)
            .await;
        assert!(
            matches!(admit_err, Err(SealingError::CannotSeal { .. })),
            "admit_parameters must refuse {case}"
        );
        let seal_err = standing_in
            .seal_parameters(TENANT, CONNECTION, "freshdesk_api_key", &params, None)
            .await;
        assert!(
            matches!(seal_err, Err(SealingError::CannotSeal { .. })),
            "seal_parameters must refuse {case}"
        );
    }

    // Against real host policies (no stand-in host override), cross-host and
    // alternate-port destinations are refused by seal, and changing subdomain
    // without re-entering api_key fails closed.
    let real = SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[7_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let real_stored = entered_and_saved(
        &real,
        CONNECTION,
        "freshdesk_api_key",
        &json!({
            "subdomain": "acme",
            "api_key": SECRET,
        }),
    )
    .await
    .unwrap();
    for (case, url) in [
        (
            "other_subdomain",
            "https://other-acme.freshdesk.com/api/v2/tickets",
        ),
        (
            "myfreshworks_host",
            "https://acme.myfreshworks.com/api/v2/tickets",
        ),
        (
            "alternate_port",
            "https://acme.freshdesk.com:8443/api/v2/tickets",
        ),
    ] {
        let outcome = real
            .send_bounded(
                TENANT,
                CONNECTION,
                "freshdesk_api_key",
                &real_stored,
                "GET",
                url,
                headers(&[]),
                None,
                64 * 1024,
            )
            .await;
        match outcome {
            Err(SendError::Seal(e)) => {
                assert_eq!(e.code, SealErrorCode::PolicyDenied, "{case}");
                assert!(!e.detail.contains(SECRET), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    let mut moved = real_stored.clone();
    moved["subdomain"] = json!("other-acme");
    let err = real
        .admit_parameters(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &moved,
            Some(&real_stored),
            None,
        )
        .await
        .expect_err("subdomain change must require re-entering api_key");
    assert!(
        matches!(err, SealingError::SecretRequired { ref field } if field == "api_key"),
        "expected SecretRequired for api_key"
    );

    // If api_key is absent and subdomain becomes unsealable while an old
    // stored synthetic marker remains, store_parameters strips the orphan.
    let orphan_params = json!({
        "subdomain": "",
        policy::FRESHDESK_BASIC_PASSWORD_FIELD: real_stored[policy::FRESHDESK_BASIC_PASSWORD_FIELD].clone(),
    });
    let cleaned = real
        .admit_parameters(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &orphan_params,
            Some(&real_stored),
            None,
        )
        .await
        .expect("orphaned synthetic marker should be stripped")
        .expect("returns cleaned parameter object");
    assert!(
        cleaned
            .get(policy::FRESHDESK_BASIC_PASSWORD_FIELD)
            .is_none()
    );

    // Changing subdomain AND re-entering api_key re-seals both api_key and
    // basic_password for the new helpdesk origin.
    let mut rotated = real_stored.clone();
    rotated["subdomain"] = json!("other-acme");
    rotated["api_key"] = json!(SECRET);
    let (rotated_params, rotated_secrets) = testing::enter("freshdesk_api_key", &rotated);
    let offered = real
        .offer(TENANT, CONNECTION, "freshdesk_api_key", &rotated_params)
        .await
        .unwrap()
        .expect("re-entering api_key produces an offer");
    assert_eq!(offered.fields.len(), 1);
    assert!(offered.fields.contains_key("api_key"));
    let intake = testing::seal_under(
        &serde_json::to_value(&offered.offer).unwrap(),
        &offered.fields,
        &rotated_secrets,
    );
    let reentered = real
        .admit_parameters(
            TENANT,
            CONNECTION,
            "freshdesk_api_key",
            &rotated_params,
            Some(&real_stored),
            Some(&intake),
        )
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        reentered["api_key"][SEALED_MARKER]["policy"],
        real_stored["api_key"][SEALED_MARKER]["policy"]
    );
    assert_ne!(
        reentered[policy::FRESHDESK_BASIC_PASSWORD_FIELD][SEALED_MARKER]["policy"],
        real_stored[policy::FRESHDESK_BASIC_PASSWORD_FIELD][SEALED_MARKER]["policy"]
    );
}

/// What the repository refuses to store: a secret in any form but seal's
/// marker, by parameter name.
#[test]
fn unsealed_secrets_are_every_secret_that_is_not_a_marker() {
    use policy::unsealed_secrets;
    let marker = json!({ SEALED_MARKER: { "envelope": {}, "policy": "p" } });

    // A type's own secret, readable or in any other form.
    for token in [json!("s3cr3t"), json!(42), json!({"value": "s3cr3t"})] {
        assert_eq!(
            unsealed_secrets(
                "http_bearer",
                &json!({"token": token, "base_url": "https://a.example"})
            ),
            ["token"]
        );
    }
    // Absent, null, empty or sealed: none. What is not secret is never one.
    for token in [Value::Null, json!(""), json!("  "), marker.clone()] {
        assert!(
            unsealed_secrets(
                "http_bearer",
                &json!({"token": token, "base_url": "https://a.example"})
            )
            .is_empty()
        );
    }
    assert!(unsealed_secrets("http_bearer", &json!({"base_url": "https://a.example"})).is_empty());
    // The marker of an entered secret is not a sealed one.
    assert_eq!(
        unsealed_secrets("http_bearer", &json!({"token": entered()})),
        ["token"]
    );

    // The OAuth tokens, at the top and held for a confirmation.
    let oauth = json!({
        "client_id": "public",
        "access_token": "a",
        "refresh_token": marker,
        "pending_oauth": {"refresh_token": "r", "fields": {"access_token": "a", "refresh_token": marker}},
    });
    assert_eq!(
        unsealed_secrets("http_oauth2_authorization_code", &oauth),
        [
            "access_token",
            "pending_oauth.refresh_token",
            "pending_oauth.fields.access_token"
        ]
    );

    // Each extra header of an MCP connection.
    assert_eq!(
        unsealed_secrets(
            "mcp",
            &json!({"url": "https://m.example", "extra_headers": {"X-Key": "k", "X-Sealed": marker}}),
        ),
        ["extra_headers.X-Key"]
    );

    // Server-managed synthetic secrets must also be sealed before persistence.
    assert_eq!(
        unsealed_secrets(
            "freshdesk_api_key",
            &json!({
                "subdomain": "acme",
                "api_key": marker,
                policy::FRESHDESK_BASIC_PASSWORD_FIELD: "X",
            }),
        ),
        [policy::FRESHDESK_BASIC_PASSWORD_FIELD]
    );
    assert!(
        unsealed_secrets(
            "freshdesk_api_key",
            &json!({
                "subdomain": "acme",
                "api_key": marker,
                policy::FRESHDESK_BASIC_PASSWORD_FIELD: marker,
            }),
        )
        .is_empty()
    );

    // A type this build does not know: every readable parameter.
    assert_eq!(
        unsealed_secrets("no_such_type", &json!({"anything": "x", "empty": ""})),
        ["anything"]
    );
}

#[tokio::test]
async fn a_prestashop_client_secret_and_token_stay_on_allowed_endpoints() {
    let server = MockServer::start().await;
    let params = json!({
        "store_url": "https://example.com/shop",
        "client_id": "ps-client-test",
        "client_secret": SECRET,
    });

    let real = SealedCredentials::in_process(
        Arc::new(MemoryKeySource::default()),
        &[19_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let stored = entered_and_saved(&real, CONNECTION, "prestashop_client_credentials", &params)
        .await
        .unwrap();
    assert!(is_sealed(&stored["client_secret"]));
    assert!(!without_sealed(&stored).to_string().contains(SECRET));

    // seal refuses sending client_secret anywhere except the exact token endpoint.
    for (case, url) in [
        (
            "api_products",
            "https://example.com/shop/admin-api/products",
        ),
        (
            "token_extra_path",
            "https://example.com/shop/admin-api/access_token/extra",
        ),
        (
            "root_token_path",
            "https://example.com/admin-api/access_token",
        ),
        (
            "api_clients",
            "https://example.com/shop/admin-api/api-clients",
        ),
        (
            "evil_host",
            "https://evil.example.com/shop/admin-api/access_token",
        ),
    ] {
        let err = real
            .token_request(
                TENANT,
                CONNECTION,
                &stored,
                &["client_secret"],
                url,
                "application/x-www-form-urlencoded",
                None,
                b"grant_type=client_credentials&client_id=ps-client-test&scope=product_read"
                    .to_vec(),
            )
            .await
            .err()
            .expect(case);
        assert!(err.permanent, "{case}");
        assert!(
            err.message.contains(SealErrorCode::PolicyDenied.as_str()),
            "{case}"
        );
        assert!(!err.message.contains(SECRET), "{case}");
    }

    async fn seal_minted_token(sealed: &SealedCredentials, params: &Value, token: &str) -> Value {
        let policies =
            policy::policies("prestashop_client_credentials", params, &sealed.allowances).unwrap();
        let api_def = policies["client_secret"]
            .definitions
            .get(&seal_format::PolicyName::new("api").unwrap())
            .unwrap()
            .clone();
        let token_policy = seal_format::Policy {
            rules: api_def.rules,
            definitions: BTreeMap::new(),
            shared: false,
            verify: None,
            intake: None,
        };
        let (keyset, kid, public) = sealed.sealing_key(TENANT).await.unwrap();
        let item_id = seal_format::ItemId::new(CONNECTION).unwrap();
        let field = seal_format::FieldName::new(policy::ACCESS_TOKEN_FIELD).unwrap();
        let envelope = seal_format::seal(
            &public,
            &kid,
            seal_format::Binding {
                keyset: &keyset,
                item: &item_id,
                field: &field,
            },
            token.as_bytes(),
            &token_policy,
        )
        .unwrap();
        oauth::marker_of(&serde_json::to_string(&envelope).unwrap()).unwrap()
    }

    let minted_canary = "ps-minted-token-canary";
    let mut real_presenting = stored.clone();
    real_presenting[policy::ACCESS_TOKEN_FIELD] =
        seal_minted_token(&real, &params, minted_canary).await;

    // Disallowed same-host credential-minting, admin, module RCE, prefix
    // lookalike, traversal, and wrong-host URLs are refused by seal.
    for (case, url, expected_code) in [
        (
            "api_clients",
            "https://example.com/shop/admin-api/api-clients",
            SealErrorCode::PolicyDenied,
        ),
        (
            "webservice_keys",
            "https://example.com/shop/admin-api/webservice-keys",
            SealErrorCode::PolicyDenied,
        ),
        (
            "employees",
            "https://example.com/shop/admin-api/employees/send-password-reset-email",
            SealErrorCode::PolicyDenied,
        ),
        (
            "profiles",
            "https://example.com/shop/admin-api/profiles",
            SealErrorCode::PolicyDenied,
        ),
        (
            "modules_upload",
            "https://example.com/shop/admin-api/modules/upload-archive",
            SealErrorCode::PolicyDenied,
        ),
        (
            "hooks",
            "https://example.com/shop/admin-api/hooks",
            SealErrorCode::PolicyDenied,
        ),
        (
            "tabs",
            "https://example.com/shop/admin-api/tabs/AdminDashboard",
            SealErrorCode::PolicyDenied,
        ),
        (
            "token_endpoint",
            "https://example.com/shop/admin-api/access_token",
            SealErrorCode::PolicyDenied,
        ),
        (
            "prefix_lookalike",
            "https://example.com/shop/admin-api/products-evil",
            SealErrorCode::PolicyDenied,
        ),
        (
            "path_traversal",
            "https://example.com/shop/admin-api/products/../api-clients",
            SealErrorCode::BadRequest,
        ),
        (
            "other_subpath",
            "https://example.com/other/admin-api/products",
            SealErrorCode::PolicyDenied,
        ),
        (
            "other_host",
            "https://elsewhere.example.com/shop/admin-api/products",
            SealErrorCode::PolicyDenied,
        ),
    ] {
        let error = real
            .send_bounded(
                TENANT,
                CONNECTION,
                "prestashop_client_credentials",
                &real_presenting,
                "GET",
                url,
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(minted_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    // Against a local stand-in server, allowed operational routes receive the
    // sealed Bearer token while credential/admin routes are refused.
    let allowed = [
        ("GET", "/admin-api/products"),
        ("PATCH", "/admin-api/products/1"),
        ("GET", "/admin-api/categories"),
        ("GET", "/admin-api/customers/1/details"),
        ("POST", "/admin-api/addresses/customers"),
        ("GET", "/admin-api/order-returns/1"),
        ("GET", "/admin-api/suppliers"),
        ("GET", "/admin-api/carriers"),
    ];
    for (verb, allowed_path) in allowed {
        Mock::given(method(verb))
            .and(path(allowed_path))
            .and(header(
                "Authorization",
                format!("Bearer {minted_canary}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
    }

    let stand_in = sealed_standing_in(&server, &["prestashop_client_credentials"]);
    let mut stand_in_presenting = entered_and_saved(
        &stand_in,
        CONNECTION,
        "prestashop_client_credentials",
        &params,
    )
    .await
    .unwrap();
    stand_in_presenting[policy::ACCESS_TOKEN_FIELD] =
        seal_minted_token(&stand_in, &params, minted_canary).await;

    for (verb, allowed_path) in allowed {
        let response = stand_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "prestashop_client_credentials",
                &stand_in_presenting,
                verb,
                &format!("{}{allowed_path}", server.uri()),
                headers(&[("Authorization", "Bearer agent-forged")]),
                None,
                64 * 1024,
            )
            .await
            .expect("allowed PrestaShop path should succeed");
        assert_eq!(response.status, 200);
    }

    for (case, verb, refused_path, expected_code) in [
        (
            "stand_in_api_clients",
            "POST",
            "/admin-api/api-clients",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_webservice_keys",
            "POST",
            "/admin-api/webservice-keys",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_modules",
            "POST",
            "/admin-api/modules/upload-archive",
            SealErrorCode::PolicyDenied,
        ),
        (
            "stand_in_traversal",
            "GET",
            "/admin-api/products/../api-clients",
            SealErrorCode::BadRequest,
        ),
    ] {
        let error = stand_in
            .send_bounded(
                TENANT,
                CONNECTION,
                "prestashop_client_credentials",
                &stand_in_presenting,
                verb,
                &format!("{}{refused_path}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(minted_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }
}

#[tokio::test]
async fn asana_tokens_only_reach_allowed_operational_routes() {
    let server = MockServer::start().await;

    // 1. Access Token (PAT / SAT) flow through the real broker against a stand-in.
    let pat_canary = "asana-pat-canary-token";
    let pat_params = json!({ "access_token": pat_canary });
    let stand_in_pat = sealed_standing_in(&server, &["asana_access_token"]);
    let stored_pat =
        entered_and_saved(&stand_in_pat, CONNECTION, "asana_access_token", &pat_params)
            .await
            .unwrap();

    for (verb, allowed_path) in [
        ("GET", "/api/1.0/workspaces"),
        ("GET", "/api/1.0/users/me"),
        ("GET", "/api/1.0/projects/120001/tasks"),
        ("POST", "/api/1.0/tasks"),
        ("POST", "/api/1.0/tasks/120002/stories"),
        ("GET", "/api/1.0/workspaces/120001/tasks/search"),
    ] {
        Mock::given(method(verb))
            .and(path(allowed_path))
            .and(header(
                "authorization",
                format!("Bearer {pat_canary}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"data":{}}"#))
            .expect(1)
            .mount(&server)
            .await;

        let response = stand_in_pat
            .send_bounded(
                TENANT,
                CONNECTION,
                "asana_access_token",
                &stored_pat,
                verb,
                &format!("{}{allowed_path}", server.uri()),
                headers(&[("Authorization", "Bearer agent-forged")]),
                None,
                64 * 1024,
            )
            .await
            .expect("allowed Asana PAT route should succeed");
        assert_eq!(response.status, 200);
    }

    for (case, verb, refused_path, expected_code) in [
        (
            "pat_batch_smuggling",
            "POST",
            "/api/1.0/batch",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_organization_exports",
            "POST",
            "/api/1.0/organization_exports",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_webhooks",
            "POST",
            "/api/1.0/webhooks",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_workspace_add_user",
            "POST",
            "/api/1.0/workspaces/120001/addUser",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_workspace_audit_logs",
            "GET",
            "/api/1.0/workspaces/120001/audit_log_events",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_team_add_user",
            "POST",
            "/api/1.0/teams/120003/addUser",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_team_get",
            "GET",
            "/api/1.0/teams/120003",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_workspace_update",
            "PUT",
            "/api/1.0/workspaces/120001",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_user_update",
            "PUT",
            "/api/1.0/users/me",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_project_add_members",
            "POST",
            "/api/1.0/projects/120001/addMembers",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_prefix_lookalike",
            "GET",
            "/api/1.0/tasks_admin",
            SealErrorCode::PolicyDenied,
        ),
        (
            "pat_path_traversal",
            "GET",
            "/api/1.0/tasks/../webhooks",
            SealErrorCode::BadRequest,
        ),
    ] {
        let error = stand_in_pat
            .send_bounded(
                TENANT,
                CONNECTION,
                "asana_access_token",
                &stored_pat,
                verb,
                &format!("{}{refused_path}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(pat_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }

    // 2. OAuth 2.0 access token sealed for stand-in Asana enforces the same boundaries.
    let oauth_canary = "asana-oauth-canary-token";
    let oauth_params = json!({
        "client_id": "1200000000000001",
        "client_secret": SECRET,
        "access_token": oauth_canary,
    });
    let stand_in_oauth = sealed_standing_in(&server, &["asana_oauth"]);
    let stored_oauth = stand_in_oauth
        .seal_parameters(TENANT, CONNECTION, "asana_oauth", &oauth_params, None)
        .await
        .unwrap()
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/api/1.0/tasks/120004"))
        .and(header(
            "authorization",
            format!("Bearer {oauth_canary}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"data":{"gid":"120004"}}"#))
        .expect(1)
        .mount(&server)
        .await;

    let response = stand_in_oauth
        .send_bounded(
            TENANT,
            CONNECTION,
            "asana_oauth",
            &stored_oauth,
            "GET",
            &format!("{}/api/1.0/tasks/120004", server.uri()),
            headers(&[("Authorization", "Bearer agent-forged")]),
            None,
            64 * 1024,
        )
        .await
        .expect("allowed Asana OAuth route should succeed");
    assert_eq!(response.status, 200);

    for (case, verb, refused_path, expected_code) in [
        (
            "oauth_batch_smuggling",
            "POST",
            "/api/1.0/batch",
            SealErrorCode::PolicyDenied,
        ),
        (
            "oauth_workspace_add_user",
            "POST",
            "/api/1.0/workspaces/120001/addUser",
            SealErrorCode::PolicyDenied,
        ),
        (
            "oauth_traversal",
            "GET",
            "/api/1.0/tasks/../organization_exports",
            SealErrorCode::BadRequest,
        ),
    ] {
        let error = stand_in_oauth
            .send_bounded(
                TENANT,
                CONNECTION,
                "asana_oauth",
                &stored_oauth,
                verb,
                &format!("{}{refused_path}", server.uri()),
                headers(&[]),
                None,
                64 * 1024,
            )
            .await
            .expect_err(case);
        match error {
            SendError::Seal(e) => {
                assert_eq!(e.code, expected_code, "{case}");
                assert!(!e.detail.contains(oauth_canary), "{case}");
            }
            _ => panic!("{case}: expected seal refusal"),
        }
    }
}
