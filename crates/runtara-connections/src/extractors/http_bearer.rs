// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP Bearer token connection extractor

use runtara_agent_macro::ConnectionParams;
use serde::Deserialize;

/// Parameters for HTTP Bearer token authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[allow(dead_code)] // Macro-derived descriptor owns this schema.
#[connection(
    integration_id = "http_bearer",
    display_name = "HTTP Bearer Token",
    summary = "Call any API that takes an access token.",
    description = "Authenticate HTTP requests using a Bearer token",
    category = "http",
    auth_type = "api_key"
)]
struct HttpBearerParams {
    /// Bearer token for authentication
    #[field(
        display_name = "Token",
        description = "Bearer token for authentication",
        secret,
        trim
    )]
    token: String,
    /// Base URL prefix. Required + https-validated: the proxy pins every
    /// credentialed request to this host so the token cannot be sent to an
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
