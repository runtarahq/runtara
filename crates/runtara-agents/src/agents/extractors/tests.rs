// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for connection extractors

use super::*;
use serde_json::json;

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

/// The `http` agent's integration list IS this registry, so an unregistered
/// integration simply cannot be bound to an HTTP step. QuickBooks Online was
/// missing, which left Intuit endpoints the typed `quickbooks` agent does not
/// cover — notably the dimension/custom-field labels behind the GraphQL API —
/// unreachable from any workflow.
#[test]
fn quickbooks_online_is_reachable_from_the_http_agent() {
    assert!(
        get_http_extractor_ids().contains(&"quickbooks_online"),
        "quickbooks_online must stay registered or HTTP steps lose Intuit access, got: {:?}",
        get_http_extractor_ids()
    );
    assert!(
        resolve_integration_ids("http", &[])
            .iter()
            .any(|id| id == "quickbooks_online"),
        "the http agent's resolved integration ids must include quickbooks_online"
    );
}

#[test]
fn quickbooks_extractor_requires_client_id() {
    let extractor = connection_types::QuickBooksOnlineExtractor;
    assert_eq!(extractor.integration_id(), "quickbooks_online");

    // realm_id / tokens arrive via the OAuth callback, so a freshly-created
    // connection carries only the app credentials — that must still extract.
    let config = extractor
        .extract(&json!({ "client_id": "abc", "client_secret": "shh" }))
        .expect("client_id alone should be enough");
    assert_eq!(
        config.headers.get("Accept").map(String::as_str),
        Some("application/json")
    );
    // The proxy owns the base URL (descriptor-resolved, realm-scoped); the
    // extractor must not pin a second, drifting copy of it.
    assert!(config.url_prefix.is_empty(), "got {:?}", config.url_prefix);

    assert!(extractor.extract(&json!({})).is_err());
}

#[test]
fn xero_is_reachable_from_the_http_agent_and_needs_a_client() {
    assert!(get_http_extractor_ids().contains(&"xero_oauth"));
    let extractor = connection_types::XeroOAuthExtractor;
    assert_eq!(extractor.integration_id(), "xero_oauth");
    // The tokens and the organisation arrive with the authorization.
    for params in [
        json!({ "client_id": "abc", "client_secret": "shh" }),
        json!({ "oauth_app": "xero-platform" }),
    ] {
        let config = extractor.extract(&params).expect("a client is enough");
        assert!(config.url_prefix.is_empty(), "got {:?}", config.url_prefix);
    }
    assert!(extractor.extract(&json!({})).is_err());
}

#[test]
fn freshbooks_is_reachable_from_the_http_agent_and_needs_a_client() {
    assert!(get_http_extractor_ids().contains(&"freshbooks_oauth"));
    let extractor = connection_types::FreshBooksOAuthExtractor;
    assert_eq!(extractor.integration_id(), "freshbooks_oauth");
    // The tokens and the account arrive with the authorization.
    let config = extractor
        .extract(&json!({ "client_id": "abc", "client_secret": "shh" }))
        .expect("a client is enough");
    assert!(config.url_prefix.is_empty(), "got {:?}", config.url_prefix);
    assert!(extractor.extract(&json!({})).is_err());
}

#[test]
fn freshbooks_descriptor_rotates_and_keeps_requests_under_the_account() {
    let meta = crate::registry::find_connection_type("freshbooks_oauth").expect("registered");
    let oauth = meta.oauth_config.expect("an OAuth descriptor");
    assert_eq!(
        oauth.token_url,
        "https://api.freshbooks.com/auth/oauth/token"
    );
    assert_eq!(oauth.base_url, "https://api.freshbooks.com");
    assert_eq!(
        oauth.base_url_path_template,
        "/accounting/account/{account_id}"
    );
    assert!(oauth.refresh_token_rotates);
    assert_eq!(
        oauth.token_endpoint_auth,
        runtara_dsl::agent_meta::TokenEndpointAuth::HttpBasic
    );
    // Finding the business's account after authorization needs the profile.
    assert!(
        oauth
            .default_scopes
            .split(' ')
            .any(|s| s == "user:profile:read")
    );
    let name = meta
        .fields
        .iter()
        .find(|f| f.name == "business_name")
        .unwrap();
    assert!(matches!(
        name.access,
        runtara_dsl::form::FieldAccessMode::Read
    ));
    // The account is the user's to name where the login has several.
    let account = meta.fields.iter().find(|f| f.name == "account_id").unwrap();
    assert!(!matches!(
        account.access,
        runtara_dsl::form::FieldAccessMode::Read
    ));
    for (candidate, valid) in [
        ("zDmNq", true),
        ("e6Wmk", true),
        ("", false),
        ("zDm/Nq", false),
        ("..", false),
        ("zDm%2F", false),
    ] {
        assert_eq!(
            connection_types::freshbooks_account_id(&json!({ "account_id": candidate })).is_some(),
            valid,
            "{candidate}"
        );
    }
}

#[test]
fn zoho_crm_is_reachable_from_the_http_agent_and_needs_a_client_and_a_region() {
    assert!(get_http_extractor_ids().contains(&"zoho_crm_oauth"));
    let extractor = connection_types::ZohoCrmOAuthExtractor;
    assert_eq!(extractor.integration_id(), "zoho_crm_oauth");
    for params in [
        json!({ "client_id": "1000.abc", "client_secret": "shh" }),
        json!({ "oauth_app": "zoho-platform", "data_center": "eu", "environment": "developer" }),
    ] {
        let config = extractor.extract(&params).expect("a client is enough");
        assert!(config.url_prefix.is_empty(), "got {:?}", config.url_prefix);
    }
    assert!(extractor.extract(&json!({})).is_err());
    let err = extractor
        .extract(&json!({ "client_id": "1000.abc", "data_center": "mars" }))
        .unwrap_err();
    assert!(err.contains("`mars`"), "{err}");
    // A stale environment from an earlier authorization does not stop the
    // data centre from changing.
    assert!(
        extractor
            .extract(
                &json!({ "client_id": "1000.abc", "data_center": "cn", "environment": "developer" })
            )
            .is_ok()
    );
}

#[test]
fn zoho_hosts_follow_the_data_centre_and_the_environment() {
    use connection_types::zoho_hosts;
    let hosts = |params| zoho_hosts(&params).map(|h| (h.auth_url, h.token_url, h.base_url));
    let expected = |accounts: &str, api: &str| {
        Some((
            format!("https://{accounts}/oauth/v2/auth"),
            format!("https://{accounts}/oauth/v2/token"),
            format!("https://{api}"),
        ))
    };
    assert_eq!(
        hosts(json!({})),
        expected("accounts.zoho.com", "www.zohoapis.com")
    );
    for (data_center, accounts, api) in [
        ("us", "accounts.zoho.com", "zohoapis.com"),
        ("eu", "accounts.zoho.eu", "zohoapis.eu"),
        ("in", "accounts.zoho.in", "zohoapis.in"),
        ("au", "accounts.zoho.com.au", "zohoapis.com.au"),
        ("jp", "accounts.zoho.jp", "zohoapis.jp"),
        ("ca", "accounts.zohocloud.ca", "zohoapis.ca"),
        ("sa", "accounts.zoho.sa", "zohoapis.sa"),
        ("uk", "accounts.zoho.uk", "zohoapis.uk"),
        ("cn", "accounts.zoho.com.cn", "zohoapis.com.cn"),
    ] {
        for (environment, prefix) in [("production", "www"), ("sandbox", "sandbox")] {
            assert_eq!(
                hosts(json!({ "data_center": data_center, "environment": environment })),
                expected(accounts, &format!("{prefix}.{api}")),
                "{data_center} {environment}"
            );
        }
        let developer = hosts(json!({ "data_center": data_center, "environment": "developer" }));
        if data_center == "cn" {
            // China has no Developer Edition host; its login server still answers.
            let (auth, token, _) = expected(accounts, "").unwrap();
            assert_eq!(developer, Some((auth, token, String::new())));
        } else {
            assert_eq!(developer, expected(accounts, &format!("developer.{api}")));
        }
        assert_eq!(
            connection_types::zoho_data_center_of(&format!("https://{accounts}")),
            Some(data_center)
        );
    }
    for params in [
        json!({ "data_center": "mars" }),
        json!({ "data_center": "EU" }),
    ] {
        assert_eq!(hosts(params.clone()), None, "{params}");
    }
    // An environment with no API host leaves only that empty.
    let staging = zoho_hosts(&json!({ "data_center": "eu", "environment": "staging" })).unwrap();
    assert_eq!(
        (staging.auth_url.as_str(), staging.base_url.as_str()),
        ("https://accounts.zoho.eu/oauth/v2/auth", "")
    );
    assert_eq!(
        connection_types::zoho_data_center_of("https://accounts.zoho.example"),
        None
    );
}

#[test]
fn zoho_crm_descriptor_resolves_its_hosts_and_asks_for_offline_access() {
    let meta = crate::registry::find_connection_type("zoho_crm_oauth").expect("registered");
    let oauth = meta.oauth_config.expect("an OAuth descriptor");
    assert!(oauth.hosts.is_some());
    assert_eq!(oauth.authorize_params, "access_type=offline&prompt=consent");
    assert_eq!(oauth.token_header_prefix, "Zoho-oauthtoken");
    assert!(!oauth.refresh_token_rotates);
    assert_eq!(oauth.reauth_on_error_codes, ["invalid_code"]);
    let data_center = meta
        .fields
        .iter()
        .find(|f| f.name == "data_center")
        .unwrap();
    assert_eq!(
        data_center.enum_values.unwrap_or_default().join(","),
        "us,eu,in,au,jp,ca,sa,uk,cn"
    );
    // The token decides the environment: it is set after the code exchange.
    for name in ["environment", "org_id", "org_name"] {
        let field = meta.fields.iter().find(|f| f.name == name).unwrap();
        assert!(
            matches!(field.access, runtara_dsl::form::FieldAccessMode::Read),
            "{name} is set by the host, not the user"
        );
    }
}

#[test]
fn ebay_is_reachable_from_the_http_agent_and_needs_a_client_and_an_environment() {
    assert!(get_http_extractor_ids().contains(&"ebay_oauth"));
    let extractor = connection_types::EbayOAuthExtractor;
    assert_eq!(extractor.integration_id(), "ebay_oauth");
    for params in [
        json!({ "client_id": "App-PRD-1", "client_secret": "shh" }),
        json!({ "client_id": "App-SBX-1", "environment": "sandbox" }),
    ] {
        let config = extractor.extract(&params).expect("a client is enough");
        assert!(config.url_prefix.is_empty(), "got {:?}", config.url_prefix);
    }
    assert!(extractor.extract(&json!({})).is_err());
    let err = extractor
        .extract(&json!({ "client_id": "App-1", "environment": "staging" }))
        .unwrap_err();
    assert!(err.contains("`staging`"), "{err}");
}

#[test]
fn ebay_hosts_follow_the_environment() {
    use connection_types::ebay_hosts;
    let hosts = |params| ebay_hosts(&params).map(|h| (h.auth_url, h.token_url, h.base_url));
    let expected = |auth: &str, api: &str| {
        Some((
            format!("https://{auth}/oauth2/authorize"),
            format!("https://{api}/identity/v1/oauth2/token"),
            format!("https://{api}"),
        ))
    };
    assert_eq!(hosts(json!({})), expected("auth.ebay.com", "api.ebay.com"));
    assert_eq!(
        hosts(json!({ "environment": "production" })),
        expected("auth.ebay.com", "api.ebay.com")
    );
    assert_eq!(
        hosts(json!({ "environment": "sandbox" })),
        expected("auth.sandbox.ebay.com", "api.sandbox.ebay.com")
    );
    for unknown in ["Sandbox", "staging", ""] {
        assert_eq!(hosts(json!({ "environment": unknown })), None, "{unknown}");
    }
}

#[test]
fn ebay_descriptor_sends_its_runame_as_the_redirect_uri() {
    let meta = crate::registry::find_connection_type("ebay_oauth").expect("registered");
    let oauth = meta.oauth_config.expect("an OAuth descriptor");
    assert!(oauth.hosts.is_some());
    assert_eq!(oauth.redirect_uri_param, "ru_name");
    assert!(matches!(
        oauth.token_endpoint_auth,
        runtara_dsl::agent_meta::TokenEndpointAuth::HttpBasic
    ));
    assert!(!oauth.refresh_token_rotates);
    assert_eq!(oauth.reauth_on_error_codes, ["invalid_grant"]);
    assert_eq!(oauth.token_header_prefix, "");
    let ru_name = meta.fields.iter().find(|f| f.name == "ru_name").unwrap();
    assert!(!ru_name.is_optional, "the authorize URL needs it");
    let environment = meta
        .fields
        .iter()
        .find(|f| f.name == "environment")
        .unwrap();
    assert_eq!(
        environment.enum_values.unwrap_or_default().join(","),
        "production,sandbox"
    );
}

#[test]
fn xero_descriptor_rotates_and_reads_the_organisation_back() {
    let meta = crate::registry::find_connection_type("xero_oauth").expect("registered");
    let oauth = meta.oauth_config.expect("an OAuth descriptor");
    assert_eq!(oauth.token_url, "https://identity.xero.com/connect/token");
    assert_eq!(oauth.base_url, "https://api.xero.com");
    assert!(oauth.refresh_token_rotates);
    assert!(
        oauth
            .default_scopes
            .split(' ')
            .any(|s| s == "offline_access")
    );
    for name in ["tenant_id", "tenant_name"] {
        let field = meta.fields.iter().find(|f| f.name == name).unwrap();
        assert!(
            matches!(field.access, runtara_dsl::form::FieldAccessMode::Read),
            "{name} is set by the host, not the user"
        );
    }
}

#[test]
fn dropbox_descriptor_declares_offline_oauth_and_content_endpoint() {
    assert!(get_http_extractor_ids().contains(&"dropbox_oauth"));
    let extractor = &connection_types::DropboxOAuthExtractor;
    assert_eq!(extractor.integration_id(), "dropbox_oauth");
    assert!(extractor.extract(&json!({})).is_err());
    assert!(extractor.extract(&json!({"client_id": "app_key"})).is_ok());
    assert!(
        extractor
            .extract(&json!({"oauth_app": "dropbox-platform"}))
            .is_ok()
    );

    let meta = crate::registry::find_connection_type("dropbox_oauth").expect("registered");
    let oauth = meta.oauth_config.expect("an OAuth descriptor");
    assert_eq!(oauth.auth_url, "https://www.dropbox.com/oauth2/authorize");
    assert_eq!(oauth.token_url, "https://api.dropboxapi.com/oauth2/token");
    assert_eq!(oauth.base_url, "https://api.dropboxapi.com");
    assert_eq!(oauth.authorize_params, "token_access_type=offline");
    assert!(matches!(
        oauth.token_endpoint_auth,
        runtara_dsl::agent_meta::TokenEndpointAuth::HttpBasic
    ));
    assert!(!oauth.refresh_token_rotates);
    assert!(!oauth.pkce_required);
    assert_eq!(oauth.reauth_on_error_codes, ["invalid_grant"]);
    assert_eq!(oauth.revocation_endpoint, "");

    assert_eq!(meta.named_endpoints.len(), 1);
    assert_eq!(meta.named_endpoints[0].name, "content");
    assert_eq!(
        meta.named_endpoints[0].url,
        "https://content.dropboxapi.com"
    );

    // Keep all three copies of Dropbox's default scopes in lockstep.
    let parsed: connection_types::DropboxOAuthParams =
        serde_json::from_value(json!({"client_id": "k", "client_secret": "s"})).unwrap();
    let scopes_field = meta.fields.iter().find(|f| f.name == "scopes").unwrap();
    assert_eq!(oauth.default_scopes, parsed.scopes);
    assert_eq!(scopes_field.default_value, Some(oauth.default_scopes));

    for name in ["client_id", "client_secret"] {
        let field = meta.fields.iter().find(|f| f.name == name).unwrap();
        assert!(field.trims, "{name} should trim pasted whitespace");
    }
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
// HttpBearerExtractor Tests
// ============================================================================

#[test]
fn test_bearer_extractor_basic() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": "my-secret-token"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Bearer my-secret-token".to_string()),
        "Should have Authorization header"
    );
    assert_eq!(
        config.headers.get("Content-Type"),
        Some(&"application/json".to_string()),
        "Should have Content-Type header"
    );
    assert!(
        config.url_prefix.is_empty(),
        "Should have empty url_prefix when not provided"
    );
    assert!(
        config.query_parameters.is_empty(),
        "Should have no query parameters"
    );
}

#[test]
fn test_bearer_extractor_with_base_url() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": "secret",
        "base_url": "https://api.example.com"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(config.url_prefix, "https://api.example.com");
    assert!(config.headers.contains_key("Authorization"));
}

#[test]
fn test_bearer_extractor_missing_token() {
    let extractor = HttpBearerExtractor;
    let params = json!({});

    let result = extractor.extract(&params);
    assert!(result.is_err(), "Should fail without token");
    assert!(
        result.unwrap_err().contains("Invalid http_bearer"),
        "Error should indicate invalid parameters"
    );
}

#[test]
fn test_bearer_extractor_null_token() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": null
    });

    let result = extractor.extract(&params);
    assert!(result.is_err(), "Should fail with null token");
}

#[test]
fn test_bearer_extractor_empty_token() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": ""
    });

    // Empty token is valid (edge case, but the extractor allows it)
    let config = extractor.extract(&params).expect("Should extract config");
    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Bearer ".to_string())
    );
}

#[test]
fn test_bearer_extractor_integration_id() {
    let extractor = HttpBearerExtractor;
    assert_eq!(extractor.integration_id(), "http_bearer");
}

// ============================================================================
// HttpApiKeyExtractor Tests
// ============================================================================

#[test]
fn test_api_key_extractor_basic() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "my-api-key-123"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(
        config.headers.get("X-API-Key"),
        Some(&"my-api-key-123".to_string()),
        "Should use default header name X-API-Key"
    );
    assert_eq!(
        config.headers.get("Content-Type"),
        Some(&"application/json".to_string())
    );
}

#[test]
fn test_api_key_extractor_custom_header_name() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "secret-key",
        "header_name": "X-Custom-Auth"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(
        config.headers.get("X-Custom-Auth"),
        Some(&"secret-key".to_string()),
        "Should use custom header name"
    );
    assert!(
        !config.headers.contains_key("X-API-Key"),
        "Should not have default header name"
    );
}

#[test]
fn test_api_key_extractor_value_format() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "k-1",
        "header_name": "Authorization",
        "value_format": "Device {}:project"
    });

    let config = extractor.extract(&params).expect("Should extract config");
    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Device k-1:project".to_string())
    );

    // An empty format is the key alone; one with no place for the key is refused.
    let config = extractor
        .extract(&json!({"api_key": "k-1", "value_format": ""}))
        .expect("Should extract config");
    assert_eq!(config.headers.get("X-API-Key"), Some(&"k-1".to_string()));
    let error = extractor
        .extract(&json!({"api_key": "k-1", "value_format": "Token"}))
        .unwrap_err();
    assert!(error.contains("value_format"), "{error}");
}

#[test]
fn test_api_key_extractor_with_base_url() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "key",
        "base_url": "https://api.service.io/v1"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(config.url_prefix, "https://api.service.io/v1");
}

#[test]
fn test_api_key_extractor_missing_api_key() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "header_name": "X-Auth"
    });

    let result = extractor.extract(&params);
    assert!(result.is_err(), "Should fail without api_key");
    assert!(
        result.unwrap_err().contains("Invalid http_api_key"),
        "Error should indicate invalid parameters"
    );
}

#[test]
fn test_api_key_extractor_integration_id() {
    let extractor = HttpApiKeyExtractor;
    assert_eq!(extractor.integration_id(), "http_api_key");
}

#[test]
fn test_api_key_extractor_all_parameters() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "my-key",
        "header_name": "Authorization",
        "base_url": "https://api.test.com"
    });

    let config = extractor.extract(&params).expect("Should extract config");

    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"my-key".to_string())
    );
    assert_eq!(config.url_prefix, "https://api.test.com");
    assert!(config.query_parameters.is_empty());
}

// ============================================================================
// extract_http_config Integration Tests
// ============================================================================

#[test]
fn test_extract_http_config_bearer() {
    let params = json!({
        "token": "bearer-token"
    });

    let config =
        extract_http_config("http_bearer", &params, None).expect("Should extract bearer config");

    assert!(config.headers.contains_key("Authorization"));
    assert!(config.rate_limit_config.is_none());
}

#[test]
fn test_extract_http_config_api_key() {
    let params = json!({
        "api_key": "api-key-value"
    });

    let config =
        extract_http_config("http_api_key", &params, None).expect("Should extract api_key config");

    assert!(config.headers.contains_key("X-API-Key"));
}

#[test]
fn test_extract_http_config_with_rate_limit() {
    let params = json!({
        "token": "token"
    });
    let rate_limit = json!({
        "requests_per_minute": 100,
        "burst_size": 10
    });

    let config = extract_http_config("http_bearer", &params, Some(rate_limit.clone()))
        .expect("Should extract config with rate limit");

    assert_eq!(
        config.rate_limit_config,
        Some(rate_limit),
        "Should preserve rate_limit_config"
    );
}

#[test]
fn test_extract_http_config_unknown_integration_id() {
    let params = json!({});

    let result = extract_http_config("unknown_integration", &params, None);
    assert!(result.is_err(), "Should fail for unknown integration_id");

    let error = result.unwrap_err();
    assert!(
        error.contains("No extractor found"),
        "Error should indicate no extractor found"
    );
    assert!(
        error.contains("unknown_integration"),
        "Error should include the unknown integration_id"
    );
}

#[test]
fn test_extract_http_config_invalid_params() {
    let params = json!({
        "wrong_field": "value"
    });

    let result = extract_http_config("http_bearer", &params, None);
    assert!(result.is_err(), "Should fail with invalid parameters");
}

// ============================================================================
// HttpConnectionConfig Tests
// ============================================================================

#[test]
fn test_http_connection_config_default() {
    let config = HttpConnectionConfig::default();

    assert!(config.headers.is_empty());
    assert!(config.query_parameters.is_empty());
    assert!(config.url_prefix.is_empty());
    assert!(config.rate_limit_config.is_none());
}

#[test]
fn test_http_connection_config_clone() {
    let mut config = HttpConnectionConfig::default();
    config
        .headers
        .insert("Auth".to_string(), "token".to_string());
    config.url_prefix = "https://api.test.com".to_string();

    let cloned = config.clone();

    assert_eq!(cloned.headers.get("Auth"), Some(&"token".to_string()));
    assert_eq!(cloned.url_prefix, "https://api.test.com");
}

// ============================================================================
// Edge Cases and Error Handling
// ============================================================================

#[test]
fn test_bearer_with_special_characters_in_token() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": "tok3n+with/special=chars&more"
    });

    let config = extractor
        .extract(&params)
        .expect("Should handle special chars");
    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Bearer tok3n+with/special=chars&more".to_string())
    );
}

#[test]
fn test_api_key_with_special_characters() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "key+with/special=chars",
        "header_name": "X-Auth-Key"
    });

    let config = extractor
        .extract(&params)
        .expect("Should handle special chars");
    assert_eq!(
        config.headers.get("X-Auth-Key"),
        Some(&"key+with/special=chars".to_string())
    );
}

#[test]
fn test_base_url_with_trailing_slash() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": "token",
        "base_url": "https://api.example.com/"
    });

    let config = extractor.extract(&params).expect("Should extract config");
    assert_eq!(
        config.url_prefix, "https://api.example.com/",
        "Should preserve trailing slash as-is"
    );
}

#[test]
fn test_base_url_with_path() {
    let extractor = HttpApiKeyExtractor;
    let params = json!({
        "api_key": "key",
        "base_url": "https://api.example.com/v2/service"
    });

    let config = extractor.extract(&params).expect("Should extract config");
    assert_eq!(config.url_prefix, "https://api.example.com/v2/service");
}

#[test]
fn test_extractor_with_extra_fields_ignored() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": "my-token",
        "extra_field": "ignored",
        "another_field": 123
    });

    // Extra fields should be ignored (serde default behavior)
    let config = extractor
        .extract(&params)
        .expect("Should extract config, ignoring extra fields");
    assert!(config.headers.contains_key("Authorization"));
}

#[test]
fn test_extractor_with_wrong_type_token() {
    let extractor = HttpBearerExtractor;
    let params = json!({
        "token": 12345  // number instead of string
    });

    let result = extractor.extract(&params);
    assert!(result.is_err(), "Should fail with wrong type for token");
}

// ============================================================================
// MCP Extractor Tests
// ============================================================================

#[test]
fn test_mcp_extractor_registered() {
    let ids = get_http_extractor_ids();
    assert!(ids.contains(&"mcp"), "should contain mcp, got: {:?}", ids);
}

#[test]
fn test_extract_http_config_mcp_minimal() {
    let params = json!({
        "url": "https://mcp.example.com/jsonrpc"
    });
    let config = extract_http_config("mcp", &params, None).expect("extract mcp config");
    assert_eq!(config.url_prefix, "https://mcp.example.com/jsonrpc");
    assert_eq!(
        config.headers.get("Content-Type"),
        Some(&"application/json".to_string())
    );
}

#[test]
fn test_extract_http_config_mcp_with_extra_headers() {
    let params = json!({
        "url": "https://mcp.example.com/jsonrpc",
        "extra_headers": {"X-Custom": "yes"}
    });
    let config = extract_http_config("mcp", &params, None).expect("extract mcp config");
    assert_eq!(config.headers.get("X-Custom"), Some(&"yes".to_string()));
}

#[test]
fn test_extract_http_config_mcp_rejects_non_http_url() {
    let params = json!({
        "url": "ftp://mcp.example.com/jsonrpc"
    });
    let err =
        extract_http_config("mcp", &params, None).expect_err("non-http urls should be rejected");
    assert!(err.contains("http://"), "{err}");
}

#[test]
fn test_extract_http_config_mcp_requires_url() {
    let params = json!({});
    let err = extract_http_config("mcp", &params, None).expect_err("missing url should fail");
    // Either fails at serde (missing field) or at the explicit url-required check.
    assert!(err.contains("url") || err.contains("Invalid mcp"), "{err}");
}

// ============================================================================
// PipedriveExtractor Tests
// ============================================================================

#[test]
fn test_pipedrive_extractor_sends_token_header_to_api_origin() {
    let config = extract_http_config(
        "pipedrive_api_token",
        &json!({ "api_token": "token-value" }),
        None,
    )
    .expect("Should extract config");

    assert_eq!(
        config.headers.get("x-api-token"),
        Some(&"token-value".to_string())
    );
    assert_eq!(config.url_prefix, "https://api.pipedrive.com");
}

#[test]
fn test_pipedrive_extractor_requires_token() {
    let err = extract_http_config("pipedrive_api_token", &json!({}), None)
        .expect_err("missing api_token should fail");
    assert!(err.contains("pipedrive_api_token"), "{err}");
}

#[test]
fn test_pipedrive_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"pipedrive_api_token"));
    let meta = crate::registry::find_connection_type("pipedrive_api_token")
        .expect("pipedrive_api_token is in the static registry");
    assert_eq!(meta.display_name, "Pipedrive");
    let token = meta.fields.iter().find(|f| f.name == "api_token").unwrap();
    assert!(token.is_secret);
}

// ============================================================================
// ShippoExtractor Tests
// ============================================================================

#[test]
fn test_shippo_extractor_sends_the_token_and_pins_the_api_version() {
    let config = extract_http_config(
        "shippo_api_token",
        &json!({ "api_token": "token-value" }),
        None,
    )
    .expect("Should extract config");

    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"ShippoToken token-value".to_string())
    );
    assert_eq!(
        config.headers.get("SHIPPO-API-VERSION"),
        Some(&connection_types::SHIPPO_API_VERSION.to_string())
    );
    assert_eq!(config.url_prefix, "https://api.goshippo.com");
}

#[test]
fn test_shippo_extractor_requires_token() {
    let err = extract_http_config("shippo_api_token", &json!({}), None)
        .expect_err("missing api_token should fail");
    assert!(err.contains("shippo_api_token"), "{err}");
}

#[test]
fn test_shippo_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"shippo_api_token"));
    let meta = crate::registry::find_connection_type("shippo_api_token")
        .expect("shippo_api_token is in the static registry");
    assert_eq!(meta.display_name, "Shippo");
    let token = meta.fields.iter().find(|f| f.name == "api_token").unwrap();
    assert!(token.is_secret);
}

// ============================================================================
// BigCommerceExtractor Tests
// ============================================================================

#[test]
fn test_bigcommerce_extractor_sends_the_token_to_the_stores_api() {
    let config = extract_http_config(
        "bigcommerce_api_token",
        &json!({ "store_hash": "abc123", "access_token": "token-value" }),
        None,
    )
    .expect("Should extract config");

    assert_eq!(
        config.headers.get("X-Auth-Token"),
        Some(&"token-value".to_string())
    );
    assert_eq!(
        config.url_prefix,
        "https://api.bigcommerce.com/stores/abc123"
    );
}

#[test]
fn test_bigcommerce_extractor_refuses_an_invalid_store_hash() {
    let err = extract_http_config(
        "bigcommerce_api_token",
        &json!({ "store_hash": "abc/../xyz", "access_token": "token-value" }),
        None,
    )
    .expect_err("an invalid store hash should fail");
    assert!(err.contains("store hash"), "{err}");
    let err = extract_http_config("bigcommerce_api_token", &json!({}), None)
        .expect_err("missing parameters should fail");
    assert!(err.contains("bigcommerce_api_token"), "{err}");
}

#[test]
fn test_bigcommerce_base_url_accepts_a_store_hash_or_its_api_path() {
    use connection_types::bigcommerce_base_url;
    for input in [
        "abc123",
        " abc123 ",
        "stores/abc123",
        "api.bigcommerce.com/stores/abc123",
        "https://api.bigcommerce.com/stores/abc123",
        "https://api.bigcommerce.com/stores/abc123/",
        "https://api.bigcommerce.com/stores/abc123/v3/",
        "https://api.bigcommerce.com/stores/abc123/v2",
    ] {
        assert_eq!(
            bigcommerce_base_url(input).as_deref(),
            Ok("https://api.bigcommerce.com/stores/abc123"),
            "{input:?}"
        );
    }
}

#[test]
fn test_bigcommerce_base_url_cannot_leave_the_stores_path() {
    use connection_types::bigcommerce_base_url;
    for input in [
        "",
        "/",
        "..",
        "abc.123",
        "abc%2F..",
        "ABC123",
        "abc123?x=1",
        "abc123#x",
        "abc123/../other",
        "abc123/v3/catalog",
        "https://evil.example/stores/abc123",
        "https://api.bigcommerce.com.evil.example/stores/abc123",
        "http://api.bigcommerce.com/stores/abc123",
        "https://api.bigcommerce.com/other/abc123",
        &"a".repeat(65),
    ] {
        assert!(
            bigcommerce_base_url(input).is_err(),
            "{input:?} was accepted"
        );
    }
}

#[test]
fn test_bigcommerce_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"bigcommerce_api_token"));
    let meta = crate::registry::find_connection_type("bigcommerce_api_token")
        .expect("bigcommerce_api_token is in the static registry");
    assert_eq!(meta.display_name, "BigCommerce");
    let token = meta
        .fields
        .iter()
        .find(|f| f.name == "access_token")
        .unwrap();
    assert!(token.is_secret);
    let hash = meta.fields.iter().find(|f| f.name == "store_hash").unwrap();
    assert!(!hash.is_secret);
}

// ============================================================================
// MagentoExtractor Tests
// ============================================================================

#[test]
fn test_magento_extractor_sends_the_token_as_a_bearer_to_the_store() {
    let config = extract_http_config(
        "magento_access_token",
        &json!({ "store_url": "https://shop.example.com/", "access_token": " token-value\n" }),
        None,
    )
    .expect("Should extract config");

    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Bearer token-value".to_string())
    );
    assert_eq!(config.url_prefix, "https://shop.example.com");
}

#[test]
fn test_magento_extractor_refuses_an_invalid_store_url() {
    let err = extract_http_config(
        "magento_access_token",
        &json!({ "store_url": "https://user@shop.example.com", "access_token": "t" }),
        None,
    )
    .expect_err("a store URL with a user should fail");
    assert!(err.contains("store URL"), "{err}");
    let err = extract_http_config("magento_access_token", &json!({}), None)
        .expect_err("missing parameters should fail");
    assert!(err.contains("magento_access_token"), "{err}");
}

#[test]
fn test_magento_base_url_is_the_stores_address() {
    use connection_types::magento_base_url;
    for (input, expected) in [
        ("https://shop.example.com", "https://shop.example.com"),
        (" https://Shop.Example.com/ ", "https://shop.example.com"),
        ("HTTPS://shop.example.com", "https://shop.example.com"),
        ("https://example.com/shop/", "https://example.com/shop"),
        (
            "https://example.com/index.php",
            "https://example.com/index.php",
        ),
        (
            "https://shop.example.com:8443",
            "https://shop.example.com:8443",
        ),
        ("http://localhost:8090", "http://localhost:8090"),
        // An API path pasted after the address.
        ("https://shop.example.com/rest", "https://shop.example.com"),
        (
            "https://shop.example.com/rest/V1/",
            "https://shop.example.com",
        ),
        (
            "https://example.com/shop/rest/all/V1/orders",
            "https://example.com/shop",
        ),
        // A path that only starts like one stays.
        (
            "https://example.com/restaurant",
            "https://example.com/restaurant",
        ),
    ] {
        assert_eq!(
            magento_base_url(input).as_deref(),
            Ok(expected),
            "{input:?}"
        );
    }
}

#[test]
fn test_magento_base_url_names_one_place_only() {
    use connection_types::magento_base_url;
    for input in [
        "",
        "shop.example.com",
        "ftp://shop.example.com",
        "https://",
        "https://user:pass@shop.example.com",
        "https://shop.example.com@evil.example",
        "https://shop.example.com?x=1",
        "https://shop.example.com/#x",
        "https://shop.example.com/a/../b",
        "https://shop.example.com/./b",
        "https://shop.example.com//b",
        "https://shop.example.com/a%2F..",
        "https://shop.example.com/a b",
        "https://shop.example.com\\evil.example",
        "https://-shop.example.com",
        "https://shop..example.com",
        "https://shop.example.com:0",
        "https://shop.example.com:99999",
        "https://shop.example.com:",
        "https://[::1]",
    ] {
        assert!(magento_base_url(input).is_err(), "{input:?} was accepted");
    }
}

#[test]
fn test_magento_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"magento_access_token"));
    let meta = crate::registry::find_connection_type("magento_access_token")
        .expect("magento_access_token is in the static registry");
    assert_eq!(meta.display_name, "Magento / Adobe Commerce");
    let token = meta
        .fields
        .iter()
        .find(|f| f.name == "access_token")
        .unwrap();
    assert!(token.is_secret);
    let url = meta.fields.iter().find(|f| f.name == "store_url").unwrap();
    assert!(!url.is_secret);
    assert!(url.is_url);
}

// ============================================================================
// WooCommerceExtractor Tests
// ============================================================================

#[test]
fn test_woocommerce_extractor_sends_the_key_as_basic_auth_to_the_store() {
    let config = extract_http_config(
        "woocommerce_api_key",
        &json!({
            "store_url": "https://shop.example.com/",
            "consumer_key": " ck_abc\n",
            "consumer_secret": "cs_secret\n"
        }),
        None,
    )
    .expect("Should extract config");

    // base64("ck_abc:cs_secret")
    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Basic Y2tfYWJjOmNzX3NlY3JldA==".to_string())
    );
    assert_eq!(config.url_prefix, "https://shop.example.com");
}

#[test]
fn test_woocommerce_extractor_refuses_an_invalid_store_url() {
    let err = extract_http_config(
        "woocommerce_api_key",
        &json!({
            "store_url": "https://shop.example.com/?rest_route=/wc/v3",
            "consumer_key": "ck_abc",
            "consumer_secret": "cs_secret"
        }),
        None,
    )
    .expect_err("a store URL with a query should fail");
    assert!(err.contains("WooCommerce store URL"), "{err}");
    let err = extract_http_config("woocommerce_api_key", &json!({}), None)
        .expect_err("missing parameters should fail");
    assert!(err.contains("woocommerce_api_key"), "{err}");
}

#[test]
fn test_woocommerce_base_url_is_the_sites_address() {
    use connection_types::woocommerce_base_url;
    for (input, expected) in [
        ("https://shop.example.com", "https://shop.example.com"),
        (" https://Shop.Example.com/ ", "https://shop.example.com"),
        ("https://example.com/shop/", "https://example.com/shop"),
        ("http://localhost:8091", "http://localhost:8091"),
        // An API path pasted after the address.
        (
            "https://shop.example.com/wp-json",
            "https://shop.example.com",
        ),
        (
            "https://shop.example.com/wp-json/wc/v3/orders",
            "https://shop.example.com",
        ),
        (
            "https://example.com/shop/wp-json/wc/v3/",
            "https://example.com/shop",
        ),
        // A path that only starts like one stays.
        (
            "https://example.com/wp-jsonish",
            "https://example.com/wp-jsonish",
        ),
        // Magento's API path is a path like any other here.
        ("https://example.com/rest", "https://example.com/rest"),
    ] {
        assert_eq!(
            woocommerce_base_url(input).as_deref(),
            Ok(expected),
            "{input:?}"
        );
    }
    for input in [
        "",
        "shop.example.com",
        "https://user:pass@shop.example.com",
        "https://shop.example.com/?rest_route=/wc/v3/orders",
        "https://shop.example.com/a/../b",
        "https://[::1]",
    ] {
        assert!(
            woocommerce_base_url(input).is_err(),
            "{input:?} was accepted"
        );
    }
}

#[test]
fn test_woocommerce_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"woocommerce_api_key"));
    let meta = crate::registry::find_connection_type("woocommerce_api_key")
        .expect("woocommerce_api_key is in the static registry");
    assert_eq!(meta.display_name, "WooCommerce");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("consumer_secret").is_secret);
    // The key is the Basic user, which seal is given as it is.
    assert!(!field("consumer_key").is_secret);
    assert!(!field("store_url").is_secret);
    assert!(field("store_url").is_url);
}

// ============================================================================
// ShopwareClientCredentialsExtractor Tests
// ============================================================================

#[test]
fn test_shopware_extractor_pins_the_store_and_sends_no_credential() {
    let config = extract_http_config(
        "shopware_client_credentials",
        &json!({
            "store_url": "https://shop.example.com/admin#/sw/dashboard/index",
            "client_id": "SWIAEXAMPLE",
            "client_secret": "secret"
        }),
        None,
    )
    .expect("Should extract config");

    // The Bearer token is minted at request time, through seal.
    assert!(config.headers.is_empty());
    assert_eq!(config.url_prefix, "https://shop.example.com");
}

#[test]
fn test_shopware_extractor_refuses_an_invalid_store_url() {
    let err = extract_http_config(
        "shopware_client_credentials",
        &json!({
            "store_url": "https://shop.example.com/?sw=1",
            "client_id": "SWIAEXAMPLE",
            "client_secret": "secret"
        }),
        None,
    )
    .expect_err("a store URL with a query should fail");
    assert!(err.contains("Shopware store URL"), "{err}");
    let err = extract_http_config("shopware_client_credentials", &json!({}), None)
        .expect_err("missing parameters should fail");
    assert!(err.contains("shopware_client_credentials"), "{err}");
}

#[test]
fn test_shopware_base_url_is_the_stores_address() {
    use connection_types::shopware_base_url;
    for (input, expected) in [
        ("https://shop.example.com", "https://shop.example.com"),
        (" https://Shop.Example.com/ ", "https://shop.example.com"),
        ("https://example.com/shop/", "https://example.com/shop"),
        ("http://localhost:8092", "http://localhost:8092"),
        // An API path pasted after the address.
        ("https://shop.example.com/api", "https://shop.example.com"),
        (
            "https://example.com/shop/api/search/order",
            "https://example.com/shop",
        ),
        // The Administration's address, as a browser shows it.
        ("https://shop.example.com/admin", "https://shop.example.com"),
        (
            "https://shop.example.com/admin/",
            "https://shop.example.com",
        ),
        (
            "https://example.com/shop/admin#/sw/order/index",
            "https://example.com/shop",
        ),
        // A host or a path that only starts like one stays.
        ("https://admin.example.com", "https://admin.example.com"),
        (
            "https://example.com/administration",
            "https://example.com/administration",
        ),
        ("https://example.com/apis", "https://example.com/apis"),
    ] {
        assert_eq!(
            shopware_base_url(input).as_deref(),
            Ok(expected),
            "{input:?}"
        );
    }
    for input in [
        "",
        "shop.example.com",
        "https://user:pass@shop.example.com",
        "https://shop.example.com/#/sw/dashboard",
        "https://shop.example.com/shop#admin",
        "https://shop.example.com/?x=1",
        "https://shop.example.com/a/../b",
        "https://[::1]",
    ] {
        assert!(shopware_base_url(input).is_err(), "{input:?} was accepted");
    }
}

#[test]
fn test_shopware_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"shopware_client_credentials"));
    let meta = crate::registry::find_connection_type("shopware_client_credentials")
        .expect("shopware_client_credentials is in the static registry");
    assert_eq!(meta.display_name, "Shopware");
    assert!(matches!(
        meta.auth_type,
        Some(runtara_dsl::agent_meta::ConnectionAuthType::Oauth2ClientCredentials)
    ));
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("client_secret").is_secret);
    assert!(!field("client_id").is_secret);
    assert!(!field("store_url").is_secret);
    assert!(field("store_url").is_url);
    // Copied from Shopware's dialog, a key can end in a newline.
    assert!(field("client_id").trims);
    assert!(field("client_secret").trims);
}

// ============================================================================
// Jira Extractor Tests
// ============================================================================

#[test]
fn test_jira_base_url_accepts_a_site_name_or_its_url() {
    use connection_types::jira_base_url;

    for input in [
        "acme",
        " acme ",
        "ACME",
        "acme.atlassian.net",
        "https://acme.atlassian.net/",
        "https://acme.atlassian.net/jira/software/projects/RT/boards/1",
        "acme.atlassian.net/browse/RT-1?filter=1",
    ] {
        assert_eq!(
            jira_base_url(input, None).as_deref(),
            Ok("https://acme.atlassian.net"),
            "{input:?}"
        );
    }
}

#[test]
fn test_jira_base_url_cannot_leave_atlassian_net() {
    use connection_types::jira_base_url;

    for input in [
        "",
        "-acme",
        "acme-",
        "evil.com",
        "acme.atlassian.net.evil.com",
        "acme.atlassian.net.evil.com/path",
        "evil.com/acme.atlassian.net",
        "acme@evil.com",
        "acme.evil.com/",
        "http://acme.atlassian.net",
        "https://acme.atlassian.net?x=/",
    ] {
        assert!(
            jira_base_url(input, None).is_err(),
            "{input:?} was accepted"
        );
    }
}

#[test]
fn test_jira_cloud_id_selects_the_gateway() {
    use connection_types::jira_base_url;

    // Older sites have a suffix after the UUID.
    for id in [
        "11223344-a1b2-3b33-c444-def123456789",
        "fff89a1a-52c8-11e5-91b2-3c15c2bd8caa-ecosystem",
    ] {
        assert_eq!(
            jira_base_url("acme", Some(id)),
            Ok(format!("https://api.atlassian.com/ex/jira/{id}"))
        );
    }
    // The form sends an empty field for a token without scopes.
    for id in ["", "  "] {
        assert_eq!(
            jira_base_url("acme", Some(id)).as_deref(),
            Ok("https://acme.atlassian.net"),
            "{id:?}"
        );
    }
}

#[test]
fn test_jira_cloud_id_cannot_leave_the_gateway_path() {
    use connection_types::jira_base_url;

    let too_long = "a".repeat(65);
    for id in [
        "../evil",
        "a/b",
        "a?b",
        "a#b",
        "a b",
        "a.b",
        too_long.as_str(),
    ] {
        assert!(
            jira_base_url("acme", Some(id)).is_err(),
            "{id:?} was accepted"
        );
    }
}

#[test]
fn test_jira_extractor_sends_basic_auth_to_the_site() {
    let config = extract_http_config(
        "jira_api_token",
        &json!({ "site": "acme", "email": " me@example.com ", "api_token": "token-value\n" }),
        None,
    )
    .expect("Should extract config");

    // base64("me@example.com:token-value")
    assert_eq!(
        config.headers.get("Authorization"),
        Some(&"Basic bWVAZXhhbXBsZS5jb206dG9rZW4tdmFsdWU=".to_string())
    );
    assert_eq!(config.url_prefix, "https://acme.atlassian.net");
}

#[test]
fn test_jira_extractor_uses_the_gateway_with_a_cloud_id() {
    let config = extract_http_config(
        "jira_api_token",
        &json!({
            "site": "acme",
            "email": "me@example.com",
            "api_token": "token-value",
            "cloud_id": "11223344-a1b2-3b33-c444-def123456789",
        }),
        None,
    )
    .expect("Should extract config");

    assert_eq!(
        config.url_prefix,
        "https://api.atlassian.com/ex/jira/11223344-a1b2-3b33-c444-def123456789"
    );
}

#[test]
fn test_jira_extractor_rejects_a_foreign_host() {
    let err = extract_http_config(
        "jira_api_token",
        &json!({ "site": "evil.com", "email": "e", "api_token": "t" }),
        None,
    )
    .expect_err("a foreign host should fail");
    assert!(err.contains("Invalid Jira site"), "{err}");
}

#[test]
fn test_jira_extractor_requires_email_and_token() {
    for params in [
        json!({ "site": "acme", "email": "e" }),
        json!({ "site": "acme", "api_token": "t" }),
    ] {
        let err = extract_http_config("jira_api_token", &params, None)
            .expect_err("missing credentials should fail");
        assert!(err.contains("jira_api_token"), "{err}");
    }
}

#[test]
fn test_jira_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"jira_api_token"));
    let meta = crate::registry::find_connection_type("jira_api_token")
        .expect("jira_api_token is in the static registry");
    assert_eq!(meta.display_name, "Jira (API Token)");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("api_token").is_secret);
    assert!(!field("email").is_secret);
    assert!(field("cloud_id").is_optional);
    for name in ["site", "email", "api_token"] {
        assert!(field(name).is_required, "{name}");
    }
}

// ============================================================================
// Zendesk Extractor Tests
// ============================================================================

#[test]
fn test_zendesk_base_url_accepts_a_subdomain_or_the_account_url() {
    use connection_types::zendesk_base_url;
    for input in [
        "acme",
        " Acme ",
        "acme.zendesk.com",
        "https://acme.zendesk.com/",
    ] {
        assert_eq!(
            zendesk_base_url(input).as_deref(),
            Ok("https://acme.zendesk.com"),
            "{input}"
        );
    }
    assert_eq!(
        zendesk_base_url("acme-support-2").as_deref(),
        Ok("https://acme-support-2.zendesk.com")
    );
}

#[test]
fn test_zendesk_base_url_cannot_leave_zendesk() {
    use connection_types::zendesk_base_url;
    for input in [
        "",
        "evil.com#",
        "evil.com/",
        "acme.evil.com",
        "acme.zendesk.com.evil.com",
        "user@evil.com",
        "acme:8080",
        "-acme",
        "http://acme.zendesk.com",
    ] {
        assert!(zendesk_base_url(input).is_err(), "{input:?} was accepted");
    }
}

#[test]
fn test_zendesk_client_credentials_extractor_pins_the_account() {
    let config = extract_http_config(
        "zendesk_client_credentials",
        &json!({ "subdomain": "acme", "client_id": "runtara", "client_secret": "secret" }),
        None,
    )
    .expect("Should extract config");
    // The Bearer token is minted at request time, not by the extractor.
    assert!(config.headers.is_empty());
    assert_eq!(config.url_prefix, "https://acme.zendesk.com");
}

#[test]
fn test_zendesk_extractor_rejects_a_foreign_host() {
    let err = extract_http_config(
        "zendesk_client_credentials",
        &json!({ "subdomain": "evil.com#", "client_id": "c", "client_secret": "s" }),
        None,
    )
    .expect_err("a foreign host must be rejected");
    assert!(err.contains("Invalid Zendesk subdomain"), "{err}");
}

#[test]
fn test_zendesk_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"zendesk_client_credentials"));
    let meta = crate::registry::find_connection_type("zendesk_client_credentials")
        .expect("zendesk_client_credentials is in the static registry");
    let secret = meta
        .fields
        .iter()
        .find(|f| f.name == "client_secret")
        .unwrap();
    assert!(secret.is_secret);
    let scope = meta.fields.iter().find(|f| f.name == "scope").unwrap();
    assert!(scope.is_optional);
    // The form default is a literal in the attribute; it must match the
    // default the extractor and the token request fall back to.
    assert_eq!(
        scope.default_value,
        Some(connection_types::ZENDESK_DEFAULT_SCOPE)
    );
    let params: connection_types::ZendeskClientCredentialsParams = serde_json::from_value(
        json!({ "subdomain": "acme", "client_id": "c", "client_secret": "s" }),
    )
    .unwrap();
    assert_eq!(params.scope, connection_types::ZENDESK_DEFAULT_SCOPE);
}

// ============================================================================
// UPS Extractor Tests
// ============================================================================

#[test]
fn test_ups_base_url_has_one_host_per_environment() {
    use connection_types::ups_base_url;
    assert_eq!(
        ups_base_url("production"),
        Ok("https://onlinetools.ups.com")
    );
    assert_eq!(ups_base_url(" Sandbox "), Ok("https://wwwcie.ups.com"));
    for input in ["", "cie", "https://wwwcie.ups.com", "evil.com"] {
        assert!(ups_base_url(input).is_err(), "{input:?} was accepted");
    }
}

#[test]
fn test_ups_client_credentials_extractor_pins_the_environment() {
    for (environment, host) in [
        (json!("sandbox"), "https://wwwcie.ups.com"),
        (json!("production"), "https://onlinetools.ups.com"),
        (Value::Null, "https://onlinetools.ups.com"),
    ] {
        let mut params = json!({ "client_id": "cid", "client_secret": "secret" });
        if !environment.is_null() {
            params["environment"] = environment;
        }
        let config = extract_http_config("ups_client_credentials", &params, None)
            .expect("Should extract config");
        // The Bearer token and transaction headers are added at request time.
        assert!(config.headers.is_empty());
        assert_eq!(config.url_prefix, host);
    }
}

#[test]
fn test_ups_extractor_rejects_an_unknown_environment() {
    let err = extract_http_config(
        "ups_client_credentials",
        &json!({ "environment": "evil.com", "client_id": "c", "client_secret": "s" }),
        None,
    )
    .expect_err("an unknown environment must be rejected");
    assert!(err.contains("Invalid UPS environment"), "{err}");
}

#[test]
fn test_paypal_extractor_pins_the_environment_and_refuses_another() {
    for (environment, host) in [
        (json!("sandbox"), "https://api-m.sandbox.paypal.com"),
        (json!("production"), "https://api-m.paypal.com"),
        (Value::Null, "https://api-m.paypal.com"),
    ] {
        let mut params = json!({ "client_id": "cid", "client_secret": "secret" });
        if !environment.is_null() {
            params["environment"] = environment;
        }
        let config = extract_http_config("paypal_client_credentials", &params, None)
            .expect("Should extract config");
        // The Bearer token is added at request time.
        assert!(config.headers.is_empty());
        assert_eq!(config.url_prefix, host);
    }
    let err = extract_http_config(
        "paypal_client_credentials",
        &json!({ "environment": "evil.com", "client_id": "c", "client_secret": "s" }),
        None,
    )
    .expect_err("an unknown environment must be rejected");
    assert!(err.contains("Invalid PayPal environment"), "{err}");
}

// ============================================================================
// BraintreeExtractor Tests
// ============================================================================

#[test]
fn test_braintree_extractor_sends_the_key_pair_as_basic_auth_to_the_environment() {
    for (environment, host) in [
        (
            json!("sandbox"),
            "https://payments.sandbox.braintree-api.com",
        ),
        (json!("production"), "https://payments.braintree-api.com"),
        (Value::Null, "https://payments.braintree-api.com"),
    ] {
        let mut params = json!({ "public_key": " pub\n", "private_key": "secret\n" });
        if !environment.is_null() {
            params["environment"] = environment;
        }
        let config = extract_http_config("braintree_api_keys", &params, None)
            .expect("Should extract config");
        // base64("pub:secret")
        assert_eq!(
            config.headers.get("Authorization"),
            Some(&"Basic cHViOnNlY3JldA==".to_string())
        );
        assert_eq!(config.url_prefix, host);
    }
    let config = extract_http_config(
        "braintree_api_keys",
        &json!({ "environment": null, "public_key": "p", "private_key": "s" }),
        None,
    )
    .expect("a null environment is production");
    assert_eq!(config.url_prefix, "https://payments.braintree-api.com");
}

#[test]
fn test_braintree_extractor_refuses_another_environment_or_missing_keys() {
    let err = extract_http_config(
        "braintree_api_keys",
        &json!({ "environment": "evil.com", "public_key": "p", "private_key": "s" }),
        None,
    )
    .expect_err("an unknown environment must be rejected");
    assert!(err.contains("Invalid Braintree environment"), "{err}");
    let err = extract_http_config(
        "braintree_api_keys",
        &json!({ "environment": 1, "public_key": "p", "private_key": "s" }),
        None,
    )
    .expect_err("an environment that is no string must be rejected");
    assert!(err.contains("braintree_api_keys"), "{err}");
    let err = extract_http_config("braintree_api_keys", &json!({}), None)
        .expect_err("missing keys should fail");
    assert!(err.contains("braintree_api_keys"), "{err}");
}

#[test]
fn test_braintree_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"braintree_api_keys"));
    let meta = crate::registry::find_connection_type("braintree_api_keys")
        .expect("braintree_api_keys is in the static registry");
    assert_eq!(meta.display_name, "Braintree");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("private_key").is_secret);
    // The public key is the Basic user, which seal is given as it is.
    assert!(!field("public_key").is_secret);
    let environment = field("environment");
    assert_eq!(environment.default_value, Some("production"));
    assert_eq!(
        environment.enum_values,
        Some(&["production", "sandbox"][..])
    );
}

// ============================================================================
// TwilioExtractor Tests
// ============================================================================

#[test]
fn test_twilio_extractor_pins_account_url_and_leaves_auth_to_seal() {
    let account_sid = "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let api_key_sid = "SKaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sealed_marker = json!({ "$sealed": { "envelope": {} } });

    // Real saved connections store `auth_token` as a sealed marker object, not
    // plain text; extraction validates SIDs, pins the account base URL, and
    // emits no Authorization header.
    let config = extract_http_config(
        "twilio_credentials",
        &json!({
            "account_sid": format!(" {account_sid}\n"),
            "auth_token": sealed_marker,
        }),
        None,
    )
    .expect("Should extract Account SID config with sealed auth_token");
    assert_eq!(
        config.url_prefix,
        format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}")
    );
    assert!(
        config.headers.is_empty(),
        "auth must be left to seal, got {:?}",
        config.headers
    );

    let scoped = extract_http_config(
        "twilio_credentials",
        &json!({
            "account_sid": account_sid,
            "api_key_sid": format!(" {api_key_sid} "),
            "auth_token": sealed_marker,
        }),
        None,
    )
    .expect("Should extract API Key SID config with sealed auth_token");
    assert_eq!(scoped.url_prefix, config.url_prefix);
    assert!(scoped.headers.is_empty());

    // Blank, whitespace-only, or null optional `api_key_sid` is accepted.
    for optional_key in [json!(""), json!("   \n"), Value::Null] {
        let fallback = extract_http_config(
            "twilio_credentials",
            &json!({
                "account_sid": account_sid,
                "api_key_sid": optional_key,
                "auth_token": sealed_marker,
            }),
            None,
        )
        .expect("blank/null api_key_sid should fall back to account_sid");
        assert_eq!(fallback.url_prefix, config.url_prefix);
        assert!(fallback.headers.is_empty());
    }

    assert_eq!(
        connection_types::twilio_basic_username(account_sid, None),
        Ok(account_sid)
    );
    assert_eq!(
        connection_types::twilio_basic_username(account_sid, Some("  ")),
        Ok(account_sid)
    );
    assert_eq!(
        connection_types::twilio_basic_username(account_sid, Some(&format!(" {api_key_sid} "))),
        Ok(api_key_sid)
    );
}

#[test]
fn test_twilio_extractor_refuses_invalid_sids() {
    let account_sid = "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mistyped_secret = "not-a-twilio-sid-placeholder-val";
    for params in [
        json!({}),
        json!({ "account_sid": 123 }),
        json!({ "account_sid": mistyped_secret }),
        json!({ "account_sid": "acaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }),
        json!({ "account_sid": "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }),
        json!({ "account_sid": "ACaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaag" }),
        json!({ "account_sid": format!("{account_sid}/../x") }),
        json!({ "account_sid": account_sid, "api_key_sid": mistyped_secret }),
        json!({ "account_sid": account_sid, "api_key_sid": "skaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }),
        json!({ "account_sid": account_sid, "api_key_sid": account_sid }),
        json!({ "account_sid": account_sid, "api_key_sid": 123 }),
    ] {
        let err = extract_http_config("twilio_credentials", &params, None)
            .expect_err(&format!("must reject {params}"));
        assert!(
            !err.contains(mistyped_secret),
            "validation error must not echo user-supplied SID value: {err}"
        );
    }
}

#[test]
fn test_twilio_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"twilio_credentials"));
    let meta = crate::registry::find_connection_type("twilio_credentials")
        .expect("twilio_credentials is in the static registry");
    assert_eq!(meta.display_name, "Twilio");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(!field("account_sid").is_secret);
    assert!(!field("api_key_sid").is_secret);
    assert!(field("auth_token").is_secret);
    let endpoint_names: Vec<&str> = meta.named_endpoints.iter().map(|e| e.name).collect();
    assert_eq!(endpoint_names, vec!["lookups", "verify"]);
}

#[test]
fn test_a_null_environment_is_production_and_another_type_is_refused() {
    // As the token request reads it: a null environment is the default one.
    for (integration_id, host) in [
        ("paypal_client_credentials", "https://api-m.paypal.com"),
        ("ups_client_credentials", "https://onlinetools.ups.com"),
    ] {
        let config = extract_http_config(
            integration_id,
            &json!({ "environment": null, "client_id": "c", "client_secret": "s" }),
            None,
        )
        .expect("a null environment is production");
        assert_eq!(config.url_prefix, host, "{integration_id}");
        assert!(
            extract_http_config(
                integration_id,
                &json!({ "environment": 1, "client_id": "c", "client_secret": "s" }),
                None,
            )
            .is_err(),
            "{integration_id}"
        );
    }
    assert_eq!(
        connection_types::connection_environment(&json!({ "environment": null })),
        Ok("production")
    );
    assert!(connection_types::connection_environment(&json!({ "environment": true })).is_err());
}

#[test]
fn test_paypal_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"paypal_client_credentials"));
    let meta = crate::registry::find_connection_type("paypal_client_credentials")
        .expect("paypal_client_credentials is in the static registry");
    let secret = meta
        .fields
        .iter()
        .find(|f| f.name == "client_secret")
        .unwrap();
    assert!(secret.is_secret);
    let environment = meta
        .fields
        .iter()
        .find(|f| f.name == "environment")
        .unwrap();
    assert_eq!(environment.default_value, Some("production"));
    assert_eq!(
        environment.enum_values,
        Some(&["production", "sandbox"][..])
    );
}

#[test]
fn test_ups_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"ups_client_credentials"));
    let meta = crate::registry::find_connection_type("ups_client_credentials")
        .expect("ups_client_credentials is in the static registry");
    let secret = meta
        .fields
        .iter()
        .find(|f| f.name == "client_secret")
        .unwrap();
    assert!(secret.is_secret);
    let environment = meta
        .fields
        .iter()
        .find(|f| f.name == "environment")
        .unwrap();
    assert_eq!(environment.default_value, Some("production"));
    assert_eq!(
        environment.enum_values,
        Some(&["production", "sandbox"][..])
    );
}

// ============================================================================
// SendGridExtractor Tests
// ============================================================================

#[test]
fn test_sendgrid_extractor_pins_region_url_and_leaves_auth_to_seal() {
    let sealed_marker = json!({ "$sealed": { "envelope": {} } });

    for (region, expected_url) in [
        (json!("global"), "https://api.sendgrid.com"),
        (json!(" GLOBAL "), "https://api.sendgrid.com"),
        (json!("eu"), "https://api.eu.sendgrid.com"),
        (json!(" EU\n"), "https://api.eu.sendgrid.com"),
        (json!(""), "https://api.sendgrid.com"),
        (Value::Null, "https://api.sendgrid.com"),
    ] {
        let config = extract_http_config(
            "sendgrid_api_key",
            &json!({
                "api_key": sealed_marker,
                "region": region,
                "default_from": "noreply@example.com",
                "default_from_name": "Acme",
            }),
            None,
        )
        .expect("region should extract");
        assert_eq!(config.url_prefix, expected_url);
        assert!(config.headers.is_empty(), "auth must be left to seal");
    }

    // Missing region defaults to global.
    let default_cfg = extract_http_config(
        "sendgrid_api_key",
        &json!({ "api_key": sealed_marker }),
        None,
    )
    .expect("missing region defaults to global");
    assert_eq!(default_cfg.url_prefix, "https://api.sendgrid.com");
    assert!(default_cfg.headers.is_empty());
}

#[test]
fn test_sendgrid_extractor_refuses_unknown_region_or_bad_types() {
    for params in [
        json!({ "region": "us" }),
        json!({ "region": "evil.example.com" }),
        json!({ "region": 42 }),
        json!({ "region": "global", "default_from": 123 }),
        json!({ "region": "global", "default_from_name": true }),
    ] {
        assert!(
            extract_http_config("sendgrid_api_key", &params, None).is_err(),
            "must reject {params}"
        );
    }
}

#[test]
fn test_sendgrid_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"sendgrid_api_key"));
    let meta = crate::registry::find_connection_type("sendgrid_api_key")
        .expect("sendgrid_api_key is in the static registry");
    assert_eq!(meta.display_name, "SendGrid");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("api_key").is_secret);
    assert!(field("api_key").trims);
    assert!(!field("region").is_secret);
    assert_eq!(field("region").default_value, Some("global"));
    assert_eq!(field("region").enum_values, Some(&["global", "eu"][..]));
    assert!(!field("default_from").is_secret);
    assert!(!field("default_from_name").is_secret);
}

// ============================================================================
// FreshdeskExtractor Tests
// ============================================================================

#[test]
fn test_freshdesk_extractor_pins_subdomain_and_leaves_auth_to_seal() {
    let sealed_marker = json!({ "$sealed": { "envelope": {} } });
    for (case, subdomain, expected_url) in [
        ("bare", "acme", "https://acme.freshdesk.com"),
        (
            "upper_trimmed",
            "  ACME-Help  ",
            "https://acme-help.freshdesk.com",
        ),
        (
            "full_host",
            "acme.freshdesk.com",
            "https://acme.freshdesk.com",
        ),
        (
            "https_url",
            "https://acme.freshdesk.com/",
            "https://acme.freshdesk.com",
        ),
        (
            "browser_url_with_path",
            "https://acme.freshdesk.com/a/tickets/123",
            "https://acme.freshdesk.com",
        ),
    ] {
        let config = extract_http_config(
            "freshdesk_api_key",
            &json!({
                "subdomain": subdomain,
                "api_key": sealed_marker,
            }),
            None,
        )
        .expect(case);
        assert_eq!(config.url_prefix, expected_url, "{case}");
        assert!(
            config.headers.is_empty(),
            "{case}: auth must be left to seal"
        );
    }
}

#[test]
fn test_freshdesk_extractor_rejects_invalid_or_myfreshworks_subdomains() {
    for (case, params) in [
        ("missing", json!({})),
        ("blank", json!({ "subdomain": "   " })),
        ("non_string", json!({ "subdomain": 42 })),
        (
            "myfreshworks",
            json!({ "subdomain": "acme.myfreshworks.com" }),
        ),
        (
            "https_myfreshworks",
            json!({ "subdomain": "https://acme.myfreshworks.com" }),
        ),
        ("other_host", json!({ "subdomain": "evil.example.com" })),
        (
            "http_scheme",
            json!({ "subdomain": "http://acme.freshdesk.com" }),
        ),
        (
            "userinfo",
            json!({ "subdomain": "user@acme.freshdesk.com" }),
        ),
        ("port", json!({ "subdomain": "acme.freshdesk.com:8443" })),
        ("bare_path", json!({ "subdomain": "acme/evil" })),
        ("leading_hyphen", json!({ "subdomain": "-acme" })),
        ("trailing_hyphen", json!({ "subdomain": "acme-" })),
        (
            "nested_subdomain",
            json!({ "subdomain": "a.b.freshdesk.com" }),
        ),
    ] {
        assert!(
            extract_http_config("freshdesk_api_key", &params, None).is_err(),
            "must reject {case}"
        );
    }
    for neo_url in [
        "acme.myfreshworks.com",
        "https://acme.myfreshworks.com",
        "https://acme.myfreshworks.com/a/tickets",
    ] {
        let err = extract_http_config("freshdesk_api_key", &json!({ "subdomain": neo_url }), None)
            .expect_err("myfreshworks.com URL must be rejected");
        assert!(err.contains("myfreshworks.com"), "for {neo_url}: {err}");
    }
}

#[test]
fn test_freshdesk_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"freshdesk_api_key"));
    let meta = crate::registry::find_connection_type("freshdesk_api_key")
        .expect("freshdesk_api_key is in the static registry");
    assert_eq!(meta.display_name, "Freshdesk");
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(!field("subdomain").is_secret);
    assert!(field("subdomain").trims);
    assert!(field("api_key").is_secret);
    assert!(field("api_key").trims);
}

// ============================================================================
// ZapierClientCredentialsExtractor Tests
// ============================================================================

#[test]
fn test_zapier_extractor_pins_api_host_and_leaves_auth_to_seal() {
    let config = extract_http_config(
        "zapier_client_credentials",
        &json!({
            "client_id": "  zapier-client-1  ",
            "client_secret": { "$sealed": { "envelope": {} } },
        }),
        None,
    )
    .expect("sealed client_secret should extract cleanly");

    assert_eq!(config.url_prefix, connection_types::ZAPIER_BASE_URL);
    assert!(
        config.headers.is_empty(),
        "extractor must leave Bearer injection to seal: {:?}",
        config.headers
    );
}

#[test]
fn test_zapier_extractor_rejects_missing_or_blank_client_id() {
    for params in [
        json!({}),
        json!({ "client_id": "" }),
        json!({ "client_id": "   " }),
        json!({ "client_id": 12345 }),
    ] {
        let err = extract_http_config("zapier_client_credentials", &params, None)
            .expect_err("missing or invalid client_id should fail");
        assert!(err.contains("zapier_client_credentials"), "{err}");
    }
}

#[test]
fn test_zapier_connection_type_is_registered() {
    assert!(get_http_extractor_ids().contains(&"zapier_client_credentials"));
    let meta = crate::registry::find_connection_type("zapier_client_credentials")
        .expect("zapier_client_credentials is in the static registry");
    assert_eq!(meta.display_name, "Zapier (OAuth Client Credentials)");
    assert!(matches!(
        meta.auth_type,
        Some(runtara_dsl::agent_meta::ConnectionAuthType::Oauth2ClientCredentials)
    ));
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(!field("client_id").is_secret);
    assert!(field("client_id").trims);
    assert!(field("client_id").is_required);
    assert!(field("client_secret").is_secret);
    assert!(field("client_secret").trims);
    assert!(field("client_secret").is_required);
    assert_eq!(meta.fields.len(), 2, "the Zapier host must stay pinned");
}

// ============================================================================
// GeminiExtractor Tests
// ============================================================================

#[test]
fn test_gemini_extractor_sends_key_header_to_the_api() {
    let config = extract_http_config("gemini_api_key", &json!({ "api_key": "key-value" }), None)
        .expect("Should extract config");

    assert_eq!(
        config.headers.get("x-goog-api-key"),
        Some(&"key-value".to_string())
    );
    assert!(!config.headers.contains_key("Authorization"));
    assert_eq!(config.url_prefix, connection_types::GEMINI_API_BASE_URL);
}

#[test]
fn test_gemini_extractor_requires_key() {
    let err = extract_http_config("gemini_api_key", &json!({}), None)
        .expect_err("missing api_key should fail");
    assert!(err.contains("gemini_api_key"), "{err}");
}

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

// ============================================================================
// HTTP Basic Extractor Tests
// ============================================================================

#[test]
fn test_http_basic_extractor_sends_basic_auth_to_the_base_url() {
    let params = json!({
        "username": "api_user",
        "password": "p:ss wörd",
        "base_url": "https://api.example.com/v1"
    });
    let config =
        extract_http_config("http_basic", &params, None).expect("Should extract basic config");
    assert_eq!(config.url_prefix, "https://api.example.com/v1");
    assert_eq!(
        config.headers["Authorization"],
        // base64("api_user:p:ss wörd"): the password keeps its colon, space and UTF-8.
        "Basic YXBpX3VzZXI6cDpzcyB3w7ZyZA=="
    );
    assert!(get_http_extractor_ids().contains(&"http_basic"));
}

#[test]
fn test_http_basic_username_may_not_contain_a_colon() {
    let params = json!({"username": "a:b", "password": "x", "base_url": "https://api.example.com"});
    let error = extract_http_config("http_basic", &params, None).unwrap_err();
    assert!(error.contains("may not contain ':'"), "{error}");
}

#[test]
fn test_http_basic_requires_username_and_password() {
    let params = json!({"username": "a", "base_url": "https://api.example.com"});
    assert!(extract_http_config("http_basic", &params, None).is_err());
}

// ============================================================================
// PrestaShop Extractor Tests
// ============================================================================

#[test]
fn test_prestashop_base_url_normalizes_root_subpath_and_admin_api_suffix() {
    use connection_types::prestashop_base_url;
    assert_eq!(
        prestashop_base_url("https://shop.example.com/"),
        Ok("https://shop.example.com".to_string())
    );
    assert_eq!(
        prestashop_base_url("https://shop.example.com/admin-api/products"),
        Ok("https://shop.example.com".to_string())
    );
    assert_eq!(
        prestashop_base_url("https://example.com/shop/admin-api"),
        Ok("https://example.com/shop".to_string())
    );
    assert_eq!(
        prestashop_base_url("http://localhost:8090/"),
        Ok("http://localhost:8090".to_string())
    );
    for (case, bad) in [
        ("empty", ""),
        ("missing_scheme", "shop.example.com"),
        ("non_http_scheme", "ftp://shop.example.com"),
        ("userinfo", "https://user:pass@shop.example.com"),
        ("query_string", "https://shop.example.com?x=1"),
        ("fragment", "https://shop.example.com#frag"),
        ("dot_segments", "https://shop.example.com/../evil"),
    ] {
        let err = prestashop_base_url(bad).expect_err(case);
        assert!(
            !err.contains("user:pass"),
            "{case}: error must not echo embedded credentials"
        );
    }
}

#[test]
fn test_prestashop_extractor_validates_non_secret_fields_with_sealed_secret() {
    let sealed_marker = json!({ "$sealed": { "envelope": {} } });
    let config = extract_http_config(
        "prestashop_client_credentials",
        &json!({
            "store_url": "https://example.com/shop/admin-api/",
            "client_id": " prestashop-client\n",
            "client_secret": sealed_marker,
        }),
        None,
    )
    .expect("Should extract PrestaShop config with sealed client_secret");

    assert_eq!(config.url_prefix, "https://example.com/shop");
    assert!(config.headers.is_empty());
    assert!(config.query_parameters.is_empty());
}

#[test]
fn test_prestashop_extractor_rejects_invalid_or_missing_fields() {
    for (case, params) in [
        ("missing_store_url", json!({"client_id": "cid"})),
        (
            "invalid_store_url",
            json!({"store_url": "shop.example.com", "client_id": "cid"}),
        ),
        (
            "missing_client_id",
            json!({"store_url": "https://shop.example.com"}),
        ),
        (
            "blank_client_id",
            json!({"store_url": "https://shop.example.com", "client_id": "   "}),
        ),
        (
            "non_string_scope",
            json!({"store_url": "https://shop.example.com", "client_id": "cid", "scope": 42}),
        ),
    ] {
        assert!(
            extract_http_config("prestashop_client_credentials", &params, None).is_err(),
            "{case}"
        );
    }
}

#[test]
fn test_prestashop_connection_type_is_registered_and_scope_default_matches() {
    assert!(get_http_extractor_ids().contains(&"prestashop_client_credentials"));
    let meta = crate::registry::find_connection_type("prestashop_client_credentials")
        .expect("prestashop_client_credentials is in the static registry");
    assert_eq!(meta.display_name, "PrestaShop");
    assert_eq!(
        meta.auth_type,
        Some(runtara_dsl::agent_meta::ConnectionAuthType::Oauth2ClientCredentials)
    );
    let field = |name: &str| meta.fields.iter().find(|f| f.name == name).unwrap();
    assert!(field("store_url").is_url);
    assert!(field("store_url").is_required);
    assert!(!field("client_id").is_secret);
    assert!(field("client_id").trims);
    assert!(field("client_id").is_required);
    assert!(field("client_secret").is_secret);
    assert!(field("client_secret").trims);
    assert!(field("client_secret").is_required);
    assert!(!field("scope").is_secret);
    assert!(field("scope").trims);
    assert_eq!(
        field("scope").default_value,
        Some(connection_types::PRESTASHOP_DEFAULT_SCOPE)
    );
    let params: connection_types::PrestaShopClientCredentialsParams =
        serde_json::from_value(json!({
            "store_url": "https://shop.example.com",
            "client_id": "cid",
            "client_secret": "s"
        }))
        .unwrap();
    assert_eq!(params.scope, connection_types::PRESTASHOP_DEFAULT_SCOPE);
    for forbidden in [
        "api_client",
        "webservice_key",
        "module_",
        "employee_",
        "profile_",
        "hook_",
        "tab_",
    ] {
        assert!(
            !connection_types::PRESTASHOP_DEFAULT_SCOPE.contains(forbidden),
            "default scope must not include privileged scope {forbidden}"
        );
    }
}
