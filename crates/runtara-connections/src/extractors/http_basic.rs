// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP Basic authentication connection extractor

use runtara_agent_macro::ConnectionParams;
use serde::Deserialize;

/// Parameters for HTTP Basic authentication (RFC 7617)
#[derive(Debug, Deserialize, ConnectionParams)]
#[allow(dead_code)] // Macro-derived descriptor owns this schema.
#[connection(
    integration_id = "http_basic",
    display_name = "HTTP Basic Auth",
    summary = "Call any API that takes a username and password.",
    description = "Authenticate HTTP requests with a username and password (HTTP Basic)",
    category = "http",
    auth_type = "username_password"
)]
struct HttpBasicParams {
    /// Username (may not contain a colon)
    #[field(display_name = "Username", description = "Username")]
    username: String,

    /// Password
    #[field(display_name = "Password", description = "Password", secret)]
    password: String,

    /// Base URL prefix. Required + https-validated: the proxy pins every
    /// credentialed request to this host so the credentials cannot be sent to
    /// an attacker-chosen destination.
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
