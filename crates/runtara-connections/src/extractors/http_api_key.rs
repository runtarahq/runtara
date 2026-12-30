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
    description = "Authenticate HTTP requests using an API key in a header or query parameter",
    category = "http",
    auth_type = "api_key"
)]
struct HttpApiKeyParams {
    /// API key value
    #[field(display_name = "API Key", description = "API key value", secret, trim)]
    api_key: String,
    /// Where to place the API key: in an HTTP header (recommended) or a URL
    /// query parameter.
    #[serde(default = "default_send_in")]
    #[field(
        display_name = "Send In",
        description = "Where to send the API key: header (recommended) or query parameter. Prefer header when supported, as query parameters may appear in upstream server access logs.",
        default = "header",
        enum_values = "header,query"
    )]
    send_in: String,
    /// Header name for the API key (defaults to "X-API-Key")
    #[serde(default = "default_header_name")]
    #[field(
        display_name = "Header Name",
        description = "Header name for the API key",
        default = "X-API-Key",
        visible = api_key_in_header
    )]
    header_name: String,
    /// What the header holds: the key alone (`{}`, the default) or with
    /// text around it (`Token {}`).
    #[serde(default)]
    #[field(
        display_name = "Value Format",
        description = "What the header holds, with {} where the key goes. Leave empty to send the key alone.",
        placeholder = "Token {}",
        visible = api_key_in_header
    )]
    value_format: Option<String>,
    /// Query parameter name for the API key (when send_in = "query").
    #[serde(default)]
    #[field(
        display_name = "Query Parameter",
        description = "Query parameter name for the API key (when send_in = \"query\"). Note that query parameters may appear in upstream server access logs.",
        placeholder = "api_key",
        trim,
        visible = api_key_in_query,
        required = api_key_in_query
    )]
    query_param: Option<String>,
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
fn default_send_in() -> String {
    "header".to_string()
}

#[allow(dead_code)]
fn default_header_name() -> String {
    "X-API-Key".to_string()
}

fn api_key_in_header() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::not(runtara_dsl::form::field_equals("send_in", "query"))
}

fn api_key_in_query() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::field_equals("send_in", "query")
}
