// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for connection extractors

use super::*;

// ============================================================================
// get_http_extractor_ids Tests
// ============================================================================

#[test]
fn test_get_http_extractor_ids() {
    let ids = get_http_extractor_ids();
    assert!(
        ids.contains(&"http_bearer"),
        "should contain http_bearer, got: {:?}",
        ids
    );
    assert!(
        ids.contains(&"http_api_key"),
        "should contain http_api_key, got: {:?}",
        ids
    );
    assert!(
        ids.contains(&"http_mtls"),
        "should contain http_mtls, got: {:?}",
        ids
    );
}

// ============================================================================
// Host-resolved integration ids
// ============================================================================

fn agent_info(id: &str, integration_ids: &[&str]) -> runtara_dsl::agent_meta::AgentInfo {
    runtara_dsl::agent_meta::AgentInfo {
        id: id.to_string(),
        name: id.to_string(),
        description: String::new(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: integration_ids.iter().map(|s| s.to_string()).collect(),
        capabilities: vec![],
    }
}

#[test]
fn resolve_integration_ids_fills_http_from_the_extractor_registry() {
    let resolved = resolve_integration_ids("http", &[]);

    let expected: Vec<String> = get_http_extractor_ids()
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(resolved, expected);
    assert!(resolved.iter().any(|id| id == "http_api_key"));
}

#[test]
fn resolve_integration_ids_folds_the_agent_id_canonically() {
    let canonical = resolve_integration_ids("http", &[]);
    for spelling in ["HTTP", "hTtP"] {
        assert_eq!(
            resolve_integration_ids(spelling, &[]),
            canonical,
            "`{spelling}` should resolve like `http`"
        );
    }
}

#[test]
fn resolve_integration_ids_passes_static_agents_through() {
    let declared = vec!["mcp".to_string()];
    assert_eq!(resolve_integration_ids("mcp", &declared), declared);
    assert!(resolve_integration_ids("crypto", &[]).is_empty());
}

#[test]
fn augment_catalog_only_rewrites_the_host_dynamic_agent() {
    let catalog = runtara_dsl::agent_meta::AgentCatalog::from_agents(vec![
        agent_info("http", &[]),
        agent_info("mcp", &["mcp"]),
    ]);

    let augmented = augment_catalog(&catalog);

    assert!(
        augmented
            .integration_ids_for("http")
            .contains(&"http_api_key".to_string()),
        "http should pick up the registered extractors, got: {:?}",
        augmented.integration_ids_for("http")
    );
    assert_eq!(augmented.integration_ids_for("mcp"), vec!["mcp"]);
    assert_eq!(augmented.agents().len(), catalog.agents().len());
}

// ============================================================================
// MCP Extractor Tests
// ============================================================================

#[test]
fn test_mcp_extractor_registered() {
    let ids = get_http_extractor_ids();
    assert!(ids.contains(&"mcp"), "should contain mcp, got: {:?}", ids);
}

// ============================================================================
// GeminiExtractor Tests
// ============================================================================

#[test]
fn test_gemini_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"gemini_api_key"));
    let meta = crate::registry::find_connection_type("gemini_api_key")
        .expect("gemini_api_key is in the static registry");
    assert_eq!(meta.display_name, "Google Gemini");
    let key = meta.fields.iter().find(|f| f.name == "api_key").unwrap();
    assert!(key.is_secret);
    assert_eq!(meta.fields.len(), 1, "the API host must stay pinned");
}

#[test]
fn test_bedrock_api_key_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"bedrock_api_key"));
    let meta = crate::registry::find_connection_type("bedrock_api_key")
        .expect("bedrock_api_key is in the static registry");
    assert_eq!(meta.display_name, "Amazon Bedrock API key");
    let key = meta.fields.iter().find(|f| f.name == "api_key").unwrap();
    assert!(key.is_secret);
    let region = meta.fields.iter().find(|f| f.name == "region").unwrap();
    assert!(!region.is_secret);
    assert_eq!(
        meta.fields.len(),
        2,
        "the host is the region's runtime alone"
    );
}

#[test]
fn test_anthropic_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"anthropic_api_key"));
    let meta = crate::registry::find_connection_type("anthropic_api_key")
        .expect("anthropic_api_key is in the static registry");
    assert_eq!(meta.display_name, "Anthropic");
    let key = meta.fields.iter().find(|f| f.name == "api_key").unwrap();
    assert!(key.is_secret);
    assert_eq!(meta.fields.len(), 1, "the API host must stay pinned");
}

#[test]
fn test_mistral_and_openai_compatible_connection_types_are_registered() {
    for (id, name, fields) in [
        ("mistral_api_key", "Mistral AI", 1),
        ("openai_compatible", "OpenAI-compatible API", 2),
    ] {
        assert!(get_http_extractor_ids().contains(&id), "{id}");
        let meta = crate::registry::find_connection_type(id).expect("registered");
        assert_eq!(meta.display_name, name);
        let key = meta.fields.iter().find(|f| f.name == "api_key").unwrap();
        assert!(key.is_secret, "{id}");
        assert_eq!(meta.fields.len(), fields, "{id}");
    }
}

#[test]
fn http_api_key_form_conditions_toggle_header_and_query_fields() {
    use serde_json::json;

    let meta =
        crate::registry::find_connection_type("http_api_key").expect("http_api_key is registered");
    let form = runtara_dsl::form::connection_form_definition(meta);

    // Omitted send_in (legacy payloads) behaves like header mode.
    let omitted = runtara_dsl::form::analyze_form(
        &form,
        &json!({"api_key": "k", "base_url": "https://api.example.com"}),
    );
    assert!(omitted.valid, "{:?}", omitted.issues);
    assert!(omitted.fields["header_name"].visible);
    assert!(omitted.fields["value_format"].visible);
    assert!(!omitted.fields["query_param"].visible);
    assert!(!omitted.fields["query_param"].required);

    // Explicit header mode.
    let header = runtara_dsl::form::analyze_form(
        &form,
        &json!({"api_key": "k", "send_in": "header", "base_url": "https://api.example.com"}),
    );
    assert!(header.valid, "{:?}", header.issues);
    assert!(header.fields["header_name"].visible);
    assert!(header.fields["value_format"].visible);
    assert!(!header.fields["query_param"].visible);
    assert!(!header.fields["query_param"].required);

    // Query mode hides header fields and requires query_param.
    let query_missing = runtara_dsl::form::analyze_form(
        &form,
        &json!({"api_key": "k", "send_in": "query", "base_url": "https://api.example.com"}),
    );
    assert!(!query_missing.valid);
    assert!(!query_missing.fields["header_name"].visible);
    assert!(!query_missing.fields["value_format"].visible);
    assert!(query_missing.fields["query_param"].visible);
    assert!(query_missing.fields["query_param"].required);
    assert!(
        query_missing
            .issues
            .iter()
            .any(|i| i.path == "data.query_param" && i.code == "REQUIRED_FORM_FIELD_MISSING"),
        "{:?}",
        query_missing.issues
    );

    // Query mode with query_param filled passes.
    let query_ok = runtara_dsl::form::analyze_form(
        &form,
        &json!({
            "api_key": "k",
            "send_in": "query",
            "query_param": "api_key",
            "base_url": "https://api.example.com"
        }),
    );
    assert!(query_ok.valid, "{:?}", query_ok.issues);
    assert!(query_ok.fields["query_param"].visible);
    assert!(query_ok.fields["query_param"].required);
}
