// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connection types declared by agents (`runtara_connections::derived`).
//!
//! A test binary of its own: the registry is process-wide, and the crate's
//! unit tests enumerate every connection type.

use runtara_connections::derived::{find, register, to_base};
use runtara_dsl::agent_meta::ConnectionCategory;
use runtara_dsl::derived_connection::DerivedConnectionType;
use serde_json::json;

/// The registry is process-wide; tests that register run one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn example_crm() -> DerivedConnectionType {
    serde_json::from_value(json!({
        "integrationId": "example_crm",
        "displayName": "Example CRM",
        "description": "Example CRM API user",
        "category": "crm",
        "basedOn": "http_basic",
        "baseUrl": "https://{account}.vendor.example/api",
        "params": [{
            "name": "account", "displayName": "Account",
            "description": "acme for https://acme.vendor.example",
            "pattern": "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$"
        }],
        "fields": [
            {"name": "username", "displayName": "API user"},
            {"name": "password", "displayName": "API password"}
        ],
        "iconUrl": "https://cdn.example.com/icons/example-crm.svg"
    }))
    .unwrap()
}

#[test]
fn a_registered_type_is_listed_and_found_with_its_own_form() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(register(vec![("example-crm".into(), example_crm())]), Ok(1));

    let meta =
        runtara_connections::registry::find_connection_type("example_crm").expect("registered");
    assert_eq!(meta.display_name, "Example CRM");
    assert_eq!(meta.category, Some(ConnectionCategory::Crm));
    let fields: Vec<(&str, Option<&str>, bool, bool)> = meta
        .fields
        .iter()
        .map(|f| (f.name, f.display_name, f.is_secret, f.is_required))
        .collect();
    assert_eq!(
        fields,
        vec![
            ("account", Some("Account"), false, true),
            ("username", Some("API user"), false, false),
            ("password", Some("API password"), true, false),
        ],
        "params first, base fields relabelled, base_url hidden, secrecy kept"
    );
    assert!(
        runtara_connections::registry::get_all_connection_types()
            .any(|m| m.integration_id == "example_crm")
    );
    // The form the UI renders comes from the same descriptor.
    let form = runtara_dsl::form::connection_form_definition(meta);
    let form = serde_json::to_string(&form).unwrap();
    assert!(
        form.contains("account") && !form.contains("base_url"),
        "{form}"
    );

    register(vec![]).unwrap();
    assert!(runtara_connections::registry::find_connection_type("example_crm").is_none());
}

#[test]
fn parameters_become_the_base_types_and_authenticate_as_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    register(vec![("example-crm".into(), example_crm())]).unwrap();
    let stored = json!({"account": "acme", "username": "api", "password": "pw"});

    let (base, params) = to_base("example_crm", &stored).unwrap().unwrap();
    assert_eq!(base, "http_basic");
    assert_eq!(params["base_url"], "https://acme.vendor.example/api");
    assert!(
        runtara_connections::extractors::get_http_extractor_ids().contains(&"example_crm"),
        "derived type inherits HTTP agent reachability from its base"
    );

    assert!(
        to_base("example_crm", &json!({"account": "acme.evil.com"}))
            .unwrap()
            .is_err()
    );
    assert!(to_base("http_basic", &stored).is_none());
    register(vec![]).unwrap();
}

/// A service that wants text around the key: the declaration fixes the
/// format, and the user enters the key alone.
#[test]
fn a_fixed_value_format_wraps_the_key_the_user_enters() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let declared: DerivedConnectionType = serde_json::from_value(json!({
        "integrationId": "example_billing",
        "displayName": "Example Billing",
        "basedOn": "http_api_key",
        "baseUrl": "https://api.vendor.example",
        "fields": [{"name": "api_key", "displayName": "Connection key"}],
        "fixed": {"header_name": "Authorization", "value_format": "Device {}:project"}
    }))
    .unwrap();
    register(vec![("example-billing".into(), declared.clone())]).unwrap();

    let meta = runtara_connections::registry::find_connection_type("example_billing").unwrap();
    let fields: Vec<&str> = meta.fields.iter().map(|f| f.name).collect();
    assert_eq!(
        fields,
        vec!["api_key"],
        "the fixed fields are not asked for"
    );

    let stored = json!({"api_key": "k-1"});
    let (base, params) = to_base("example_billing", &stored).unwrap().unwrap();
    assert_eq!(base, "http_api_key");
    assert_eq!(params["header_name"], "Authorization");
    assert_eq!(params["value_format"], "Device {}:project");

    // A format with no place for the key is refused with the declaration.
    let mut bad = declared;
    bad.fixed.insert("value_format".into(), "Device".into());
    let error = register(vec![("example-billing".into(), bad)]).unwrap_err();
    assert!(error.contains("value_format"), "{error}");
    register(vec![]).unwrap();
}

#[test]
fn invalid_registrations_change_nothing() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    register(vec![("example-crm".into(), example_crm())]).unwrap();

    let mut builtin = example_crm();
    builtin.integration_id = "http_bearer".into();
    let error = register(vec![("x".into(), builtin)]).unwrap_err();
    assert!(error.contains("built-in"), "{error}");

    let mut other = example_crm();
    other.display_name = "Not Example CRM".into();
    let error = register(vec![
        ("example-crm".into(), example_crm()),
        ("copycat".into(), other),
    ])
    .unwrap_err();
    assert!(error.contains("differently"), "{error}");

    let mut bad_field = example_crm();
    bad_field.fields[0].name = "token".into();
    let error = register(vec![("example-crm".into(), bad_field)]).unwrap_err();
    assert!(error.contains("relabels `token`"), "{error}");

    // The earlier registration survives every refusal.
    assert!(find("example_crm").is_some());
    register(vec![]).unwrap();
}

#[test]
fn agents_may_share_an_identical_declaration() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    register(vec![
        ("example-crm".into(), example_crm()),
        ("example-crm-calls".into(), example_crm()),
    ])
    .unwrap();
    assert_eq!(
        find("example_crm").unwrap().agents,
        ["example-crm", "example-crm-calls"]
    );
    register(vec![]).unwrap();
}

#[test]
fn derived_query_api_key_presets_prune_fixed_field_conditions() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    // Full query preset (query_param only, inferring send_in = "query").
    let full_preset: DerivedConnectionType = serde_json::from_value(json!({
        "integrationId": "example_weather_preset",
        "displayName": "Example Weather",
        "basedOn": "http_api_key",
        "baseUrl": "https://api.weather.example",
        "fixed": {"query_param": "appid"}
    }))
    .unwrap();

    // Partial query preset (send_in = "query", user supplies query_param).
    let partial_preset: DerivedConnectionType = serde_json::from_value(json!({
        "integrationId": "example_custom_query",
        "displayName": "Example Custom Query",
        "basedOn": "http_api_key",
        "baseUrl": "https://api.custom.example",
        "fixed": {"send_in": "query"}
    }))
    .unwrap();

    register(vec![
        ("weather-agent".into(), full_preset),
        ("custom-agent".into(), partial_preset),
    ])
    .unwrap();

    // Full preset exposes only api_key; to_base sets send_in + query_param.
    let full_meta =
        runtara_connections::registry::find_connection_type("example_weather_preset").unwrap();
    let full_fields: Vec<&str> = full_meta.fields.iter().map(|f| f.name).collect();
    assert_eq!(full_fields, vec!["api_key"]);
    let (base, params) = to_base("example_weather_preset", &json!({"api_key": "k"}))
        .unwrap()
        .unwrap();
    assert_eq!(base, "http_api_key");
    assert_eq!(params["send_in"], "query");
    assert_eq!(params["query_param"], "appid");

    // Partial preset drops header_name & value_format and keeps query_param
    // unconditionally required without dangling conditions or is_required=true.
    let partial_meta =
        runtara_connections::registry::find_connection_type("example_custom_query").unwrap();
    let partial_fields: Vec<&str> = partial_meta.fields.iter().map(|f| f.name).collect();
    assert_eq!(partial_fields, vec!["api_key", "query_param"]);
    let qp = partial_meta
        .fields
        .iter()
        .find(|f| f.name == "query_param")
        .unwrap();
    assert!(!qp.is_optional);
    assert!(!qp.is_required);
    assert!(qp.conditions.visible.is_none());
    assert!(qp.conditions.required.is_none());

    let form = runtara_dsl::form::connection_form_definition(partial_meta);
    let missing = runtara_dsl::form::analyze_form(&form, &json!({"api_key": "k"}));
    assert!(!missing.valid);
    assert!(missing.fields["query_param"].visible);
    assert!(missing.fields["query_param"].required);
    let ok =
        runtara_dsl::form::analyze_form(&form, &json!({"api_key": "k", "query_param": "api_key"}));
    assert!(ok.valid, "{:?}", ok.issues);

    register(vec![]).unwrap();
}
