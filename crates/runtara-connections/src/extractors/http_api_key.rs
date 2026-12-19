// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP API Key connection extractor

use runtara_agent_macro::ConnectionParams;
use serde::Deserialize;

/// Parameters for HTTP API Key authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[allow(dead_code)] // Macro-derived descriptor owns this schema.
#[connection(
    integration_id = "http_api_key",
    display_name = "HTTP API Key",
    summary = "Call any API that takes an API key.",
    description = "Authenticate HTTP requests using an API key header",
    category = "http",
    auth_type = "api_key"
)]
struct HttpApiKeyParams {
    /// API key value
    #[field(display_name = "API Key", description = "API key value", secret, trim)]
    api_key: String,
    /// Header name for the API key (defaults to "X-API-Key")
    #[serde(default = "default_header_name")]
    #[field(
        display_name = "Header Name",
        description = "Header name for the API key",
        default = "X-API-Key"
    )]
    header_name: String,
    /// What the header holds: the key alone (`{}`, the default) or with
    /// text around it (`Token {}`).
    #[serde(default)]
    #[field(
        display_name = "Value Format",
        description = "What the header holds, with {} where the key goes. Leave empty to send the key alone.",
        placeholder = "Token {}"
    )]
    value_format: Option<String>,
    /// Base URL prefix. Required + https-validated: the proxy pins every
    /// credentialed request to this host so the API key cannot be sent to an
    /// attacker-chosen destination.
    #[serde(default)]
    #[field(
        display_name = "Base URL",
        description = "Base URL prefix for all requests (must be https)",
        placeholder = "https://api.example.com",
        is_url,
        is_required
    )]
    base_url: Option<String>,
}

#[allow(dead_code)]
fn default_header_name() -> String {
    "X-API-Key".to_string()
}
