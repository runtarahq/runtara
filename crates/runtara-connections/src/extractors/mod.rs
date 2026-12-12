// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connection parameter schemas and HTTP integration registry.
//!
//! Each integration type defines its `#[derive(ConnectionParams)]` schema here
//! (registered via `static_registry.rs`). Outbound auth headers and sealed
//! secret attachment live in `runtara-connections` (`auth::provider_auth` and
//! `sealed::policy`).

pub mod connection_types;
pub(crate) mod http_api_key;
pub(crate) mod http_basic;
pub(crate) mod http_bearer;
pub(crate) mod http_mtls;

#[cfg(test)]
mod tests;

/// Built-in HTTP-compatible connection `integration_id`s accepted by the
/// generic `http` agent.
pub const HTTP_INTEGRATION_IDS: &[&str] = &[
    "http_bearer",
    "http_basic",
    "http_api_key",
    "http_mtls",
    "shopify_access_token",
    "shopify_client_credentials",
    "openai_api_key",
    "microsoft_entra_client_credentials",
    "http_oauth2_client_credentials",
    "http_oauth2_authorization_code",
    "mailgun",
    "hubspot_private_app",
    "hubspot_access_token",
    "quickbooks_online",
    "xero_oauth",
    "freshbooks_oauth",
    "zoho_crm_oauth",
    "ebay_oauth",
    "dropbox_oauth",
    "stripe_api_key",
    "pipedrive_api_token",
    "shippo_api_token",
    "bigcommerce_api_token",
    "magento_access_token",
    "woocommerce_api_key",
    "shopware_client_credentials",
    "prestashop_client_credentials",
    "gemini_api_key",
    "anthropic_api_key",
    "bedrock_api_key",
    "mistral_api_key",
    "openai_compatible",
    "zendesk_client_credentials",
    "jira_api_token",
    "ups_client_credentials",
    "paypal_client_credentials",
    "braintree_api_keys",
    "twilio_credentials",
    "sendgrid_api_key",
    "freshdesk_api_key",
    "asana_access_token",
    "asana_oauth",
    "zapier_client_credentials",
    "mcp",
];

/// Returns all integration_ids supported by the generic HTTP client,
/// including declared connection types whose base is HTTP-compatible.
pub fn get_http_extractor_ids() -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = HTTP_INTEGRATION_IDS.to_vec();
    let derived: Vec<&'static str> = crate::derived::all()
        .iter()
        .filter(|t| ids.contains(&t.base.integration_id))
        .map(|t| t.meta.integration_id)
        .collect();
    ids.extend(derived);
    ids
}

/// The one agent whose integration list is defined by [`HTTP_INTEGRATION_IDS`]
/// rather than by its own component metadata: the generic HTTP client accepts
/// any HTTP-compatible connection type, and a wasm component cannot see that
/// host registry. Its `meta.json` therefore declares an empty list — see the
/// module docs on `runtara-agent-http`.
const HOST_DYNAMIC_HTTP_AGENT: &str = "http";

/// Host-resolved integration ids for `agent_id`.
///
/// Every agent with a static list declared in its component metadata gets
/// `declared` back unchanged; only the host-dynamic agent is resolved against
/// the HTTP integration registry. This is the single place the platform decides
/// what an agent's integration ids really are — callers must not re-derive it.
pub fn resolve_integration_ids(agent_id: &str, declared: &[String]) -> Vec<String> {
    if runtara_dsl::agent_meta::canonical_agent_id(agent_id)
        == runtara_dsl::agent_meta::canonical_agent_id(HOST_DYNAMIC_HTTP_AGENT)
    {
        return get_http_extractor_ids()
            .into_iter()
            .map(String::from)
            .collect();
    }
    declared.to_vec()
}

/// Rebuild `catalog` with host-resolved integration ids.
///
/// Call once at boot, on the raw catalog the component dispatcher parses from
/// the `meta.json` sidecars, and hand the result to every consumer: the
/// connection-picker endpoint, `IntegrationCompatibility`, graph validation and
/// the agents API all read `integration_ids` and must see the same answer.
pub fn augment_catalog(
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
) -> runtara_dsl::agent_meta::AgentCatalog {
    let agents = catalog
        .agents()
        .iter()
        .map(|agent| {
            let mut agent = agent.clone();
            agent.integration_ids = resolve_integration_ids(&agent.id, &agent.integration_ids);
            agent
        })
        .collect();
    runtara_dsl::agent_meta::AgentCatalog::from_agents(agents)
}
