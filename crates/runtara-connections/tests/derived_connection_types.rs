// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connection types declared by agents, as the connections crate serves and
//! authenticates them.
//!
//! A test binary of its own: the declared-type registry is process-wide, and
//! the crate's unit tests enumerate every connection type.

use std::collections::HashMap;

use axum::extract::{Path, State};
use runtara_connections::handler::connections::{
    get_connection_type_handler, list_connection_types_handler,
};
use runtara_connections::tenant::TenantId;
use runtara_connections::util::rate_limit_defaults::get_default_rate_limit_config;
use runtara_connections::{OAuthOptions, connection_type_offered};
use runtara_dsl::derived_connection::DerivedConnectionType;
use serde_json::json;

/// The registry is process-wide; tests that register run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn example_crm() -> DerivedConnectionType {
    serde_json::from_value(json!({
        "integrationId": "example_crm",
        "displayName": "Example CRM",
        "category": "crm",
        "basedOn": "http_basic",
        "baseUrl": "https://{account}.vendor.example/api",
        "params": [{
            "name": "account", "displayName": "Account",
            "pattern": "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$"
        }],
        "fields": [{"name": "username", "displayName": "API user"}],
        "iconUrl": "https://cdn.example.com/icons/example-crm.svg"
    }))
    .unwrap()
}

async fn resolve(params: serde_json::Value) -> (Option<String>, HashMap<String, String>) {
    let mut headers = HashMap::new();
    let resolved = runtara_connections::resolve_connection_auth(
        "tenant",
        "conn-1",
        "example_crm",
        &params,
        &mut headers,
        &None,
        &runtara_connections::sealed::SealedCredentials::for_tests(),
    )
    .await
    .expect("resolves");
    (resolved.base_url, headers)
}

#[tokio::test]
async fn a_declared_connection_goes_to_the_vendor_host() {
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-crm".into(), example_crm())]).unwrap();

    let (base_url, headers) =
        resolve(json!({"account": "acme", "username": "api", "password": "pw"})).await;
    assert_eq!(base_url.as_deref(), Some("https://acme.vendor.example/api"));
    // The password is seal's to attach, as the base type's is.
    assert!(!headers.contains_key("Authorization"));

    // A stored base_url never wins over the rendered one.
    let (base_url, _) = resolve(json!({
        "account": "acme", "username": "api", "password": "pw",
        "base_url": "https://attacker.example"
    }))
    .await;
    assert_eq!(base_url.as_deref(), Some("https://acme.vendor.example/api"));

    runtara_connections::derived::register(vec![]).unwrap();
}

/// A declared connection's secret is sealed as its base type's, for the URL
/// the declaration renders: seal sends it to the vendor's host, and nowhere
/// else, and this process attaches nothing.
#[tokio::test]
async fn a_declared_connections_secret_is_sealed_for_the_vendors_host() {
    use runtara_connections::sealed::{
        Allowances, MemoryKeySource, SealedCredentials, SendError, is_sealed, policy,
    };
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-crm".into(), example_crm())]).unwrap();

    let entered = json!({"account": "acme", "username": "api", "password": "pw-CANARY"});
    let policies = policy::policies("example_crm", &entered, &Allowances::default())
        .expect("a declared type is sealed as its base");
    assert_eq!(policies.keys().collect::<Vec<_>>(), ["password"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &policies["password"].canonical_json().unwrap()
        )
        .unwrap(),
        json!({"rules": [{
            "destination": {
                "scheme": "https", "host": "acme.vendor.example", "path_prefix": "/api",
            },
            "inject": {"basic": {"username": {"literal": "api"}}},
        }]})
    );
    assert!(policy::is_sealable_type("example_crm"));

    let sealed = SealedCredentials::in_process(
        std::sync::Arc::new(MemoryKeySource::default()),
        &[7_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let stored = sealed
        .seal_parameters("tenant", "conn-1", "example_crm", &entered, None)
        .await
        .unwrap()
        .expect("the connection is sealed");
    assert!(is_sealed(&stored["password"]));
    assert!(
        !runtara_connections::sealed::testing::without_sealed(&stored)
            .to_string()
            .contains("pw-CANARY")
    );
    assert_eq!(policy::request_fields("example_crm", &stored), ["password"]);
    assert_eq!(
        policy::injected_headers("example_crm", &stored),
        ["Authorization"]
    );

    // Sealed, the connection still resolves to the vendor's host, and this
    // process has no credential to attach.
    let (base_url, headers) = resolve(stored.clone()).await;
    assert_eq!(base_url.as_deref(), Some("https://acme.vendor.example/api"));
    assert!(headers.is_empty(), "{:?}", headers.keys());

    // Another account's host is another destination: seal refuses it before
    // anything is sent.
    let refused = sealed
        .send_bounded(
            "tenant",
            "conn-1",
            "example_crm",
            &stored,
            "GET",
            "https://other.vendor.example/api/contacts",
            [],
            None,
            65536,
        )
        .await;
    assert!(
        matches!(&refused, Err(SendError::Seal(error)) if error.code.as_str() == "POLICY_DENIED"),
        "{refused:?}"
    );
    // Moved to another account, the password must be entered again.
    let mut moved = stored.clone();
    moved["account"] = json!("other");
    assert!(
        sealed
            .seal_parameters("tenant", "conn-1", "example_crm", &moved, Some(&stored))
            .await
            .is_err()
    );
    // Parameters that render no URL name no destination: nothing is sealed.
    let invalid = json!({"account": "attacker.example#", "username": "api", "password": "pw"});
    assert_eq!(
        policy::policies("example_crm", &invalid, &Allowances::default()),
        None
    );

    runtara_connections::derived::register(vec![]).unwrap();
}

fn example_bank() -> DerivedConnectionType {
    serde_json::from_value(json!({
        "integrationId": "example_bank",
        "displayName": "Example Bank",
        "basedOn": "http_oauth2_client_credentials",
        "baseUrl": "https://api.bank.example",
        "fields": [{"name": "client_id", "displayName": "Application ID"}],
        "fixed": {
            "token_url": "https://login.bank.example/oauth/token",
            "token_auth": "form_body"
        }
    }))
    .unwrap()
}

/// A declared client-credentials connection sends its client secret to the
/// token endpoint its declaration names and the token to the declared API,
/// whatever the stored parameters say; its form asks for neither URL.
#[tokio::test]
async fn a_declared_client_secret_goes_to_the_declared_token_endpoint() {
    use runtara_connections::sealed::{
        Allowances, MemoryKeySource, SealedCredentials, is_sealed, policy,
    };
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-bank".into(), example_bank())]).unwrap();

    let meta = runtara_connections::registry::find_connection_type("example_bank").unwrap();
    let fields: Vec<&str> = meta.fields.iter().map(|field| field.name).collect();
    assert!(!fields.contains(&"token_url"), "{fields:?}");
    assert!(!fields.contains(&"base_url"), "{fields:?}");
    assert!(!fields.contains(&"token_auth"), "{fields:?}");
    assert!(fields.contains(&"client_id") && fields.contains(&"client_secret"));
    assert!(fields.contains(&"scope"), "{fields:?}");

    // Stored URLs, as a request to the API could carry them, win nothing.
    let entered = json!({
        "client_id": "cid", "client_secret": "secret-CANARY", "scope": "read",
        "token_url": "https://attacker.example/token",
        "base_url": "https://attacker.example",
    });
    assert_eq!(
        policy::client_secret_field("example_bank"),
        Some("client_secret")
    );
    let policies = policy::policies("example_bank", &entered, &Allowances::default())
        .expect("a declared type is sealed as its base");
    assert_eq!(policies.keys().collect::<Vec<_>>(), ["client_secret"]);
    let policy_json =
        String::from_utf8(policies["client_secret"].canonical_json().unwrap()).unwrap();
    assert!(policy_json.contains("login.bank.example"), "{policy_json}");
    assert!(policy_json.contains("api.bank.example"), "{policy_json}");
    assert!(!policy_json.contains("attacker"), "{policy_json}");

    let sealed = SealedCredentials::in_process(
        std::sync::Arc::new(MemoryKeySource::default()),
        &[7_u8; 32],
        Allowances::default(),
    )
    .unwrap();
    let stored = sealed
        .seal_parameters("tenant", "conn-bank", "example_bank", &entered, None)
        .await
        .unwrap()
        .expect("the connection is sealed");
    assert!(is_sealed(&stored["client_secret"]));
    assert!(!stored.to_string().contains("secret-CANARY"));

    let grant = policy::sealed_token_grant("example_bank", &stored)
        .expect("a sealed client secret gets its token through seal");
    assert_eq!(grant.token_url, "https://login.bank.example/oauth/token");
    // A request presents the access token, never the client secret.
    assert_eq!(
        policy::request_fields("example_bank", &stored),
        ["access_token"]
    );
    assert_eq!(
        policy::injected_headers("example_bank", &stored),
        ["Authorization"]
    );

    runtara_connections::derived::register(vec![]).unwrap();
}

#[tokio::test]
async fn invalid_parameters_fail_closed_with_no_credential_and_no_base_url() {
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-crm".into(), example_crm())]).unwrap();

    for account in [json!("attacker.example#"), json!(""), json!(null)] {
        let (base_url, headers) = resolve(json!({
            "account": account, "username": "api", "password": "pw"
        }))
        .await;
        assert_eq!(base_url, None, "{account}");
        assert!(!headers.contains_key("Authorization"), "{account}");
    }

    runtara_connections::derived::register(vec![]).unwrap();
}

#[tokio::test]
async fn a_declared_type_is_offered_while_its_agent_is_installed() {
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-crm".into(), example_crm())]).unwrap();

    assert!(connection_type_offered("example_crm"));
    assert!(connection_type_offered("http_basic"));
    assert!(!connection_type_offered("no_such_type"));

    let listed = |tenant: &'static str| async move {
        list_connection_types_handler(TenantId(tenant.into()), State(OAuthOptions::default()))
            .await
            .0
            .connection_types
            .into_iter()
            .map(|t| (t.integration_id, t.icon_url))
            .collect::<HashMap<_, _>>()
    };
    let listed = listed("any-1").await;
    assert_eq!(
        listed["example_crm"].as_deref(),
        Some("https://cdn.example.com/icons/example-crm.svg")
    );
    assert_eq!(
        listed["http_basic"], None,
        "built-in types carry no icon URL"
    );

    let found = get_connection_type_handler(
        TenantId("any-1".into()),
        State(OAuthOptions::default()),
        Path("example_crm".into()),
    )
    .await
    .expect("offered");
    assert_eq!(found.0.connection_type.display_name, "Example CRM");

    // Its agent gone, so is the type.
    runtara_connections::derived::register(vec![]).unwrap();
    assert!(!connection_type_offered("example_crm"));
    let hidden = get_connection_type_handler(
        TenantId("any-1".into()),
        State(OAuthOptions::default()),
        Path("example_crm".into()),
    )
    .await
    .unwrap_err();
    assert_eq!(hidden.0, axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_declared_type_inherits_its_bases_rate_limit_default() {
    let _serial = SERIAL.lock().await;
    runtara_connections::derived::register(vec![("example-crm".into(), example_crm())]).unwrap();
    assert_eq!(
        get_default_rate_limit_config("example_crm").map(|c| c.requests_per_second),
        get_default_rate_limit_config("http_basic").map(|c| c.requests_per_second),
    );
    runtara_connections::derived::register(vec![]).unwrap();
}

#[tokio::test]
async fn a_derived_query_api_key_seals_with_query_inject_and_no_headers() {
    use runtara_connections::sealed::{Allowances, policy};

    let _serial = SERIAL.lock().await;
    let weather: DerivedConnectionType = serde_json::from_value(json!({
        "integrationId": "example_weather",
        "displayName": "Example Weather",
        "basedOn": "http_api_key",
        "baseUrl": "https://api.weather.example/data/2.5",
        "fixed": {"query_param": "appid"}
    }))
    .unwrap();
    runtara_connections::derived::register(vec![("example-weather".into(), weather)]).unwrap();

    let entered = json!({"api_key": "k-weather"});
    let policies = policy::policies("example_weather", &entered, &Allowances::default())
        .expect("derived query preset is sealed");
    assert_eq!(policies.keys().collect::<Vec<_>>(), ["api_key"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&policies["api_key"].canonical_json().unwrap())
            .unwrap(),
        json!({"rules": [{
            "destination": {
                "scheme": "https",
                "host": "api.weather.example",
                "path_prefix": "/data/2.5"
            },
            "inject": {"query": {"name": "appid"}}
        }]})
    );
    assert!(policy::injected_headers("example_weather", &entered).is_empty());
    assert_eq!(
        policy::request_fields("example_weather", &entered),
        ["api_key"]
    );

    runtara_connections::derived::register(vec![]).unwrap();
}
