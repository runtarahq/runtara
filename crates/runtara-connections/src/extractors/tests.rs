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

// ============================================================================
// HttpApiKeyExtractor Tests
// ============================================================================

// ============================================================================
// extract_http_config Integration Tests
// ============================================================================

// ============================================================================
// HttpConnectionConfig Tests
// ============================================================================

// ============================================================================
// Edge Cases and Error Handling
// ============================================================================

// ============================================================================
// MCP Extractor Tests
// ============================================================================

#[test]
fn test_mcp_extractor_registered() {
    let ids = get_http_extractor_ids();
    assert!(ids.contains(&"mcp"), "should contain mcp, got: {:?}", ids);
}

// ============================================================================
// PipedriveExtractor Tests
// ============================================================================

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

// ============================================================================
// BraintreeExtractor Tests
// ============================================================================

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

// ============================================================================
// HTTP Basic Extractor Tests
// ============================================================================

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

#[test]
fn test_asana_connection_types_are_registered_and_least_privilege() {
    let ids = get_http_extractor_ids();
    assert!(ids.contains(&"asana_access_token"));
    assert!(ids.contains(&"asana_oauth"));

    let pat = crate::registry::find_connection_type("asana_access_token")
        .expect("asana_access_token is in the static registry");
    assert_eq!(pat.display_name, "Asana (Access Token)");
    let token_field = pat
        .fields
        .iter()
        .find(|f| f.name == "access_token")
        .unwrap();
    assert!(token_field.is_secret);
    assert!(token_field.trims);
    assert!(token_field.is_required);

    let oauth = crate::registry::find_connection_type("asana_oauth")
        .expect("asana_oauth is in the static registry");
    assert_eq!(oauth.display_name, "Asana (OAuth 2.0)");
    let cfg = oauth
        .oauth_config
        .expect("asana_oauth declares oauth_config");
    assert_eq!(cfg.auth_url, "https://app.asana.com/-/oauth_authorize");
    assert_eq!(cfg.token_url, "https://app.asana.com/-/oauth_token");
    assert_eq!(cfg.base_url, "https://app.asana.com");
    assert_eq!(
        cfg.token_endpoint_auth,
        runtara_dsl::agent_meta::TokenEndpointAuth::FormBody
    );
    assert!(!cfg.refresh_token_rotates);
    assert!(cfg.revocation_endpoint.is_empty());
    assert_eq!(cfg.reauth_on_error_codes, &["invalid_grant"]);
    assert_eq!(cfg.default_scopes, connection_types::ASANA_DEFAULT_SCOPES);

    let params: connection_types::AsanaOAuthParams = serde_json::from_value(json!({
        "client_id": "120001",
        "client_secret": "s"
    }))
    .unwrap();
    assert_eq!(params.scopes, connection_types::ASANA_DEFAULT_SCOPES);

    for forbidden in [
        "default",
        "openid",
        "webhooks:",
        "organization_exports:",
        "audit_logs:",
        "teams:write",
        "workspaces:write",
        "users:write",
    ] {
        assert!(
            !connection_types::ASANA_DEFAULT_SCOPES
                .split_whitespace()
                .any(|s| s == forbidden || s.starts_with(forbidden)),
            "default scopes must not include privileged scope {forbidden}"
        );
    }
}
