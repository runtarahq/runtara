//! SMO-specific connection type definitions
//!
//! This module defines connection types for SMO-specific integrations:
//! - Shopify (shopify_access_token)
//! - OpenAI (openai_api_key)
//! - AWS Bedrock (aws_credentials)
//!
//! These connection types are included in the static agent registry and returned
//! by the `/api/runtime/connections/types` endpoint.

use crate::extractors::{HttpConnectionConfig, HttpConnectionExtractor};
use runtara_agent_macro::ConnectionParams;
use runtara_dsl::agent_meta::OAuthHosts;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

// ============================================================================
// Shopify Connection Type
// ============================================================================

/// Parameters for Shopify Admin API authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "shopify_access_token",
    display_name = "Shopify",
    description = "Connect to Shopify Admin API using an access token",
    category = "ecommerce"
)]
pub struct ShopifyAccessTokenParams {
    /// Shopify Admin API access token
    #[field(
        display_name = "Access Token",
        description = "Shopify Admin API access token (starts with shpat_)",
        placeholder = "shpat_xxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub access_token: String,

    /// Shopify store domain
    #[field(
        display_name = "Shop Domain",
        description = "Your Shopify store domain (e.g., mystore.myshopify.com)",
        placeholder = "mystore.myshopify.com"
    )]
    pub shop_domain: String,

    /// API version (optional). The Shopify agent sends the version it was
    /// built for whatever this says; this one is for requests made through
    /// the connection by other agents, such as HTTP.
    #[serde(default = "default_shopify_api_version")]
    #[field(
        display_name = "API Version",
        description = "Shopify Admin API version for requests made through this connection by other agents, such as HTTP (e.g., 2026-10). The Shopify agent always uses the version it was built for.",
        default = "2026-10"
    )]
    pub api_version: String,
}

fn default_shopify_api_version() -> String {
    "2026-10".to_string()
}

/// HTTP extractor for Shopify connections
pub struct ShopifyExtractor;

impl HttpConnectionExtractor for ShopifyExtractor {
    fn integration_id(&self) -> &'static str {
        "shopify_access_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: ShopifyAccessTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid shopify_access_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert("X-Shopify-Access-Token".to_string(), p.access_token.clone());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        // Build Shopify GraphQL Admin API URL
        let shop = p.shop_domain.trim_end_matches('/');
        let url_prefix = format!("https://{}/admin/api/{}/graphql.json", shop, p.api_version);

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Shopify Client Credentials Connection Type
// ============================================================================

/// Parameters for Shopify Admin API authentication using OAuth2 client credentials.
///
/// Instead of a static access token, the runtime exchanges client_id + client_secret
/// for a short-lived token (24h) at execution time via:
/// POST https://{shop}/admin/oauth/access_token
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "shopify_client_credentials",
    display_name = "Shopify (Client Credentials)",
    description = "Connect to Shopify Admin API using OAuth2 client credentials (client ID and secret)",
    category = "ecommerce"
)]
pub struct ShopifyClientCredentialsParams {
    /// Shopify app Client ID
    #[field(
        display_name = "Client ID",
        description = "Shopify app Client ID from the app dashboard",
        placeholder = "your-client-id",
        secret,
        trim
    )]
    pub client_id: String,

    /// Shopify app Client Secret
    #[field(
        display_name = "Client Secret",
        description = "Shopify app Client Secret from the app dashboard",
        placeholder = "your-client-secret",
        secret,
        trim
    )]
    pub client_secret: String,

    /// Shopify store domain
    #[field(
        display_name = "Shop Domain",
        description = "Your Shopify store domain (e.g., mystore.myshopify.com)",
        placeholder = "mystore.myshopify.com"
    )]
    pub shop_domain: String,

    /// API version (optional). The Shopify agent sends the version it was
    /// built for whatever this says; this one is for requests made through
    /// the connection by other agents, such as HTTP.
    #[serde(default = "default_shopify_api_version")]
    #[field(
        display_name = "API Version",
        description = "Shopify Admin API version for requests made through this connection by other agents, such as HTTP (e.g., 2026-10). The Shopify agent always uses the version it was built for.",
        default = "2026-10"
    )]
    pub api_version: String,

    // -- Access scopes (requested when exchanging credentials for a token) --
    #[serde(default)]
    #[field(display_name = "Read Products", description = "Read product data")]
    pub scope_read_products: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Write Products",
        description = "Create and update products"
    )]
    pub scope_write_products: Option<bool>,

    #[serde(default)]
    #[field(display_name = "Read Orders", description = "Read order data")]
    pub scope_read_orders: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Write Orders",
        description = "Create and update orders"
    )]
    pub scope_write_orders: Option<bool>,

    #[serde(default)]
    #[field(display_name = "Read Inventory", description = "Read inventory levels")]
    pub scope_read_inventory: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Write Inventory",
        description = "Update inventory levels"
    )]
    pub scope_write_inventory: Option<bool>,

    #[serde(default)]
    #[field(display_name = "Read Locations", description = "Read location data")]
    pub scope_read_locations: Option<bool>,

    #[serde(default)]
    #[field(display_name = "Read Customers", description = "Read customer data")]
    pub scope_read_customers: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Write Customers",
        description = "Create and update customers"
    )]
    pub scope_write_customers: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Read Fulfillments",
        description = "Read fulfillment data"
    )]
    pub scope_read_fulfillments: Option<bool>,

    #[serde(default)]
    #[field(
        display_name = "Write Fulfillments",
        description = "Create and update fulfillments"
    )]
    pub scope_write_fulfillments: Option<bool>,
}

/// HTTP extractor for Shopify client credentials connections.
///
/// Note: This extractor provides the URL and content-type header but NOT the
/// access token header. The actual token exchange happens in
/// `shopify::resolve_access_token()` at execution time, since the
/// `HttpConnectionExtractor` trait is synchronous and cannot perform async HTTP calls.
pub struct ShopifyClientCredentialsExtractor;

impl HttpConnectionExtractor for ShopifyClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "shopify_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: ShopifyClientCredentialsParams =
            serde_json::from_value(params.clone()).map_err(|e| {
                format!(
                    "Invalid shopify_client_credentials connection parameters: {}",
                    e
                )
            })?;

        let mut headers = HashMap::new();
        // Access token header is added at execution time by resolve_access_token()
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        let shop = p.shop_domain.trim_end_matches('/');
        let url_prefix = format!("https://{}/admin/api/{}/graphql.json", shop, p.api_version);

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// OpenAI Connection Type
// ============================================================================

/// Parameters for OpenAI API authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "openai_api_key",
    display_name = "OpenAI",
    description = "Connect to OpenAI API for LLM, embeddings, and image generation",
    category = "llm"
)]
pub struct OpenAiApiKeyParams {
    /// OpenAI API key
    #[field(
        display_name = "API Key",
        description = "OpenAI API key (starts with sk-)",
        placeholder = "sk-xxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub api_key: String,

    /// Optional base URL for API requests (for proxies or compatible APIs)
    #[serde(default = "default_openai_base_url")]
    #[field(
        display_name = "Base URL",
        description = "API base URL (use default for OpenAI, or custom URL for compatible APIs)",
        default = "https://api.openai.com/v1"
    )]
    pub base_url: String,

    /// Optional organization ID
    #[serde(default)]
    #[field(
        display_name = "Organization ID",
        description = "Optional OpenAI organization ID"
    )]
    pub organization_id: Option<String>,
}

fn default_openai_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

/// HTTP extractor for OpenAI connections
pub struct OpenAiExtractor;

impl HttpConnectionExtractor for OpenAiExtractor {
    fn integration_id(&self) -> &'static str {
        "openai_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: OpenAiApiKeyParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid openai_api_key connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), format!("Bearer {}", p.api_key));
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        if let Some(org_id) = p.organization_id
            && !org_id.is_empty()
        {
            headers.insert("OpenAI-Organization".to_string(), org_id);
        }

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: p.base_url,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Google Gemini Connection Type
// ============================================================================

/// The Gemini API. Paths are relative to this base, which names the API version.
pub const GEMINI_API_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Parameters for Google Gemini API key authentication
#[derive(Deserialize, ConnectionParams)]
#[connection(
    integration_id = "gemini_api_key",
    display_name = "Google Gemini",
    description = "Connect to Gemini models with a Google AI Studio API key",
    category = "llm",
    auth_type = "api_key"
)]
pub struct GeminiApiKeyParams {
    /// Gemini API key
    #[field(
        display_name = "API Key",
        description = "API key from Google AI Studio (aistudio.google.com/apikey). Google's terms require a billed project for apps used in the EEA, Switzerland or the UK.",
        secret,
        trim
    )]
    pub api_key: String,
}

/// HTTP extractor for Google Gemini connections
pub struct GeminiExtractor;

impl HttpConnectionExtractor for GeminiExtractor {
    fn integration_id(&self) -> &'static str {
        "gemini_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: GeminiApiKeyParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid gemini_api_key connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert("x-goog-api-key".to_string(), p.api_key);

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: GEMINI_API_BASE_URL.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// AWS Bedrock Connection Type
// ============================================================================

/// Parameters for AWS Bedrock authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "aws_credentials",
    display_name = "AWS Credentials",
    description = "AWS credentials for Bedrock and other AWS services",
    category = "llm"
)]
pub struct AwsCredentialsParams {
    /// AWS Access Key ID
    #[field(
        display_name = "Access Key ID",
        description = "AWS Access Key ID",
        placeholder = "AKIAIOSFODNN7EXAMPLE",
        trim
    )]
    #[serde(alias = "access_key_id")]
    pub aws_access_key_id: String,

    /// AWS Secret Access Key
    #[field(
        display_name = "Secret Access Key",
        description = "AWS Secret Access Key",
        secret,
        trim
    )]
    #[serde(alias = "secret_access_key")]
    pub aws_secret_access_key: String,

    /// AWS Region
    #[field(
        display_name = "Region",
        description = "AWS region for Bedrock (e.g., us-east-1)",
        placeholder = "us-east-1",
        default = "us-east-1"
    )]
    #[serde(default = "default_aws_region", alias = "region")]
    pub aws_region: String,

    /// Optional session token for temporary credentials
    #[serde(default, alias = "session_token")]
    #[field(
        display_name = "Session Token",
        description = "Optional AWS session token for temporary credentials",
        secret,
        trim
    )]
    pub aws_session_token: Option<String>,

    /// Optional custom endpoint. Leave blank for the default AWS regional
    /// endpoint of whatever service the calling agent targets (e.g. SQS →
    /// `https://sqs.{region}.amazonaws.com`). Set for LocalStack, VPC
    /// endpoints, GovCloud, or other custom hosts.
    #[serde(default)]
    #[field(
        display_name = "Endpoint",
        description = "Custom endpoint URL; leave blank for AWS defaults (LocalStack, VPC endpoints, GovCloud)",
        placeholder = "https://localhost:4566"
    )]
    pub endpoint: Option<String>,
}

/// Connection-specific extractor marker for AWS credentials.
///
/// AWS does not implement [`HttpConnectionExtractor`] because its requests
/// require service-aware SigV4 signing. Host-side connection facilities use
/// this same marker to attach AWS-specific resource extraction and routing.
pub struct AwsCredentialsExtractor;

fn default_aws_region() -> String {
    "us-east-1".to_string()
}

// Note: AWS Bedrock doesn't use a simple HTTP extractor because it requires
// AWS SigV4 signing. The bedrock agent handles authentication directly.
// We only register the connection type for the schema, not an HTTP extractor.

// ============================================================================
// PostgreSQL Database Connection Type (for Object Store)
// ============================================================================

/// Parameters for a Telegram Bot connection (used by channel triggers)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "telegram_bot",
    display_name = "Telegram Bot",
    description = "Connect a Telegram Bot for conversational channel triggers",
    category = "messaging",
    auth_type = "api_key"
)]
pub struct TelegramBotParams {
    /// Telegram Bot API token (from @BotFather)
    #[field(
        display_name = "Bot Token",
        description = "Telegram Bot API token obtained from @BotFather",
        placeholder = "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11",
        secret,
        trim
    )]
    pub bot_token: String,

    /// The secret token given to `setWebhook`, which Telegram sends back with
    /// each webhook call. A trigger bound to the connection refuses a call
    /// without it.
    #[serde(default)]
    #[field(
        display_name = "Webhook Secret Token",
        description = "The secret_token you gave setWebhook (1-256 of A-Z, a-z, 0-9, _ and -). Webhook calls without it are refused.",
        placeholder = "a-long-random-token",
        secret,
        trim
    )]
    pub webhook_secret: Option<String>,
}

// ============================================================================
// Slack Bot Connection Type
// ============================================================================

/// Parameters for a Slack Bot connection (used by channel triggers)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "slack_bot",
    named_endpoint(name = "files", url = "https://files.slack.com/files-pri"),
    display_name = "Slack Bot",
    description = "Connect a Slack Bot for conversational channel triggers",
    category = "messaging",
    auth_type = "api_key"
)]
pub struct SlackBotParams {
    /// Slack Bot User OAuth Token (starts with xoxb-)
    #[field(
        display_name = "Bot Token",
        description = "Slack Bot User OAuth Token from the app's OAuth & Permissions page",
        placeholder = "xoxb-xxxxxxxxxxxx-xxxxxxxxxxxx-xxxxxxxxxxxxxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub bot_token: String,

    /// Slack Signing Secret (for verifying webhook requests)
    #[field(
        display_name = "Signing Secret",
        description = "Signing Secret from the app's Basic Information page, used to verify webhook requests",
        placeholder = "a1b2c3d4e5f6...",
        secret,
        trim
    )]
    pub signing_secret: String,
}

// ============================================================================
// Microsoft Teams Bot Connection Type
// ============================================================================

/// Parameters for a Microsoft Teams Bot connection (used by channel triggers)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "teams_bot",
    display_name = "Microsoft Teams Bot",
    description = "Connect a Microsoft Teams Bot for conversational channel triggers",
    category = "messaging",
    auth_type = "oauth2_client_credentials"
)]
pub struct TeamsBotParams {
    /// Microsoft App ID (from Azure Bot registration)
    #[field(
        display_name = "App ID",
        description = "Microsoft App ID from the Azure Bot resource",
        placeholder = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
        trim
    )]
    pub app_id: String,

    /// Microsoft App Password (Client Secret)
    #[field(
        display_name = "App Password",
        description = "Client secret from the Azure Bot resource's certificates & secrets",
        placeholder = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub app_password: String,

    /// Microsoft Entra tenant ID (required for single-tenant bots)
    #[serde(default)]
    #[field(
        display_name = "Tenant ID",
        description = "Microsoft Entra tenant ID of the Azure Bot registration (required for single-tenant bots)",
        placeholder = "00000000-0000-0000-0000-000000000000"
    )]
    pub azure_tenant_id: Option<String>,

    /// App registration type. Single-tenant is the default; Microsoft deprecated
    /// creation of multi-tenant bots after 2025-07-31 (existing ones keep working).
    #[serde(default)]
    #[field(
        display_name = "App Type",
        description = "Azure Bot app registration type. Single Tenant requires the Tenant ID; Multi Tenant is legacy (creation deprecated by Microsoft in July 2025)",
        enum_values = "single_tenant,multi_tenant",
        default = "single_tenant"
    )]
    pub app_type: Option<String>,

    /// Microsoft identity authority host.
    #[serde(default = "default_microsoft_entra_authority_host")]
    #[field(
        display_name = "Authority Host",
        description = "Microsoft identity authority host (must be https). Only change for testing against a mock authority",
        default = "https://login.microsoftonline.com",
        is_url
    )]
    pub authority_host: String,
}

// ============================================================================
// Microsoft Entra OAuth2 Client Credentials Connection Type
// ============================================================================

/// Parameters for Microsoft Entra OAuth2 client credentials authentication.
///
/// This is intentionally resource-agnostic: callers provide the resource scope
/// and API base URL, so the same connection type can be used for Microsoft Graph,
/// Dynamics 365 Business Central, or another API protected by Microsoft Entra ID.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "microsoft_entra_client_credentials",
    display_name = "Microsoft Entra OAuth2 (Client Credentials)",
    description = "Connect to Microsoft Entra-protected APIs using OAuth2 client credentials",
    category = "api",
    service_id = "microsoft_entra",
    auth_type = "oauth2_client_credentials"
)]
pub struct MicrosoftEntraClientCredentialsParams {
    /// Microsoft Entra tenant ID or tenant domain.
    #[field(
        display_name = "Tenant ID",
        description = "Microsoft Entra tenant ID or tenant domain",
        placeholder = "00000000-0000-0000-0000-000000000000"
    )]
    pub tenant_id: String,

    /// Microsoft Entra application client ID.
    #[field(
        display_name = "Client ID",
        description = "Application (client) ID from the Microsoft Entra app registration",
        placeholder = "00000000-0000-0000-0000-000000000000",
        trim
    )]
    pub client_id: String,

    /// Microsoft Entra application client secret.
    #[field(
        display_name = "Client Secret",
        description = "Client secret from the Microsoft Entra app registration",
        secret,
        trim
    )]
    pub client_secret: String,

    /// OAuth2 client credentials scope for the target resource.
    #[field(
        display_name = "Scope",
        description = "OAuth2 scope for the target resource, for example https://graph.microsoft.com/.default or https://api.businesscentral.dynamics.com/.default",
        placeholder = "https://graph.microsoft.com/.default"
    )]
    pub scope: String,

    /// Base URL for proxied API requests.
    #[field(
        display_name = "Base URL",
        description = "Base URL for API requests, for example https://graph.microsoft.com/v1.0 or https://api.businesscentral.dynamics.com/v2.0/production/api/v2.0 (must be https)",
        placeholder = "https://graph.microsoft.com/v1.0",
        is_url,
        is_required
    )]
    pub base_url: String,

    /// Microsoft identity authority host.
    #[serde(default = "default_microsoft_entra_authority_host")]
    #[field(
        display_name = "Authority Host",
        description = "Microsoft identity authority host (must be https)",
        default = "https://login.microsoftonline.com",
        is_url
    )]
    pub authority_host: String,
}

fn default_microsoft_entra_authority_host() -> String {
    "https://login.microsoftonline.com".to_string()
}

/// HTTP extractor for Microsoft Entra client credentials connections.
///
/// The bearer token is not resolved here. Workflows forward the connection ID
/// and the host-side proxy exchanges the token and injects Authorization.
pub struct MicrosoftEntraClientCredentialsExtractor;

impl HttpConnectionExtractor for MicrosoftEntraClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "microsoft_entra_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: MicrosoftEntraClientCredentialsParams = serde_json::from_value(params.clone())
            .map_err(|e| {
                format!(
                    "Invalid microsoft_entra_client_credentials connection parameters: {}",
                    e
                )
            })?;

        let base_url = p.base_url.trim();
        if base_url.is_empty() {
            return Err(
                "Invalid microsoft_entra_client_credentials connection: missing base_url"
                    .to_string(),
            );
        }

        let mut headers = HashMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: base_url.trim_end_matches('/').to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Mailgun Connection Type
// ============================================================================

/// Parameters for Mailgun email service connection
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "mailgun",
    named_endpoint(
        name = "messages-us",
        url = "https://api.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "messages-eu",
        url = "https://api.eu.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "storage-us-west1",
        url = "https://storage-us-west1.api.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "storage-us-east4",
        url = "https://storage-us-east4.api.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "storage-europe-west1",
        url = "https://storage-europe-west1.api.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "storage-us",
        url = "https://storage.api.mailgun.net/v3/domains/{domain}/messages"
    ),
    named_endpoint(
        name = "storage-eu",
        url = "https://storage.eu.mailgun.net/v3/domains/{domain}/messages"
    ),
    display_name = "Mailgun",
    description = "Connect to Mailgun for sending and receiving emails",
    category = "email",
    auth_type = "api_key"
)]
pub struct MailgunParams {
    /// Mailgun API key
    #[field(
        display_name = "API Key",
        description = "Mailgun API key (starts with key-)",
        placeholder = "key-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub api_key: String,

    /// Mailgun domain
    #[field(
        display_name = "Domain",
        description = "Mailgun sending domain (e.g. mg.example.com)",
        placeholder = "mg.example.com"
    )]
    pub domain: String,

    /// Mailgun region (US or EU)
    #[serde(default = "default_mailgun_region")]
    #[field(
        display_name = "Region",
        description = "Mailgun region: us (default) or eu",
        default = "us"
    )]
    pub region: String,

    /// Webhook signing key (for verifying inbound webhook requests)
    #[serde(default)]
    #[field(
        display_name = "Webhook Signing Key",
        description = "Webhook signing key from Mailgun dashboard (for verifying inbound webhooks)",
        secret,
        trim
    )]
    pub webhook_signing_key: Option<String>,
}

fn default_mailgun_region() -> String {
    "us".to_string()
}

/// HTTP extractor for Mailgun connections
pub struct MailgunExtractor;

impl HttpConnectionExtractor for MailgunExtractor {
    fn integration_id(&self) -> &'static str {
        "mailgun"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: MailgunParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid mailgun connection parameters: {}", e))?;

        let base_url = match p.region.as_str() {
            "eu" => format!("https://api.eu.mailgun.net/v3/{}", p.domain),
            _ => format!("https://api.mailgun.net/v3/{}", p.domain),
        };

        // Mailgun uses HTTP Basic auth: api:{api_key}
        let auth = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("api:{}", p.api_key),
        );

        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), format!("Basic {}", auth));

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: base_url,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// HubSpot Connection Type (OAuth2 Authorization Code)
// ============================================================================

/// Parameters for HubSpot OAuth2 authorization code flow.
///
/// The user provides client_id, client_secret, and scopes when creating
/// the connection. The OAuth callback handler then merges access_token,
/// refresh_token, and token_expires_at into connection_parameters after
/// the user completes authorization in the browser.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "hubspot_private_app",
    display_name = "HubSpot",
    description = "Connect to HubSpot CRM using OAuth2 authorization",
    category = "crm",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://app.hubspot.com/oauth/authorize",
    oauth_token_url = "https://api.hubapi.com/oauth/v1/token",
    oauth_default_scopes = "oauth crm.objects.contacts.read crm.objects.contacts.write crm.objects.companies.read crm.objects.companies.write crm.objects.deals.read crm.objects.deals.write crm.objects.quotes.read crm.objects.quotes.write crm.objects.line_items.read crm.objects.line_items.write crm.objects.owners.read",
    oauth_base_url = "https://api.hubapi.com"
)]
pub struct HubSpotPrivateAppParams {
    /// HubSpot app Client ID
    #[field(
        display_name = "Client ID",
        description = "Client ID from your HubSpot app settings",
        placeholder = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// HubSpot app Client Secret
    #[field(
        display_name = "Client Secret",
        description = "Client Secret from your HubSpot app settings",
        placeholder = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_hubspot_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes (e.g. 'crm.objects.contacts.read crm.objects.deals.read')",
        default = "oauth crm.objects.contacts.read crm.objects.contacts.write crm.objects.companies.read crm.objects.companies.write crm.objects.deals.read crm.objects.deals.write crm.objects.quotes.read crm.objects.quotes.write crm.objects.line_items.read crm.objects.line_items.write crm.objects.owners.read",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_hubspot_scopes() -> String {
    "oauth crm.objects.contacts.read crm.objects.contacts.write crm.objects.companies.read crm.objects.companies.write crm.objects.deals.read crm.objects.deals.write crm.objects.quotes.read crm.objects.quotes.write crm.objects.line_items.read crm.objects.line_items.write crm.objects.owners.read".to_string()
}

/// QuickBooks Online (Intuit) — OAuth 2.0 authorization-code connection.
///
/// Bring-your-own Intuit app: `client_id`/`client_secret` are entered per connection.
/// The descriptor drives every provider quirk: HTTP Basic on the token endpoint,
/// rotating refresh tokens, sandbox/prod host selection by `environment`, the
/// `/v3/company/{realm_id}` path template, and capturing `realmId` off the callback.
///
/// Intuit splits one credential across two hosts: the Accounting API v3 (the base
/// URL above) and the app-foundations GraphQL API, which is where Intuit Enterprise
/// Suite **dimension** definitions live — the only way to turn the opaque
/// `Line[].CustomExtensions[]` ids stamped on invoice lines into labels
/// (`Dimension` / `DimensionValue` are not v3 query entities; querying them returns
/// HTTP 400 `QueryValidationError`). The `graphql` named endpoint declares that
/// second host so an HTTP step bound to this connection can reach it under the same
/// managed OAuth token, without the proxy's base-URL pin having to be loosened.
///
/// Two provider restrictions sit in front of that endpoint, and both surface as an
/// authorization failure rather than anything this descriptor can detect:
/// the Dimensions API is limited to Silver-tier-and-above Intuit partners, and it
/// needs a restricted scope the connection does not request by default (see
/// `scopes`). A connection can be perfectly valid and still 403 there.
///
/// Note that Intuit runs a *second*, separate GraphQL host — `api.intuit.com/graphql`
/// for the general QuickBooks GraphQL API. It is not declared here because nothing
/// needs it yet; add another `named_endpoint` if that changes.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "quickbooks_online",
    // Endpoint, headers and scopes below are per Intuit's "Get started with
    // dimensions" (developer.intuit.com/app/developer/ies/docs/workflows/
    // manage-dimensions/get-started-with-dimensions).
    //
    // No `headers`: that page lists exactly two required headers, `Content-Type:
    // application/json` and `Authorization: Bearer …`. The proxy injects the
    // Authorization, and the http agent sets Content-Type on a JSON body, so
    // nothing is left to declare. In particular Intuit does NOT want the realm in
    // a header — it is carried by the token — and declaring one anyway would be
    // actively harmful, since a header template is strict and would fail-close
    // every request from a connection whose realm_id is unset.
    //
    // No `sandbox_url`: Intuit documents a single GraphQL endpoint with no
    // sandbox variant, so a sandbox connection correctly uses this same host.
    named_endpoint(name = "graphql", url = "https://qb.api.intuit.com/graphql"),
    display_name = "QuickBooks Online",
    description = "Connect to Intuit QuickBooks Online (Accounting API v3) using OAuth2 authorization",
    category = "erp",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://appcenter.intuit.com/connect/oauth2",
    oauth_token_url = "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer",
    oauth_default_scopes = "com.intuit.quickbooks.accounting",
    oauth_token_auth = "basic",
    oauth_refresh_rotates = true,
    oauth_base_url = "https://quickbooks.api.intuit.com",
    oauth_sandbox_base_url = "https://sandbox-quickbooks.api.intuit.com",
    oauth_base_url_path_template = "/v3/company/{realm_id}",
    oauth_extra_callback_params = "realm_id:realmId:true",
    oauth_reauth_on_error_codes = "invalid_grant",
    oauth_revocation_endpoint = "https://developer.api.intuit.com/v2/oauth2/tokens/revoke",
    oauth_pkce_required = true
)]
pub struct QuickBooksOnlineParams {
    /// Intuit app Client ID
    #[field(
        display_name = "Client ID",
        description = "Client ID from your Intuit app's keys",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// Intuit app Client Secret
    #[field(
        display_name = "Client Secret",
        description = "Client Secret from your Intuit app's keys",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// Target Intuit environment: "sandbox" or "production"
    #[serde(default = "default_quickbooks_environment")]
    #[field(
        display_name = "Environment",
        description = "Target Intuit environment: 'sandbox' or 'production'",
        default = "sandbox",
        enum_values = "sandbox,production",
        requires_reauthorization
    )]
    pub environment: String,

    /// Realm ID (Company ID) — populated automatically by the OAuth callback
    #[serde(default)]
    #[field(
        display_name = "Realm ID (Company ID)",
        description = "Populated automatically after OAuth consent",
        access = "read"
    )]
    pub realm_id: Option<String>,

    /// OAuth2 scopes (space-separated).
    ///
    /// The default covers the Accounting API only. The `graphql` named endpoint
    /// (Intuit Enterprise Suite dimensions) needs `app-foundations
    /// .custom-dimensions.read` on top — see the description below. That scope is
    /// deliberately NOT in the default: Intuit classes it as a *restricted* scope
    /// that an app must first enable on its Permissions page, and requesting one
    /// the app has not been granted fails the authorization request outright. So
    /// defaulting it on would break consent for every connection whose app has no
    /// dimensions access, to help the few that do.
    #[serde(default = "default_quickbooks_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. The default covers the Accounting API. \
                       To read Intuit Enterprise Suite dimensions (the 'graphql' endpoint), also \
                       add 'app-foundations.custom-dimensions.read' — and \
                       'app-foundations.custom-dimensions.write' to create or disable dimension \
                       values. Those are restricted scopes: enable them first on your app's \
                       Permissions page in the Intuit Developer Portal (Silver tier or higher), \
                       or consent will fail.",
        default = "com.intuit.quickbooks.accounting",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_quickbooks_environment() -> String {
    "sandbox".to_string()
}

fn default_quickbooks_scopes() -> String {
    "com.intuit.quickbooks.accounting".to_string()
}

/// HTTP extractor for QuickBooks Online connections.
///
/// Registering this is what lets the generic `http` agent bind a
/// `quickbooks_online` connection — the agent's `integration_ids` list IS the
/// extractor registry (`resolve_integration_ids`), so without an entry here the
/// connection never appears in the step's connection picker. The typed
/// `quickbooks` agent covers Accounting API v3; the http agent covers everything
/// Intuit exposes that v3 does not, notably the `graphql` named endpoint above.
///
/// No credentials are set here, and `url_prefix` is inert: at runtime the proxy
/// resolves both the bearer token and the base URL from the connection descriptor
/// (`describe_oauth_authcode_auth`), which is also what keeps the rotating OAuth
/// token working. The values below exist for the extractor contract and the
/// registry's validation role.
pub struct QuickBooksOnlineExtractor;

impl HttpConnectionExtractor for QuickBooksOnlineExtractor {
    fn integration_id(&self) -> &'static str {
        "quickbooks_online"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        // access_token/refresh_token/realm_id arrive later via the OAuth callback,
        // so the client (its own client_id, or a platform app) is the only thing
        // guaranteed present on a stored connection.
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid quickbooks_online connection: missing client_id".to_string());
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// Xero Accounting API, authorized through an OAuth 2.0 web app: the tenant's
/// own (Client ID and Secret below) or a platform app.
///
/// One Xero token can reach every organisation its user authorized, so each
/// request names the organisation in a `xero-tenant-id` header. Xero does not
/// name it in the callback: after the code exchange the host asks
/// `https://api.xero.com/connections` which organisation this consent
/// authorized and stores it as `tenant_id`, and the proxy sends it with every
/// request (`provider_auth.rs`). A connection without one has no base URL, so
/// its requests are refused rather than sent without an organisation.
///
/// Scopes are Xero's granular ones, which apps created from March 2026 get
/// instead of `accounting.transactions`. Xero rotates the refresh token on
/// every refresh.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "xero_oauth",
    display_name = "Xero",
    description = "Connect to the Xero Accounting API with OAuth 2.0 authorization",
    category = "erp",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://login.xero.com/identity/connect/authorize",
    oauth_token_url = "https://identity.xero.com/connect/token",
    oauth_default_scopes = "offline_access accounting.invoices accounting.payments accounting.contacts accounting.settings",
    oauth_token_auth = "basic",
    oauth_refresh_rotates = true,
    oauth_base_url = "https://api.xero.com",
    oauth_reauth_on_error_codes = "invalid_grant"
)]
pub struct XeroOAuthParams {
    /// Xero app Client ID
    #[field(
        display_name = "Client ID",
        description = "Client ID of your Xero web app (developer.xero.com, My Apps)",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// Xero app Client Secret
    #[field(
        display_name = "Client Secret",
        description = "Client secret generated for your Xero web app",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// The organisation the consent authorized, set after the code exchange
    #[serde(default)]
    #[field(
        display_name = "Tenant ID",
        description = "The Xero organisation this connection uses, set automatically after authorization",
        access = "read"
    )]
    pub tenant_id: Option<String>,

    /// The organisation's name, for display
    #[serde(default)]
    #[field(
        display_name = "Organisation",
        description = "Name of the Xero organisation, set automatically after authorization",
        access = "read"
    )]
    pub tenant_name: Option<String>,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_xero_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. The default covers invoices, credit notes, \
                       payments, contacts, items, accounts and tax rates; keep offline_access, or \
                       the connection cannot refresh its token and needs authorizing again.",
        default = "offline_access accounting.invoices accounting.payments accounting.contacts accounting.settings",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_xero_scopes() -> String {
    "offline_access accounting.invoices accounting.payments accounting.contacts accounting.settings"
        .to_string()
}

/// HTTP extractor for Xero connections. As for QuickBooks, the proxy resolves
/// the token, the base URL and the `xero-tenant-id` header from the
/// connection, so the values here only serve the extractor contract and let
/// the generic `http` agent bind a `xero_oauth` connection.
pub struct XeroOAuthExtractor;

impl HttpConnectionExtractor for XeroOAuthExtractor {
    fn integration_id(&self) -> &'static str {
        "xero_oauth"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid xero_oauth connection: missing client_id".to_string());
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// FreshBooks' accounting API, authorized through a FreshBooks app (its
/// Client ID and Secret below).
///
/// A FreshBooks login can belong to several businesses, and the accounting
/// API names the business's account in every path
/// (`/accounting/account/<account_id>/…`). After the code exchange the host
/// asks `/auth/api/v1/users/me` which businesses the login belongs to and
/// stores the account this connection uses: the one in `account_id` when the
/// user entered it, or else the only one there is. A connection without one
/// has no base URL, so its requests are refused rather than sent to no
/// account in particular.
///
/// FreshBooks issues a new refresh token with every access token and keeps
/// one alive per user and app, so the refresh token rotates, and authorizing
/// a second connection with the same login and app ends the first one's
/// authorization: a connection per business takes a FreshBooks app per
/// business.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "freshbooks_oauth",
    display_name = "FreshBooks",
    description = "Connect to the FreshBooks accounting API with OAuth 2.0 authorization",
    category = "erp",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://auth.freshbooks.com/oauth/authorize",
    oauth_token_url = "https://api.freshbooks.com/auth/oauth/token",
    oauth_default_scopes = "user:profile:read user:clients:read user:clients:write user:invoices:read user:invoices:write user:payments:read user:payments:write user:billable_items:read user:billable_items:write user:taxes:read user:taxes:write user:expenses:read user:expenses:write user:estimates:read user:estimates:write user:credit_notes:read user:credit_notes:write",
    oauth_token_auth = "basic",
    oauth_refresh_rotates = true,
    oauth_base_url = "https://api.freshbooks.com",
    oauth_base_url_path_template = "/accounting/account/{account_id}",
    oauth_reauth_on_error_codes = "invalid_grant",
    oauth_revocation_endpoint = "https://api.freshbooks.com/auth/oauth/revoke"
)]
pub struct FreshBooksOAuthParams {
    /// FreshBooks app Client ID
    #[field(
        display_name = "Client ID",
        description = "Client ID of your FreshBooks app (FreshBooks → Developer Portal → your app)",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// FreshBooks app Client Secret
    #[field(
        display_name = "Client Secret",
        description = "Client Secret of your FreshBooks app",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// The business's account this connection uses
    #[serde(default)]
    #[field(
        display_name = "Account ID",
        description = "Leave empty if your FreshBooks login belongs to one business: it is set \
                       after authorization. If it belongs to several, authorizing lists their \
                       account IDs; enter the one this connection is for and authorize again. \
                       FreshBooks keeps one authorization per login and app, so a connection \
                       for another business needs another FreshBooks app: authorizing it with \
                       this one ends this connection's authorization.",
        requires_reauthorization,
        trim
    )]
    pub account_id: Option<String>,

    /// The business's name, for display
    #[serde(default)]
    #[field(
        display_name = "Business",
        description = "Name of the FreshBooks business, set automatically after authorization",
        access = "read"
    )]
    pub business_name: Option<String>,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_freshbooks_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. Your FreshBooks app must have each of them \
                       enabled. The default covers clients, invoices, payments, items, taxes, \
                       expenses, estimates and credit notes; keep user:profile:read, which finds \
                       the business's account after authorization.",
        default = "user:profile:read user:clients:read user:clients:write user:invoices:read user:invoices:write user:payments:read user:payments:write user:billable_items:read user:billable_items:write user:taxes:read user:taxes:write user:expenses:read user:expenses:write user:estimates:read user:estimates:write user:credit_notes:read user:credit_notes:write",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_freshbooks_scopes() -> String {
    "user:profile:read user:clients:read user:clients:write user:invoices:read \
     user:invoices:write user:payments:read user:payments:write user:billable_items:read \
     user:billable_items:write user:taxes:read user:taxes:write user:expenses:read \
     user:expenses:write user:estimates:read user:estimates:write user:credit_notes:read \
     user:credit_notes:write"
        .to_string()
}

/// A FreshBooks account ID as the accounting API spells it in its paths:
/// letters and digits, as in `zDmNq`. Anything else would change the path the
/// connection's requests are kept under.
pub fn freshbooks_account_id(params: &Value) -> Option<&str> {
    params["account_id"]
        .as_str()
        .filter(|account| is_freshbooks_account_id(account))
}

/// Whether `account` is spelled as FreshBooks spells an account ID.
pub fn is_freshbooks_account_id(account: &str) -> bool {
    !account.is_empty() && account.len() <= 64 && account.chars().all(|c| c.is_ascii_alphanumeric())
}

/// HTTP extractor for FreshBooks connections. As for Xero, the proxy resolves
/// the token and the base URL (with the account) from the connection, so the
/// values here only serve the extractor contract and let the generic `http`
/// agent bind a `freshbooks_oauth` connection.
pub struct FreshBooksOAuthExtractor;

impl HttpConnectionExtractor for FreshBooksOAuthExtractor {
    fn integration_id(&self) -> &'static str {
        "freshbooks_oauth"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid freshbooks_oauth connection: missing client_id".to_string());
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// Zoho CRM, authorized through a Zoho API Console "server-based application":
/// the tenant's own (Client ID and Secret below) or a platform app.
///
/// Zoho runs its login server and its API per data centre, and the API host
/// also names the environment: `www.` for production, `developer.` for the
/// free Developer Edition, `sandbox.` for a sandbox. The user picks the data
/// centre; the environment is the one of the organisation chosen on Zoho's
/// consent screen, which the host looks up after the code exchange (a token
/// works on its own environment's host only). [`zoho_hosts`] resolves all
/// three URLs from `data_center` and `environment`; a pair it does not know
/// leaves no URLs, so nothing is authorized or sent. Zoho issues a refresh token only for
/// `access_type=offline`, does not rotate it, and keeps at most 20 per user
/// and client, dropping the oldest. Its API reads the access token after
/// `Zoho-oauthtoken`.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "zoho_crm_oauth",
    display_name = "Zoho CRM",
    description = "Connect to the Zoho CRM API with OAuth 2.0 authorization",
    category = "crm",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://accounts.zoho.com/oauth/v2/auth",
    oauth_token_url = "https://accounts.zoho.com/oauth/v2/token",
    oauth_default_scopes = "ZohoCRM.modules.ALL ZohoCRM.settings.modules.READ ZohoCRM.users.READ ZohoCRM.org.READ ZohoCRM.coql.READ",
    oauth_hosts = "zoho_hosts",
    oauth_authorize_params = "access_type=offline&prompt=consent",
    oauth_token_header_prefix = "Zoho-oauthtoken",
    oauth_reauth_on_error_codes = "invalid_code"
)]
pub struct ZohoCrmOAuthParams {
    /// Zoho API Console client ID
    #[field(
        display_name = "Client ID",
        description = "Client ID of your server-based application in the Zoho API Console",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// Zoho API Console client secret
    #[field(
        display_name = "Client Secret",
        description = "Client secret of your server-based application in the Zoho API Console",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// The Zoho data centre the account lives in
    #[serde(default = "default_zoho_data_center")]
    #[field(
        display_name = "Data Centre",
        description = "Where your Zoho account lives, as your CRM's address shows: crm.zoho.com is us, \
                       crm.zoho.eu is eu, .in is in, .com.au is au, .jp is jp, zohocloud.ca is ca, \
                       .sa is sa, .uk is uk, .com.cn is cn",
        default = "us",
        enum_values = "us,eu,in,au,jp,ca,sa,uk,cn",
        requires_reauthorization
    )]
    pub data_center: String,

    /// The environment of the organisation the token is bound to, set after the code exchange
    #[serde(default = "default_zoho_environment")]
    #[field(
        display_name = "Environment",
        description = "Set automatically after authorization, from the organisation chosen on \
                       Zoho's consent screen: production, developer (a Developer Edition) or sandbox",
        access = "read"
    )]
    pub environment: String,

    /// The organisation the token is bound to, set after the code exchange
    #[serde(default)]
    #[field(
        display_name = "Organisation ID",
        description = "The Zoho CRM organisation this connection uses, set automatically after authorization",
        access = "read"
    )]
    pub org_id: Option<String>,

    /// The organisation's name, for display
    #[serde(default)]
    #[field(
        display_name = "Organisation",
        description = "Name of the Zoho CRM organisation, set automatically after authorization",
        access = "read"
    )]
    pub org_name: Option<String>,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_zoho_crm_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. The default reads and writes records of every \
                       module and reads modules, users, the organisation and COQL queries.",
        default = "ZohoCRM.modules.ALL ZohoCRM.settings.modules.READ ZohoCRM.users.READ ZohoCRM.org.READ ZohoCRM.coql.READ",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_zoho_data_center() -> String {
    "us".to_string()
}

fn default_zoho_environment() -> String {
    "production".to_string()
}

fn default_zoho_crm_scopes() -> String {
    "ZohoCRM.modules.ALL ZohoCRM.settings.modules.READ ZohoCRM.users.READ ZohoCRM.org.READ ZohoCRM.coql.READ"
        .to_string()
}

/// Zoho's data centres: the `data_center` value, the login (accounts) server
/// and the API domain that `www.`, `developer.` or `sandbox.` go in front of.
/// Canada's login server is the odd one out.
const ZOHO_DATA_CENTERS: &[(&str, &str, &str)] = &[
    ("us", "accounts.zoho.com", "zohoapis.com"),
    ("eu", "accounts.zoho.eu", "zohoapis.eu"),
    ("in", "accounts.zoho.in", "zohoapis.in"),
    ("au", "accounts.zoho.com.au", "zohoapis.com.au"),
    ("jp", "accounts.zoho.jp", "zohoapis.jp"),
    ("ca", "accounts.zohocloud.ca", "zohoapis.ca"),
    ("sa", "accounts.zoho.sa", "zohoapis.sa"),
    ("uk", "accounts.zoho.uk", "zohoapis.uk"),
    ("cn", "accounts.zoho.com.cn", "zohoapis.com.cn"),
];

/// The OAuth endpoints and API host of a Zoho connection: the login server
/// from its `data_center` alone, so that whatever its environment, it can be
/// authorized again, and the API host from both. `None` for a data centre not
/// in the table; an empty `base_url` for an environment with no API host
/// there (China has no Developer Edition), which sends nothing.
pub fn zoho_hosts(params: &Value) -> Option<OAuthHosts> {
    let data_center = params["data_center"].as_str().unwrap_or("us");
    let (_, accounts, api) = ZOHO_DATA_CENTERS
        .iter()
        .find(|(key, _, _)| *key == data_center)?;
    let prefix = match params["environment"].as_str().unwrap_or("production") {
        "production" => Some("www"),
        "developer" if data_center != "cn" => Some("developer"),
        "sandbox" => Some("sandbox"),
        _ => None,
    };
    Some(OAuthHosts {
        auth_url: format!("https://{accounts}/oauth/v2/auth"),
        token_url: format!("https://{accounts}/oauth/v2/token"),
        base_url: prefix.map_or(String::new(), |prefix| format!("https://{prefix}.{api}")),
    })
}

/// The `data_center` whose login server is `accounts_server` (a URL such as
/// `https://accounts.zoho.eu`, as Zoho names it on the OAuth callback).
pub fn zoho_data_center_of(accounts_server: &str) -> Option<&'static str> {
    let host = accounts_server
        .trim()
        .trim_start_matches("https://")
        .trim_end_matches('/');
    ZOHO_DATA_CENTERS
        .iter()
        .find(|(_, accounts, _)| accounts.eq_ignore_ascii_case(host))
        .map(|(key, _, _)| *key)
}

/// HTTP extractor for Zoho CRM connections. The proxy resolves the token and
/// the region's API host from the connection, so the values here only serve
/// the extractor contract and let the generic `http` agent bind a
/// `zoho_crm_oauth` connection.
pub struct ZohoCrmOAuthExtractor;

impl HttpConnectionExtractor for ZohoCrmOAuthExtractor {
    fn integration_id(&self) -> &'static str {
        "zoho_crm_oauth"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid zoho_crm_oauth connection: missing client_id".to_string());
        }
        // The environment is the token's, set when it is authorized: a stale
        // one must not stop the data centre from being changed.
        if zoho_hosts(params).is_none() {
            return Err(format!(
                "Invalid zoho_crm_oauth connection: no Zoho data centre `{}`",
                params["data_center"].as_str().unwrap_or("us"),
            ));
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// eBay's Sell APIs, authorized as an eBay seller through the tenant's own
/// eBay Developer Program application (its App ID, Cert ID and RuName).
///
/// eBay takes the application's RuName (the name it gave the application's
/// redirect), not a URL, as `redirect_uri`, in the authorize URL and the code
/// exchange; the RuName's "Auth Accepted URL" in the developer portal is
/// runtara's callback. Its sandbox and production run their login and API on
/// different hosts, which [`ebay_hosts`] resolves from `environment`, each
/// with its own keyset and RuName. The token endpoint takes the client
/// credentials as HTTP Basic; an access token lasts two hours and the refresh
/// token, which does not rotate, 18 months.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "ebay_oauth",
    display_name = "eBay",
    description = "Connect to eBay's Sell APIs as a seller, with OAuth 2.0 authorization",
    category = "ecommerce",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://auth.ebay.com/oauth2/authorize",
    oauth_token_url = "https://api.ebay.com/identity/v1/oauth2/token",
    oauth_default_scopes = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.fulfillment https://api.ebay.com/oauth/api_scope/sell.finances https://api.ebay.com/oauth/api_scope/sell.account.readonly",
    oauth_token_auth = "basic",
    oauth_hosts = "ebay_hosts",
    oauth_redirect_uri_param = "ru_name",
    oauth_reauth_on_error_codes = "invalid_grant"
)]
pub struct EbayOAuthParams {
    /// eBay application's App ID (Client ID)
    #[field(
        display_name = "App ID (Client ID)",
        description = "App ID of your application's keyset for this environment, from Application \
                       Keys in the eBay Developer Program",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// eBay application's Cert ID (Client Secret)
    #[field(
        display_name = "Cert ID (Client Secret)",
        description = "Cert ID of your application's keyset for this environment",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// eBay application's RuName, sent as `redirect_uri`
    #[field(
        display_name = "RuName",
        description = "The RuName (eBay Redirect URL name) of this keyset, under User Tokens in \
                       Application Keys. Set its Auth Accepted URL to this connection's callback URL",
        requires_reauthorization
    )]
    pub ru_name: String,

    /// eBay environment: production or sandbox
    #[serde(default = "default_ebay_environment")]
    #[field(
        display_name = "Environment",
        description = "production, or sandbox for eBay's Sandbox with a Sandbox keyset and test user",
        default = "production",
        enum_values = "production,sandbox",
        requires_reauthorization
    )]
    pub environment: String,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_ebay_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. The default manages inventory, offers and \
                       orders, issues refunds (sell.finances), and reads the seller's business \
                       policies.",
        default = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.fulfillment https://api.ebay.com/oauth/api_scope/sell.finances https://api.ebay.com/oauth/api_scope/sell.account.readonly",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_ebay_environment() -> String {
    "production".to_string()
}

fn default_ebay_scopes() -> String {
    "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory \
     https://api.ebay.com/oauth/api_scope/sell.fulfillment \
     https://api.ebay.com/oauth/api_scope/sell.finances \
     https://api.ebay.com/oauth/api_scope/sell.account.readonly"
        .to_string()
}

/// The OAuth endpoints and API host of an eBay connection's `environment`;
/// `None` for one eBay does not run, which sends nothing.
pub fn ebay_hosts(params: &Value) -> Option<OAuthHosts> {
    let (auth, api) = match params["environment"].as_str().unwrap_or("production") {
        "production" => ("auth.ebay.com", "api.ebay.com"),
        "sandbox" => ("auth.sandbox.ebay.com", "api.sandbox.ebay.com"),
        _ => return None,
    };
    Some(OAuthHosts {
        auth_url: format!("https://{auth}/oauth2/authorize"),
        token_url: format!("https://{api}/identity/v1/oauth2/token"),
        base_url: format!("https://{api}"),
    })
}

/// HTTP extractor for eBay connections. The proxy resolves the token and the
/// environment's API host from the connection, so the values here only serve
/// the extractor contract and let the generic `http` agent bind an
/// `ebay_oauth` connection.
pub struct EbayOAuthExtractor;

impl HttpConnectionExtractor for EbayOAuthExtractor {
    fn integration_id(&self) -> &'static str {
        "ebay_oauth"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        if params.get("client_id").and_then(|v| v.as_str()).is_none() {
            return Err("Invalid ebay_oauth connection: missing client_id".to_string());
        }
        if ebay_hosts(params).is_none() {
            return Err(format!(
                "Invalid ebay_oauth connection: no eBay environment `{}`",
                params["environment"].as_str().unwrap_or("production"),
            ));
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// Dropbox API v2, authorized through a Dropbox scoped app: the tenant's own
/// (App key and App secret below) or a platform app.
///
/// Dropbox issues short-lived access tokens (~4 hours) and permanent refresh
/// tokens that do not rotate (`token_access_type=offline`). RPC calls go to
/// `https://api.dropboxapi.com`; binary upload and download calls use the
/// `content` named endpoint (`https://content.dropboxapi.com`).
///
/// Dropbox's confidential-client code exchange authenticates with HTTP Basic
/// (`client_id:client_secret`) and must not combine `client_secret` with PKCE,
/// so PKCE stays disabled. Token revocation (`/2/auth/token/revoke`) expects
/// `Authorization: Bearer <access_token>` with an empty body rather than a JSON
/// `{"token": ...}` body, so `oauth_revocation_endpoint` is intentionally left
/// unset.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "dropbox_oauth",
    display_name = "Dropbox",
    description = "Connect to the Dropbox API with OAuth 2.0 authorization",
    category = "storage",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "https://www.dropbox.com/oauth2/authorize",
    oauth_token_url = "https://api.dropboxapi.com/oauth2/token",
    oauth_default_scopes = "account_info.read files.metadata.read files.content.read files.content.write sharing.read sharing.write",
    oauth_token_auth = "basic",
    oauth_refresh_rotates = false,
    oauth_base_url = "https://api.dropboxapi.com",
    oauth_authorize_params = "token_access_type=offline",
    oauth_reauth_on_error_codes = "invalid_grant",
    named_endpoint(name = "content", url = "https://content.dropboxapi.com")
)]
pub struct DropboxOAuthParams {
    /// Dropbox App key (OAuth 2.0 Client ID)
    #[field(
        display_name = "App Key (Client ID)",
        description = "App key of your Dropbox scoped app (Dropbox App Console → Settings)",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// Dropbox App secret (OAuth 2.0 Client Secret)
    #[field(
        display_name = "App Secret (Client Secret)",
        description = "App secret of your Dropbox scoped app (Dropbox App Console → Settings)",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// OAuth2 scopes (space-separated)
    #[serde(default = "default_dropbox_scopes")]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes. Every scope listed here must be enabled on \
                       your Dropbox app's Permissions tab (click Submit to save). The default \
                       covers files, folders, sharing and account info.",
        default = "account_info.read files.metadata.read files.content.read files.content.write sharing.read sharing.write",
        requires_reauthorization
    )]
    pub scopes: String,
}

fn default_dropbox_scopes() -> String {
    "account_info.read files.metadata.read files.content.read files.content.write sharing.read \
     sharing.write"
        .to_string()
}

/// HTTP extractor for Dropbox connections. The proxy resolves the token, base
/// URL (`https://api.dropboxapi.com`), and the `content` named endpoint
/// (`https://content.dropboxapi.com`), so the values here only serve the
/// extractor contract and let the generic `http` agent bind a `dropbox_oauth`
/// connection.
pub struct DropboxOAuthExtractor;

impl HttpConnectionExtractor for DropboxOAuthExtractor {
    fn integration_id(&self) -> &'static str {
        "dropbox_oauth"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid dropbox_oauth connection: missing client_id".to_string());
        }

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: String::new(),
            rate_limit_config: None,
        })
    }
}

/// HTTP extractor for HubSpot connections.
///
/// Note: the `Authorization` header is NOT set here because the access token
/// must be resolved at request time via `resolve_access_token()` in the agent.
/// This extractor only sets the base URL and Content-Type.
pub struct HubSpotExtractor;

impl HttpConnectionExtractor for HubSpotExtractor {
    fn integration_id(&self) -> &'static str {
        "hubspot_private_app"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        // Validate the client exists, its own client_id or a platform app
        // (access_token/refresh_token may come later via OAuth callback)
        if params.get("client_id").and_then(|v| v.as_str()).is_none()
            && params.get("oauth_app").and_then(|v| v.as_str()).is_none()
        {
            return Err("Invalid hubspot_private_app connection: missing client_id".to_string());
        }

        let mut headers = HashMap::new();
        // Authorization header is added at execution time by resolve_access_token()
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: "https://api.hubapi.com".to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// HubSpot Connection Type (Static Access Token — Developer Projects)
// ============================================================================

/// Parameters for HubSpot developer project apps with static auth.
///
/// HubSpot developer projects with `"auth": { "type": "static" }` provide
/// a static access token managed by the platform. No OAuth2 flow needed.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "hubspot_access_token",
    display_name = "HubSpot (Access Token)",
    description = "Connect to HubSpot CRM using a static access token from a developer project app",
    category = "crm",
    auth_type = "api_key"
)]
pub struct HubSpotAccessTokenParams {
    /// HubSpot access token
    #[field(
        display_name = "Access Token",
        description = "Static access token from your HubSpot developer project app",
        placeholder = "pat-eu1-xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
        secret,
        trim
    )]
    pub access_token: String,
}

/// HTTP extractor for HubSpot access token connections
pub struct HubSpotAccessTokenExtractor;

impl HttpConnectionExtractor for HubSpotAccessTokenExtractor {
    fn integration_id(&self) -> &'static str {
        "hubspot_access_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: HubSpotAccessTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid hubspot_access_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", p.access_token),
        );
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: "https://api.hubapi.com".to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// PostgreSQL Database Connection Type (for Object Store)
// ============================================================================

/// Parameters for PostgreSQL database connection (used by Object Store agent)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "postgres",
    display_name = "PostgreSQL Database",
    description = "Connect to a PostgreSQL database for Object Store operations",
    category = "database"
)]
pub struct PostgresDatabaseParams {
    /// PostgreSQL connection string
    #[field(
        display_name = "Database URL",
        description = "PostgreSQL connection string (postgresql://user:pass@host:port/dbname)",
        placeholder = "postgresql://user:password@localhost:5432/dbname",
        secret
    )]
    pub database_url: String,
}

// ============================================================================
// S3-Compatible Storage Connection Type
// ============================================================================

/// Parameters for S3-compatible storage connection (RustFS, MinIO, AWS S3, etc.)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "s3_compatible",
    display_name = "S3-Compatible Storage",
    description = "Connect to S3-compatible object storage (RustFS, MinIO, AWS S3)",
    category = "storage"
)]
pub struct S3CompatibleParams {
    /// S3 endpoint URL
    #[field(
        display_name = "Endpoint",
        description = "S3-compatible endpoint URL (e.g., http://localhost:9000 for RustFS/MinIO)",
        placeholder = "http://localhost:9000"
    )]
    pub endpoint: String,

    /// Access key ID
    #[field(
        display_name = "Access Key ID",
        description = "S3 access key ID for authentication",
        placeholder = "minioadmin",
        trim
    )]
    pub access_key_id: String,

    /// Secret access key
    #[field(
        display_name = "Secret Access Key",
        description = "S3 secret access key for authentication",
        placeholder = "minioadmin",
        secret,
        trim
    )]
    pub secret_access_key: String,

    /// AWS region (required by S3 protocol, use 'us-east-1' for most S3-compatible stores)
    #[serde(default = "default_s3_region")]
    #[field(
        display_name = "Region",
        description = "S3 region (use 'us-east-1' for most S3-compatible stores)",
        default = "us-east-1"
    )]
    pub region: String,

    /// Whether to use path-style addressing (required for most S3-compatible stores)
    #[serde(default = "default_path_style")]
    #[field(
        display_name = "Path Style",
        description = "Use path-style addressing (required for RustFS, MinIO; disable for AWS S3)",
        default = "true"
    )]
    pub path_style: Option<bool>,
}

fn default_s3_region() -> String {
    "us-east-1".to_string()
}

fn default_path_style() -> Option<bool> {
    Some(true)
}

// ============================================================================
// Azure Blob Storage Connection Type
// ============================================================================

/// Parameters for Azure Blob Storage connection (Shared Key authentication).
///
/// Credentials are kept server-side; the runtime proxy signs every request
/// with Azure Shared Key before forwarding upstream.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "azure_blob_storage",
    display_name = "Azure Blob Storage",
    description = "Connect to Azure Blob Storage using a storage account name and access key",
    category = "storage"
)]
pub struct AzureBlobStorageParams {
    /// Storage account name (e.g. `mystorageacct`)
    #[field(
        display_name = "Account Name",
        description = "Azure storage account name",
        placeholder = "mystorageacct",
        trim
    )]
    pub account_name: String,

    /// Base64-encoded account key (primary or secondary)
    #[field(
        display_name = "Account Key",
        description = "Storage account access key (primary or secondary)",
        placeholder = "base64-encoded key",
        secret,
        trim
    )]
    pub account_key: String,

    /// DNS suffix for the blob endpoint. Defaults to `core.windows.net`.
    /// Use `core.usgovcloudapi.net` for Azure Government, `core.chinacloudapi.cn`
    /// for Azure China, or `core.cloudapi.de` for Azure Germany.
    #[serde(default)]
    #[field(
        display_name = "Endpoint Suffix",
        description = "DNS suffix for the blob endpoint (defaults to core.windows.net)",
        placeholder = "core.windows.net"
    )]
    pub endpoint_suffix: Option<String>,

    /// Full base URL override for Azurite or Azure Stack deployments
    /// (e.g. `http://127.0.0.1:10000`). When set, takes precedence over `endpoint_suffix`.
    #[serde(default)]
    #[field(
        display_name = "Endpoint Override",
        description = "Full endpoint URL for Azurite or Azure Stack (e.g. http://127.0.0.1:10000)",
        placeholder = "http://127.0.0.1:10000"
    )]
    pub endpoint_override: Option<String>,
}

// ============================================================================
// Stripe Connection Type
// ============================================================================

/// Parameters for Stripe API authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "stripe_api_key",
    display_name = "Stripe",
    description = "Connect to Stripe API for payments, invoices, and subscriptions",
    category = "payment",
    auth_type = "api_key"
)]
pub struct StripeApiKeyParams {
    /// Stripe secret API key
    #[field(
        display_name = "Secret Key",
        description = "Stripe secret API key (starts with sk_live_ or sk_test_)",
        placeholder = "sk_test_xxxxxxxxxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub secret_key: String,
}

/// HTTP extractor for Stripe connections
pub struct StripeExtractor;

impl HttpConnectionExtractor for StripeExtractor {
    fn integration_id(&self) -> &'static str {
        "stripe_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: StripeApiKeyParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid stripe_api_key connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", p.secret_key),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: "https://api.stripe.com/v1".to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Pipedrive Connection Type
// ============================================================================

/// Parameters for Pipedrive API token authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "pipedrive_api_token",
    display_name = "Pipedrive",
    description = "Connect to the Pipedrive CRM API with a personal API token",
    category = "crm",
    auth_type = "api_key"
)]
pub struct PipedriveApiTokenParams {
    /// Pipedrive personal API token
    #[field(
        display_name = "API Token",
        description = "Personal API token from Pipedrive: Settings → Personal preferences → API",
        secret,
        trim
    )]
    pub api_token: String,
}

/// HTTP extractor for Pipedrive connections. The base URL is the bare origin:
/// callers include the API version in the path (`/api/v2/...`).
pub struct PipedriveExtractor;

impl HttpConnectionExtractor for PipedriveExtractor {
    fn integration_id(&self) -> &'static str {
        "pipedrive_api_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: PipedriveApiTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid pipedrive_api_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert("x-api-token".to_string(), p.api_token);

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: "https://api.pipedrive.com".to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Shippo Connection Type
// ============================================================================

/// Shippo's API origin. A test token and a live token use the same host.
pub const SHIPPO_API_BASE_URL: &str = "https://api.goshippo.com";

/// The API version every request pins: the one the agent's generated types
/// describe. Without the header, Shippo uses the account's default version.
pub const SHIPPO_API_VERSION: &str = "2018-02-08";

/// Parameters for Shippo API token authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "shippo_api_token",
    display_name = "Shippo",
    description = "Connect to the Shippo shipping API with an API token",
    category = "ecommerce",
    auth_type = "api_key"
)]
pub struct ShippoApiTokenParams {
    /// Shippo API token
    #[field(
        display_name = "API Token",
        description = "API token from the API configuration page of the Shippo portal. A test token (starting `shippo_test_`) buys free test labels; a live token buys real ones",
        secret,
        trim
    )]
    pub api_token: String,
}

/// HTTP extractor for Shippo connections.
pub struct ShippoExtractor;

impl HttpConnectionExtractor for ShippoExtractor {
    fn integration_id(&self) -> &'static str {
        "shippo_api_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: ShippoApiTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid shippo_api_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("ShippoToken {}", p.api_token),
        );
        headers.insert(
            "SHIPPO-API-VERSION".to_string(),
            SHIPPO_API_VERSION.to_string(),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: SHIPPO_API_BASE_URL.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// BigCommerce Connection Type
// ============================================================================

/// The base URL of a store's API, from its store hash or from the API path
/// BigCommerce shows with a store-level API account
/// (`https://api.bigcommerce.com/stores/<hash>/v3/`). The hash is letters and
/// digits only, so a value cannot leave the store's path on BigCommerce's host.
pub fn bigcommerce_base_url(store_hash: &str) -> Result<String, String> {
    let raw = store_hash.trim();
    let rest = raw.strip_prefix("https://").unwrap_or(raw);
    let rest = rest.strip_prefix("api.bigcommerce.com/").unwrap_or(rest);
    let rest = rest.strip_prefix("stores/").unwrap_or(rest);
    let (hash, version) = rest.split_once('/').unwrap_or((rest, ""));
    let valid = !hash.is_empty()
        && hash.len() <= 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && matches!(version.trim_end_matches('/'), "" | "v2" | "v3");
    if !valid {
        return Err(format!(
            "Invalid BigCommerce store hash `{raw}`: use the part after /stores/ in the API path, e.g. `abc123` for https://api.bigcommerce.com/stores/abc123/v3/"
        ));
    }
    Ok(format!("https://api.bigcommerce.com/stores/{hash}"))
}

/// Parameters for a BigCommerce store-level API account
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "bigcommerce_api_token",
    display_name = "BigCommerce",
    description = "Connect to a BigCommerce store with the access token of a store-level API account",
    category = "ecommerce",
    auth_type = "api_key"
)]
pub struct BigCommerceApiTokenParams {
    /// The store's hash
    #[field(
        display_name = "Store Hash",
        description = "The part after /stores/ in the API path shown when the API account is created: `abc123` for https://api.bigcommerce.com/stores/abc123/v3/. The API path itself is accepted too",
        placeholder = "abc123"
    )]
    pub store_hash: String,

    /// Store-level API account access token
    #[field(
        display_name = "Access Token",
        description = "Access token of a store-level API account, from Settings → API → Store-level API accounts in the store's control panel. The account's OAuth scopes decide what steps can read and change",
        secret,
        trim
    )]
    pub access_token: String,
}

/// HTTP extractor for BigCommerce connections.
pub struct BigCommerceExtractor;

impl HttpConnectionExtractor for BigCommerceExtractor {
    fn integration_id(&self) -> &'static str {
        "bigcommerce_api_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: BigCommerceApiTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid bigcommerce_api_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert("X-Auth-Token".to_string(), p.access_token);

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: bigcommerce_base_url(&p.store_hash)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Magento / Adobe Commerce Connection Type
// ============================================================================

/// The base URL of a Magento store, which its REST API is under: the store's
/// own address (`https://shop.example.com`), or with the path the store lives
/// under (`https://example.com/shop`, `https://example.com/index.php` without
/// URL rewrites). A trailing `/` and an API path pasted after it
/// (`/rest/V1/…`) are dropped. Requests go to `<base>/rest/all/V1/…`, and the
/// proxy keeps them under the base.
///
/// Every store is its own host, so the host is the user's to choose. Only
/// `http(s)://host[:port][/path]` passes: no user, query, fragment, `.` or `..`
/// segment, and a path of URL-safe characters, so the value names one place
/// and nothing else. Whether plain HTTP or a private address may be reached is
/// the deployment's to allow, when the connection is saved and when a request
/// is sent.
pub fn magento_base_url(store_url: &str) -> Result<String, String> {
    store_base_url(store_url, "/rest").ok_or_else(|| {
        format!(
            "Invalid Magento store URL `{}`: use the store's address, e.g. https://shop.example.com or https://example.com/shop",
            store_url.trim()
        )
    })
}

/// The base URL of a store that is a host of its own (see
/// [`magento_base_url`]): `http(s)://host[:port][/path]`, without a trailing
/// `/` or the API path (`api_path`, and anything after it) a user may paste
/// after the store's address. None for anything else.
fn store_base_url(store_url: &str, api_path: &str) -> Option<String> {
    let raw = store_url.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    let port_ok = port.is_none_or(|port| {
        port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    let mut path = path.trim_end_matches('/').to_string();
    // An API path pasted after the store's address: `/rest`, `/rest/V1/…`.
    if let Some(at) = path.find(&format!("{api_path}/")).or_else(|| {
        path.ends_with(api_path)
            .then(|| path.len() - api_path.len())
    }) {
        path.truncate(at);
    }
    let path_ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
        && path
            .split('/')
            .skip(1)
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if !(host_ok && port_ok && path_ok) {
        return None;
    }
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port}{path}"))
}

/// Parameters for a Magento / Adobe Commerce integration's access token
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "magento_access_token",
    display_name = "Magento / Adobe Commerce",
    description = "Connect to a Magento Open Source or Adobe Commerce store with the access token of an integration",
    category = "ecommerce",
    auth_type = "api_key"
)]
pub struct MagentoAccessTokenParams {
    /// The store's address
    #[field(
        display_name = "Store URL",
        description = "The store's address, as in Stores → Configuration → General → Web → Base URLs: https://shop.example.com, or with the path the store lives under (https://example.com/shop). Steps reach its REST API under <store URL>/rest/all/V1, Magento's global scope",
        placeholder = "https://shop.example.com",
        is_url
    )]
    pub store_url: String,

    /// An integration's access token
    #[field(
        display_name = "Access Token",
        description = "The Access Token of an integration, from System → Extensions → Integrations in the store's admin (activate the integration to see it). The integration's API resources decide what steps can read and change. Magento takes it as a Bearer token only when Stores → Configuration → Services → OAuth → Consumer Settings → \"Allow OAuth Access Tokens to be used as standalone Bearer tokens\" is Yes",
        secret,
        trim
    )]
    pub access_token: String,
}

/// HTTP extractor for Magento connections.
pub struct MagentoExtractor;

impl HttpConnectionExtractor for MagentoExtractor {
    fn integration_id(&self) -> &'static str {
        "magento_access_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: MagentoAccessTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid magento_access_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", p.access_token.trim()),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: magento_base_url(&p.store_url)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// WooCommerce Connection Type
// ============================================================================

/// The base URL of a WooCommerce store, which its REST API is under: the
/// WordPress site's address (`https://shop.example.com`), or with the path
/// WordPress lives under (`https://example.com/shop`). A trailing `/` and an
/// API path pasted after it (`/wp-json/wc/v3/…`) are dropped. Requests go to
/// `<base>/wp-json/wc/v3/…`, and the proxy keeps them under the base. What
/// passes is what [`magento_base_url`] lets pass.
pub fn woocommerce_base_url(store_url: &str) -> Result<String, String> {
    store_base_url(store_url, "/wp-json").ok_or_else(|| {
        format!(
            "Invalid WooCommerce store URL `{}`: use the site's address, e.g. https://shop.example.com or https://example.com/shop",
            store_url.trim()
        )
    })
}

/// Parameters for a WooCommerce REST API key
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "woocommerce_api_key",
    display_name = "WooCommerce",
    description = "Connect to a WooCommerce store with a REST API key (consumer key and secret)",
    category = "ecommerce",
    auth_type = "api_key"
)]
pub struct WooCommerceApiKeyParams {
    /// The WordPress site's address
    #[field(
        display_name = "Store URL",
        description = "The site's address, as in WordPress → Settings → General → Site Address: https://shop.example.com, or with the path WordPress lives under (https://example.com/shop). Steps reach the WooCommerce REST API under <store URL>/wp-json/wc/v3, which needs Settings → Permalinks to be anything but Plain. Use HTTPS: WooCommerce accepts a key over HTTPS only",
        placeholder = "https://shop.example.com",
        is_url
    )]
    pub store_url: String,

    /// The REST API key's consumer key
    #[field(
        display_name = "Consumer Key",
        description = "The Consumer key (ck_…) of a REST API key, from WooCommerce → Settings → Advanced → REST API → Add key. The key's user and its permissions (Read or Read/Write) decide what steps can read and change",
        placeholder = "ck_…",
        is_required,
        trim
    )]
    pub consumer_key: String,

    /// The REST API key's consumer secret
    #[field(
        display_name = "Consumer Secret",
        description = "The Consumer secret (cs_…) WooCommerce shows once, when the key is generated",
        secret,
        trim,
        is_required
    )]
    pub consumer_secret: String,
}

/// HTTP extractor for WooCommerce connections.
pub struct WooCommerceExtractor;

impl HttpConnectionExtractor for WooCommerceExtractor {
    fn integration_id(&self) -> &'static str {
        "woocommerce_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: WooCommerceApiKeyParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid woocommerce_api_key connection parameters: {}", e))?;

        // HTTP Basic with `consumer_key:consumer_secret`, as WooCommerce reads
        // a key over HTTPS. Both are trimmed here. A sealed connection's
        // header is made by seal under the connection's policy, not here: its
        // secret is used exactly as it was sealed.
        let credentials = format!("{}:{}", p.consumer_key.trim(), p.consumer_secret.trim());
        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!(
                "Basic {}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, credentials)
            ),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: woocommerce_base_url(&p.store_url)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Shopware Connection Type
// ============================================================================

/// The base URL of a Shopware 6 store, which its Admin API is under: the
/// store's address (`https://shop.example.com`), or with the path Shopware
/// lives under (`https://example.com/shop`). A trailing `/`, an API path
/// pasted after it (`/api/…`) and the Administration's path (`/admin`, as a
/// browser shows it: `/admin#/sw/dashboard/index`) are dropped. Requests and
/// the token request go to `<base>/api/…`, and the proxy keeps them under the
/// base. What passes is what [`magento_base_url`] lets pass.
pub fn shopware_base_url(store_url: &str) -> Result<String, String> {
    let raw = store_url.trim();
    let raw = match raw.split_once('#') {
        Some((before, _)) if before.trim_end_matches('/').ends_with("/admin") => before,
        _ => raw,
    };
    store_base_url(raw, "/admin")
        .and_then(|base| store_base_url(&base, "/api"))
        .ok_or_else(|| {
            format!(
                "Invalid Shopware store URL `{}`: use the store's address, e.g. https://shop.example.com or https://example.com/shop",
                store_url.trim()
            )
        })
}

/// Parameters for a Shopware integration, which gets its access tokens with
/// the OAuth2 client-credentials grant.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "shopware_client_credentials",
    display_name = "Shopware",
    description = "Connect to a Shopware 6 store's Admin API with an integration's access key",
    category = "ecommerce",
    auth_type = "oauth2_client_credentials"
)]
pub struct ShopwareClientCredentialsParams {
    /// The store's address
    #[field(
        display_name = "Store URL",
        description = "The store's address: https://shop.example.com, or with the path Shopware lives under (https://example.com/shop). The Administration's address (…/admin) works too. Steps reach the Admin API under <store URL>/api",
        placeholder = "https://shop.example.com",
        is_url
    )]
    pub store_url: String,

    /// The integration's access key ID
    #[field(
        display_name = "Access Key ID",
        description = "The Access key ID (SWIA…) of an integration, from Settings → System → Integrations → Add integration. Its role (Administrator, or roles of the store's own) decides what steps can read and change",
        placeholder = "SWIA…",
        is_required,
        trim
    )]
    pub client_id: String,

    /// The integration's secret access key
    #[field(
        display_name = "Secret Access Key",
        description = "The integration's Secret access key, which Shopware shows once, when the integration is created",
        secret,
        is_required,
        trim
    )]
    pub client_secret: String,
}

/// HTTP extractor for Shopware connections. The Bearer token is minted and
/// injected at request time by the connection subsystem
/// (`describe_connection_auth`); this extractor only pins the store's address.
pub struct ShopwareClientCredentialsExtractor;

impl HttpConnectionExtractor for ShopwareClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "shopware_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: ShopwareClientCredentialsParams =
            serde_json::from_value(params.clone()).map_err(|e| {
                format!(
                    "Invalid shopware_client_credentials connection parameters: {}",
                    e
                )
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: shopware_base_url(&p.store_url)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// PrestaShop Connection Type
// ============================================================================

/// The base URL of a PrestaShop 9 store, which its Admin API is under: the
/// store's address (`https://shop.example.com`), or with the path PrestaShop
/// lives under (`https://example.com/shop`). A trailing `/` and an Admin API
/// path pasted after it (`/admin-api/…`) are dropped. Requests and the token
/// request go to `<base>/admin-api/…`, and the proxy keeps them under the
/// base. What passes is what [`magento_base_url`] lets pass.
pub fn prestashop_base_url(store_url: &str) -> Result<String, String> {
    store_base_url(store_url, "/admin-api").ok_or_else(|| {
        "Invalid PrestaShop store URL: use the store's address, e.g. https://shop.example.com or https://example.com/shop"
            .to_string()
    })
}

/// The scopes a PrestaShop Admin API token is requested with when the
/// connection sets none: only the operational commerce scopes the PrestaShop
/// agent uses (never credential-minting or store-admin scopes such as
/// `api_client_*`, `webservice_key_*`, `module_*`, `employee_*`, or
/// `profile_*`). The `scope` field's form default repeats it as a literal; a
/// test keeps the two equal.
pub const PRESTASHOP_DEFAULT_SCOPE: &str = "product_read product_write category_read category_write customer_read customer_write address_read address_write order_return_read order_return_write order_return_state_read order_message_read order_message_write carrier_read country_read tax_rules_group_read manufacturer_read supplier_read";

/// Parameters for a PrestaShop 9 Admin API client, which gets its access
/// tokens with the OAuth2 client-credentials grant at `<store>/admin-api/access_token`.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "prestashop_client_credentials",
    display_name = "PrestaShop",
    description = "Connect to a PrestaShop 9 store's Admin API with an OAuth2 API client",
    category = "ecommerce",
    auth_type = "oauth2_client_credentials"
)]
pub struct PrestaShopClientCredentialsParams {
    /// The store's address
    #[field(
        display_name = "Store URL",
        description = "The store's address: https://shop.example.com, or with the path PrestaShop lives under (https://example.com/shop). Steps reach the Admin API under <store URL>/admin-api",
        placeholder = "https://shop.example.com",
        is_required,
        is_url
    )]
    pub store_url: String,

    /// The API client's identifier
    #[field(
        display_name = "Client ID",
        description = "The Client ID of an API client from Advanced Parameters → Admin API → Add new API Client",
        is_required,
        trim
    )]
    pub client_id: String,

    /// The API client's secret
    #[field(
        display_name = "Client Secret",
        description = "The Client Secret of the same API client (shown once when created)",
        secret,
        is_required,
        trim
    )]
    pub client_secret: String,

    /// Space-separated scopes requested for the token
    #[serde(default = "default_prestashop_scope")]
    #[field(
        display_name = "Scope",
        description = "Space-separated scopes requested from /admin-api/access_token. PrestaShop requires scopes to be listed explicitly and rejects any scope not enabled on the API client; narrow this if your client has a smaller set of scopes",
        default = "product_read product_write category_read category_write customer_read customer_write address_read address_write order_return_read order_return_write order_return_state_read order_message_read order_message_write carrier_read country_read tax_rules_group_read manufacturer_read supplier_read",
        trim
    )]
    pub scope: String,
}

fn default_prestashop_scope() -> String {
    PRESTASHOP_DEFAULT_SCOPE.to_string()
}

/// HTTP extractor for PrestaShop client-credentials connections.
///
/// The Bearer token is minted and attached at request time by `seal`
/// (`describe_connection_auth`); this extractor validates non-secret fields
/// only and pins the store's address.
pub struct PrestaShopClientCredentialsExtractor;

impl HttpConnectionExtractor for PrestaShopClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "prestashop_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let store_url = params
            .get("store_url")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "Invalid prestashop_client_credentials connection parameters: missing store_url"
                    .to_string()
            })?;
        params
            .get("client_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                "Invalid prestashop_client_credentials connection parameters: missing client_id"
                    .to_string()
            })?;
        if let Some(scope) = params.get("scope")
            && !scope.is_null()
            && !scope.is_string()
        {
            return Err(
                "Invalid prestashop_client_credentials connection parameters: scope must be a string"
                    .to_string(),
            );
        }

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: prestashop_base_url(store_url)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Zendesk Connection Types
// ============================================================================

/// The `https://{subdomain}.zendesk.com` origin of a Zendesk account.
///
/// Accepts the bare subdomain (`acme`) or the account URL people copy from the
/// browser (`https://acme.zendesk.com/`). Whatever is left must be a single DNS
/// label, so credentialed requests can only ever go to a host under
/// zendesk.com.
pub fn zendesk_base_url(subdomain: &str) -> Result<String, String> {
    let raw = subdomain.trim().to_ascii_lowercase();
    let label = raw.strip_prefix("https://").unwrap_or(&raw);
    let label = label.trim_end_matches('/');
    let label = label.strip_suffix(".zendesk.com").unwrap_or(label);
    let valid = !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(format!(
            "Invalid Zendesk subdomain `{}`: use the part before .zendesk.com, e.g. `acme` for acme.zendesk.com",
            subdomain.trim()
        ));
    }
    Ok(format!("https://{label}.zendesk.com"))
}

/// The scopes a Zendesk token is requested with when the connection sets none.
/// The `scope` field's form default repeats it as a literal (the attribute takes
/// no constant); a test keeps the two equal.
pub const ZENDESK_DEFAULT_SCOPE: &str = "read write";

/// Parameters for Zendesk OAuth2 client-credentials authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "zendesk_client_credentials",
    display_name = "Zendesk (OAuth Client Credentials)",
    description = "Connect to the Zendesk Support API with a confidential OAuth client",
    category = "crm",
    auth_type = "oauth2_client_credentials"
)]
pub struct ZendeskClientCredentialsParams {
    /// Zendesk account subdomain
    #[field(
        display_name = "Subdomain",
        description = "Your Zendesk subdomain: 'acme' for acme.zendesk.com",
        placeholder = "acme"
    )]
    pub subdomain: String,

    /// OAuth client identifier
    #[field(
        display_name = "Client ID",
        description = "The Unique identifier of an OAuth client whose Client kind is Confidential: Admin Center → Apps and integrations → APIs → OAuth clients",
        trim
    )]
    pub client_id: String,

    /// OAuth client secret
    #[field(
        display_name = "Client Secret",
        description = "The Secret of the same OAuth client",
        secret,
        trim
    )]
    pub client_secret: String,

    /// Space-separated scopes requested for the token
    #[serde(default = "default_zendesk_scope")]
    #[field(
        display_name = "Scope",
        description = "Space-separated scopes, within the OAuth client's allowed scopes if it restricts them. Groups, ticket fields and search need the broad 'read' (and 'write' to change data)",
        default = "read write"
    )]
    pub scope: String,
}

fn default_zendesk_scope() -> String {
    ZENDESK_DEFAULT_SCOPE.to_string()
}

/// HTTP extractor for Zendesk client-credentials connections. The Bearer
/// token is minted and injected at request time by the connection subsystem
/// (`describe_connection_auth`); this extractor only pins the account's host.
pub struct ZendeskClientCredentialsExtractor;

impl HttpConnectionExtractor for ZendeskClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "zendesk_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: ZendeskClientCredentialsParams =
            serde_json::from_value(params.clone()).map_err(|e| {
                format!(
                    "Invalid zendesk_client_credentials connection parameters: {}",
                    e
                )
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: zendesk_base_url(&p.subdomain)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Jira Connection Types
// ============================================================================

/// The origin of a Jira Cloud site's REST API.
///
/// A token without scopes is sent to the site itself. `site` is its bare name
/// (`acme`) or any URL people copy from the browser
/// (`https://acme.atlassian.net/jira/your-work`), whose path is ignored; what is
/// left must be a single DNS label, so credentialed requests can only ever go to
/// a host under atlassian.net.
///
/// A token with scopes only works through Atlassian's API gateway, which names
/// the site by its Cloud ID, so a `cloud_id` wins over `site`. The ID is part of
/// the path and may be more than a UUID (older sites add a suffix): only
/// letters, digits and hyphens pass, so it cannot leave the gateway's Jira path.
pub fn jira_base_url(site: &str, cloud_id: Option<&str>) -> Result<String, String> {
    if let Some(id) = cloud_id.map(str::trim).filter(|id| !id.is_empty()) {
        let id = id.to_ascii_lowercase();
        let valid = id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid {
            return Err(format!(
                "Invalid Jira Cloud ID `{id}`: use the cloudId from https://<site>.atlassian.net/_edge/tenant_info"
            ));
        }
        return Ok(format!("https://api.atlassian.com/ex/jira/{id}"));
    }

    let raw = site.trim().to_ascii_lowercase();
    let host = raw.strip_prefix("https://").unwrap_or(&raw);
    let host = host.split('/').next().unwrap_or(host);
    let label = host.strip_suffix(".atlassian.net").unwrap_or(host);
    let valid = !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(format!(
            "Invalid Jira site `{}`: use the part before .atlassian.net, e.g. `acme` for acme.atlassian.net",
            site.trim()
        ));
    }
    Ok(format!("https://{label}.atlassian.net"))
}

/// The `Authorization` value of a Jira API token: HTTP Basic with
/// `email:api_token`. Both are trimmed here. A sealed connection's header is
/// made by seal under the connection's policy, not here: its token is used
/// exactly as it was sealed.
pub fn jira_basic_auth(email: &str, api_token: &str) -> String {
    let credentials = format!("{}:{}", email.trim(), api_token.trim());
    format!(
        "Basic {}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, credentials)
    )
}

/// Parameters for Jira Cloud API token authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "jira_api_token",
    display_name = "Jira (API Token)",
    description = "Connect to Jira Cloud with an Atlassian account's email and API token",
    category = "api",
    auth_type = "api_key"
)]
pub struct JiraApiTokenParams {
    /// Jira site name
    #[field(
        display_name = "Site",
        description = "Your Jira site: 'acme' for acme.atlassian.net",
        placeholder = "acme",
        is_required
    )]
    pub site: String,

    /// Email of the Atlassian account the token belongs to
    #[field(
        display_name = "Email",
        description = "Email of the Atlassian account that created the token. Steps act with that account's Jira permissions",
        placeholder = "user@example.com",
        is_required,
        trim
    )]
    pub email: String,

    /// Atlassian API token
    #[field(
        display_name = "API Token",
        description = "API token from id.atlassian.com/manage-profile/security/api-tokens. Tokens last at most a year; replace it here before it expires",
        secret,
        trim,
        is_required
    )]
    pub api_token: String,

    /// Cloud ID of the site, for a token with scopes
    #[serde(default)]
    #[field(
        display_name = "Cloud ID",
        description = "Only for a token with scopes, which works through Atlassian's API gateway instead of the site: the cloudId from https://<site>.atlassian.net/_edge/tenant_info"
    )]
    pub cloud_id: Option<String>,
}

/// HTTP extractor for Jira API token connections. Jira takes HTTP Basic auth
/// with `email:api_token`.
pub struct JiraExtractor;

impl HttpConnectionExtractor for JiraExtractor {
    fn integration_id(&self) -> &'static str {
        "jira_api_token"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: JiraApiTokenParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid jira_api_token connection parameters: {}", e))?;

        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            jira_basic_auth(&p.email, &p.api_token),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: jira_base_url(&p.site, p.cloud_id.as_deref())?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// UPS Connection Types
// ============================================================================

/// The `environment` a UPS or PayPal connection names: `production` when the
/// parameter is missing or null, as both the token request and the extractor
/// read it; an error for any other value that is not a string.
pub fn connection_environment(params: &Value) -> Result<&str, String> {
    match params.get("environment") {
        None | Some(Value::Null) => Ok("production"),
        Some(Value::String(environment)) => Ok(environment),
        Some(other) => Err(format!(
            "Invalid environment `{other}`: use `production` or `sandbox`"
        )),
    }
}

/// `params` with a null `environment` left out, so that it takes its default
/// as a missing one does.
fn without_null_environment(params: &Value) -> Value {
    let mut params = params.clone();
    if let Some(fields) = params.as_object_mut()
        && fields.get("environment").is_some_and(Value::is_null)
    {
        fields.remove("environment");
    }
    params
}

/// The UPS API origin for an environment: `production`, or `sandbox` (UPS's
/// Customer Integration Environment, which takes the same credentials and
/// returns test data). Anything else is an error, so credentialed requests can
/// only ever go to one of the two UPS hosts.
pub fn ups_base_url(environment: &str) -> Result<&'static str, String> {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" => Ok("https://onlinetools.ups.com"),
        "sandbox" => Ok("https://wwwcie.ups.com"),
        _ => Err(format!(
            "Invalid UPS environment `{}`: use `production` or `sandbox`",
            environment.trim()
        )),
    }
}

/// Parameters for UPS OAuth2 client-credentials authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "ups_client_credentials",
    display_name = "UPS (OAuth Client Credentials)",
    description = "Connect to the UPS APIs with the Client ID and Secret of an app on the UPS Developer Portal",
    category = "ecommerce",
    auth_type = "oauth2_client_credentials"
)]
pub struct UpsClientCredentialsParams {
    /// UPS environment
    #[serde(default = "default_ups_environment")]
    #[field(
        display_name = "Environment",
        description = "production, or sandbox for UPS's test environment (the same app credentials work in both)",
        default = "production",
        enum_values = "production,sandbox"
    )]
    pub environment: String,

    /// OAuth client identifier
    #[field(
        display_name = "Client ID",
        description = "The Client ID of your app: developer.ups.com → Apps → your app",
        trim
    )]
    pub client_id: String,

    /// OAuth client secret
    #[field(
        display_name = "Client Secret",
        description = "The Client Secret of the same app",
        secret,
        trim
    )]
    pub client_secret: String,
}

fn default_ups_environment() -> String {
    "production".to_string()
}

/// HTTP extractor for UPS client-credentials connections. The Bearer token
/// and UPS's per-request transaction headers are added at request time by the
/// connection subsystem (`describe_connection_auth`); this extractor only pins
/// the environment's host.
pub struct UpsClientCredentialsExtractor;

impl HttpConnectionExtractor for UpsClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "ups_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: UpsClientCredentialsParams =
            serde_json::from_value(without_null_environment(params)).map_err(|e| {
                format!(
                    "Invalid ups_client_credentials connection parameters: {}",
                    e
                )
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: ups_base_url(&p.environment)?.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// PayPal Connection Type
// ============================================================================

/// The PayPal REST API origin for an environment: `production`, or `sandbox`
/// (PayPal's test environment, with its own app credentials and test
/// accounts). Anything else is an error, so credentialed requests can only ever
/// go to one of the two PayPal hosts.
pub fn paypal_base_url(environment: &str) -> Result<&'static str, String> {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" => Ok("https://api-m.paypal.com"),
        "sandbox" => Ok("https://api-m.sandbox.paypal.com"),
        _ => Err(format!(
            "Invalid PayPal environment `{}`: use `production` or `sandbox`",
            environment.trim()
        )),
    }
}

/// PayPal, authorized as the merchant's own REST app: OAuth2 client
/// credentials, minted at the environment's `/v1/oauth2/token` with the app's
/// Client ID and Secret as HTTP Basic. A token lasts about nine hours.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "paypal_client_credentials",
    display_name = "PayPal",
    description = "Connect to the PayPal REST APIs with the Client ID and Secret of a REST app on developer.paypal.com",
    category = "payment",
    auth_type = "oauth2_client_credentials"
)]
pub struct PaypalClientCredentialsParams {
    /// PayPal environment
    #[serde(default = "default_paypal_environment")]
    #[field(
        display_name = "Environment",
        description = "production, or sandbox for PayPal's test environment (each has its own app credentials)",
        default = "production",
        enum_values = "production,sandbox"
    )]
    pub environment: String,

    /// OAuth client identifier
    #[field(
        display_name = "Client ID",
        description = "The Client ID of your REST app: developer.paypal.com → Apps & Credentials → your app, in the same environment",
        trim
    )]
    pub client_id: String,

    /// OAuth client secret
    #[field(
        display_name = "Secret",
        description = "The Secret of the same app",
        secret,
        trim
    )]
    pub client_secret: String,
}

fn default_paypal_environment() -> String {
    "production".to_string()
}

/// HTTP extractor for PayPal connections. The Bearer token is added at
/// request time by the connection subsystem (`describe_connection_auth`); this
/// extractor only pins the environment's host.
pub struct PaypalClientCredentialsExtractor;

impl HttpConnectionExtractor for PaypalClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "paypal_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: PaypalClientCredentialsParams =
            serde_json::from_value(without_null_environment(params)).map_err(|e| {
                format!("Invalid paypal_client_credentials connection parameters: {e}")
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: paypal_base_url(&p.environment)?.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Braintree Connection Type
// ============================================================================

/// The Braintree GraphQL API origin for an environment: `production`, or
/// `sandbox` (Braintree's test environment, with its own account and keys).
/// Anything else is an error, so credentialed requests can only ever go to
/// one of the two Braintree hosts.
pub fn braintree_base_url(environment: &str) -> Result<&'static str, String> {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" => Ok("https://payments.braintree-api.com"),
        "sandbox" => Ok("https://payments.sandbox.braintree-api.com"),
        _ => Err(format!(
            "Invalid Braintree environment `{}`: use `production` or `sandbox`",
            environment.trim()
        )),
    }
}

/// Braintree, authorized with an API key pair of a Control Panel user: the
/// public key and private key as HTTP Basic on every request.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "braintree_api_keys",
    display_name = "Braintree",
    description = "Connect to Braintree's GraphQL API with an API key pair (public and private key) from the Braintree Control Panel",
    category = "payment",
    auth_type = "api_key"
)]
pub struct BraintreeApiKeysParams {
    /// Braintree environment
    #[serde(default = "default_braintree_environment")]
    #[field(
        display_name = "Environment",
        description = "production, or sandbox for Braintree's test environment (each has its own account and keys)",
        default = "production",
        enum_values = "production,sandbox"
    )]
    pub environment: String,

    /// The API key pair's public key
    #[field(
        display_name = "Public Key",
        description = "The Public Key of an API key pair: Braintree Control Panel → gear icon → API → API Keys, in the same environment",
        is_required,
        trim
    )]
    pub public_key: String,

    /// The API key pair's private key
    #[field(
        display_name = "Private Key",
        description = "The Private Key of the same pair: select View in its Private Key column",
        secret,
        is_required,
        trim
    )]
    pub private_key: String,
}

fn default_braintree_environment() -> String {
    "production".to_string()
}

/// HTTP extractor for Braintree connections.
pub struct BraintreeExtractor;

impl HttpConnectionExtractor for BraintreeExtractor {
    fn integration_id(&self) -> &'static str {
        "braintree_api_keys"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: BraintreeApiKeysParams = serde_json::from_value(without_null_environment(params))
            .map_err(|e| format!("Invalid braintree_api_keys connection parameters: {e}"))?;

        // HTTP Basic with `public_key:private_key`. Both are trimmed, as a
        // pasted value often ends in a newline.
        let credentials = format!("{}:{}", p.public_key.trim(), p.private_key.trim());
        let mut headers = HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!(
                "Basic {}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, credentials)
            ),
        );

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: braintree_base_url(&p.environment)?.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Twilio Connection Type
// ============================================================================

/// Validates a Twilio Account SID (`AC` followed by 32 hex digits) and returns
/// the trimmed SID. Accepting only this shape keeps the account segment safe
/// inside `https://api.twilio.com/2010-04-01/Accounts/{account_sid}`.
pub fn twilio_account_sid(raw: &str) -> Result<&str, String> {
    let sid = raw.trim();
    let valid =
        sid.len() == 34 && sid.starts_with("AC") && sid[2..].bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(
            "Invalid Twilio Account SID: expected `AC` followed by 32 hex characters".to_string(),
        );
    }
    Ok(sid)
}

/// The account-scoped Twilio REST API v2010 base URL (`api.twilio.com`).
pub fn twilio_base_url(account_sid: &str) -> Result<String, String> {
    let sid = twilio_account_sid(account_sid)?;
    Ok(format!("https://api.twilio.com/2010-04-01/Accounts/{sid}"))
}

/// The HTTP Basic username for Twilio requests: `api_key_sid` (`SK` + 32 hex
/// digits) when set, otherwise `account_sid` (`AC` + 32 hex digits).
pub fn twilio_basic_username<'a>(
    account_sid: &'a str,
    api_key_sid: Option<&'a str>,
) -> Result<&'a str, String> {
    let account = twilio_account_sid(account_sid)?;
    match api_key_sid.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(account),
        Some(key) => {
            let valid = key.len() == 34
                && key.starts_with("SK")
                && key[2..].bytes().all(|b| b.is_ascii_hexdigit());
            if !valid {
                return Err(
                    "Invalid Twilio API Key SID: expected `SK` followed by 32 hex characters"
                        .to_string(),
                );
            }
            Ok(key)
        }
    }
}

/// Twilio credentials: Account SID + Auth Token, or Account SID + API Key SID
/// and Secret, sent as HTTP Basic auth across `api.twilio.com`,
/// `lookups.twilio.com`, and `verify.twilio.com`.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "twilio_credentials",
    named_endpoint(name = "lookups", url = "https://lookups.twilio.com"),
    named_endpoint(name = "verify", url = "https://verify.twilio.com"),
    display_name = "Twilio",
    description = "Connect to Twilio (SMS, WhatsApp, Voice, Lookup, Verify) using Account SID and Auth Token, or an API Key SID and Secret",
    category = "messaging",
    auth_type = "api_key"
)]
pub struct TwilioCredentialsParams {
    /// Twilio Account SID (AC...)
    #[field(
        display_name = "Account SID",
        description = "Twilio Account SID (AC followed by 32 hex characters) from Twilio Console → Account Info. Also accepts a Test Account SID for zero-cost write testing.",
        placeholder = "ACxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        is_required,
        trim
    )]
    pub account_sid: String,

    /// Optional API Key SID (SK...) when authenticating with a scoped API key
    #[serde(default)]
    #[field(
        display_name = "API Key SID (Optional)",
        description = "Optional API Key SID (SK followed by 32 hex characters) when using a scoped API Key instead of the primary Auth Token. Leave blank to authenticate with Account SID + Auth Token.",
        placeholder = "SKxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        trim
    )]
    pub api_key_sid: Option<String>,

    /// Auth Token or API Key Secret
    #[field(
        display_name = "Auth Token / API Key Secret",
        description = "Primary Auth Token (when API Key SID is blank) or the API Key Secret paired with API Key SID.",
        secret,
        is_required,
        trim
    )]
    pub auth_token: String,
}

/// HTTP extractor for Twilio connections.
///
/// Authentication is attached by `seal` (`twilio_secrets`), never read here,
/// so a real saved connection whose `auth_token` is stored sealed still
/// extracts its account-scoped base URL cleanly.
pub struct TwilioExtractor;

impl HttpConnectionExtractor for TwilioExtractor {
    fn integration_id(&self) -> &'static str {
        "twilio_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let account_sid = params
            .get("account_sid")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "Invalid twilio_credentials connection parameters: missing account_sid".to_string()
            })?;
        let api_key_sid = match params.get("api_key_sid") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.as_str()),
            Some(_) => {
                return Err(
                    "Invalid twilio_credentials connection parameters: api_key_sid must be a string"
                        .to_string(),
                );
            }
        };
        twilio_basic_username(account_sid, api_key_sid)?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: twilio_base_url(account_sid)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// SendGrid Connection Type
// ============================================================================

/// Reads the optional `region` parameter of a SendGrid connection: `global`
/// when absent, null, or blank; an error for any non-string value.
pub fn sendgrid_region(params: &Value) -> Result<&str, String> {
    match params.get("region") {
        None | Some(Value::Null) => Ok("global"),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Ok("global")
            } else {
                Ok(trimmed)
            }
        }
        Some(_) => Err("Invalid SendGrid region: must be a string (`global` or `eu`)".to_string()),
    }
}

/// The SendGrid v3 Web API origin for a data residency region: `global`
/// (`https://api.sendgrid.com`) or `eu` (`https://api.eu.sendgrid.com`).
/// Anything else is rejected so credentials can only ever go to SendGrid's
/// hosts.
pub fn sendgrid_base_url(region: &str) -> Result<&'static str, String> {
    match region.trim().to_ascii_lowercase().as_str() {
        "global" => Ok("https://api.sendgrid.com"),
        "eu" => Ok("https://api.eu.sendgrid.com"),
        _ => Err("Invalid SendGrid region: use `global` or `eu`".to_string()),
    }
}

/// Twilio SendGrid v3 API credentials: an API key (`SG.…`) attached by `seal`
/// as `Authorization: Bearer <api_key>`, pinned to `api.sendgrid.com` (global)
/// or `api.eu.sendgrid.com` (EU data residency).
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "sendgrid_api_key",
    display_name = "SendGrid",
    description = "Connect to Twilio SendGrid v3 API for transactional email, dynamic templates, suppressions, and marketing contacts/lists",
    category = "email",
    auth_type = "api_key"
)]
pub struct SendGridApiKeyParams {
    /// SendGrid API key (starts with SG.)
    #[field(
        display_name = "API Key",
        description = "SendGrid API key (starts with SG.) from SendGrid Dashboard → Settings → API Keys",
        placeholder = "SG.your-api-key",
        secret,
        is_required,
        trim
    )]
    pub api_key: String,

    /// SendGrid data residency region
    #[serde(default = "default_sendgrid_region")]
    #[field(
        display_name = "Region",
        description = "SendGrid data residency region: global (api.sendgrid.com, default) or eu (api.eu.sendgrid.com)",
        default = "global",
        enum_values = "global,eu"
    )]
    pub region: String,

    /// Optional default verified sender email address
    #[serde(default)]
    #[field(
        display_name = "Default From Email",
        description = "Optional verified sender email address used by Send Email / Send Template Email when a step does not pass From",
        placeholder = "noreply@example.com",
        trim
    )]
    pub default_from: Option<String>,

    /// Optional default sender display name
    #[serde(default)]
    #[field(
        display_name = "Default From Name",
        description = "Optional sender display name paired with Default From Email",
        placeholder = "Acme Support",
        trim
    )]
    pub default_from_name: Option<String>,
}

fn default_sendgrid_region() -> String {
    "global".to_string()
}

/// HTTP extractor for SendGrid connections.
///
/// Authentication is attached by `seal`, never read here, so a real saved
/// connection whose `api_key` is stored sealed extracts its pinned regional
/// base URL cleanly.
pub struct SendGridExtractor;

impl HttpConnectionExtractor for SendGridExtractor {
    fn integration_id(&self) -> &'static str {
        "sendgrid_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let region = sendgrid_region(params)?;
        let base_url = sendgrid_base_url(region)?;
        for optional_field in ["default_from", "default_from_name"] {
            if let Some(value) = params.get(optional_field)
                && !value.is_null()
                && !value.is_string()
            {
                return Err(format!(
                    "Invalid sendgrid_api_key connection parameters: `{optional_field}` must be a string"
                ));
            }
        }

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: base_url.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Freshdesk Connection Type
// ============================================================================

/// The `https://{subdomain}.freshdesk.com` origin of a Freshdesk helpdesk.
///
/// Accepts the bare subdomain (`acme`), the host (`acme.freshdesk.com`), or a
/// Freshdesk browser URL (`https://acme.freshdesk.com/a/tickets`). Whatever is
/// left must be a single DNS label, so credentialed requests can only ever go
/// to a host under `freshdesk.com`. Freshworks portal domains
/// (`*.myfreshworks.com`) are rejected explicitly because Freshdesk API v2
/// only routes on `*.freshdesk.com`.
pub fn freshdesk_base_url(subdomain: &str) -> Result<String, String> {
    let raw = subdomain.trim().to_ascii_lowercase();
    let without_scheme = raw.strip_prefix("https://").unwrap_or(&raw);
    if without_scheme.contains("://")
        || without_scheme.contains('@')
        || without_scheme.contains(':')
        || without_scheme.contains('?')
        || without_scheme.contains('#')
    {
        return Err(
            "Invalid Freshdesk subdomain: use the part before .freshdesk.com, e.g. `acme` for acme.freshdesk.com"
                .to_string(),
        );
    }
    let trimmed = without_scheme.trim_end_matches('/');
    let (host, has_path) = match trimmed.split_once('/') {
        Some((host, _)) => (host, true),
        None => (trimmed, false),
    };
    if host.ends_with(".myfreshworks.com") || host == "myfreshworks.com" {
        return Err(
            "Invalid Freshdesk subdomain: use your Freshdesk helpdesk subdomain (e.g. `acme` for acme.freshdesk.com), not a myfreshworks.com domain"
                .to_string(),
        );
    }
    if has_path && !host.ends_with(".freshdesk.com") {
        return Err(
            "Invalid Freshdesk subdomain: use the part before .freshdesk.com, e.g. `acme` for acme.freshdesk.com"
                .to_string(),
        );
    }
    let label = host.strip_suffix(".freshdesk.com").unwrap_or(host);
    let valid = !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(
            "Invalid Freshdesk subdomain: use the part before .freshdesk.com, e.g. `acme` for acme.freshdesk.com"
                .to_string(),
        );
    }
    Ok(format!("https://{label}.freshdesk.com"))
}

/// Parameters for Freshdesk API v2 key authentication.
///
/// Freshdesk authenticates API v2 requests with HTTP Basic where the agent API
/// key is the username and `X` is a fixed dummy password.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "freshdesk_api_key",
    display_name = "Freshdesk",
    description = "Connect to the Freshdesk API v2 for tickets, conversations, contacts, companies, and groups",
    category = "crm",
    auth_type = "api_key"
)]
pub struct FreshdeskApiKeyParams {
    /// Freshdesk helpdesk subdomain
    #[field(
        display_name = "Subdomain",
        description = "Your Freshdesk helpdesk subdomain: 'acme' for acme.freshdesk.com (not myfreshworks.com)",
        placeholder = "acme",
        is_required,
        trim
    )]
    pub subdomain: String,

    /// Freshdesk agent API key
    #[field(
        display_name = "API Key",
        description = "Agent API key from Freshdesk Profile Settings → View API Key. For least-privilege production setups, use a non-Admin agent API key.",
        placeholder = "your-freshdesk-api-key",
        secret,
        is_required,
        trim
    )]
    pub api_key: String,
}

/// HTTP extractor for Freshdesk connections.
///
/// Authentication is attached by `seal`, never read here, so a real saved
/// connection whose `api_key` is stored sealed extracts its pinned helpdesk
/// origin cleanly.
pub struct FreshdeskExtractor;

impl HttpConnectionExtractor for FreshdeskExtractor {
    fn integration_id(&self) -> &'static str {
        "freshdesk_api_key"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let subdomain = params
            .get("subdomain")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "Invalid freshdesk_api_key connection parameters: missing subdomain".to_string()
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: freshdesk_base_url(subdomain)?,
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Zapier Connection Type
// ============================================================================

/// Zapier public API origin (`https://api.zapier.com`).
pub const ZAPIER_BASE_URL: &str = "https://api.zapier.com";

/// Zapier OAuth2 token endpoint (`https://zapier.com/oauth/token`).
pub const ZAPIER_TOKEN_URL: &str = "https://zapier.com/oauth/token";

/// Parameters for Zapier OAuth2 client-credentials authentication (SDK credentials).
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "zapier_client_credentials",
    display_name = "Zapier (OAuth Client Credentials)",
    description = "Connect to the Zapier public APIs (Tables, Stored Actions, Trigger Inboxes) using SDK OAuth client credentials",
    category = "api",
    auth_type = "oauth2_client_credentials"
)]
pub struct ZapierClientCredentialsParams {
    /// OAuth client identifier
    #[field(
        display_name = "Client ID",
        description = "Client ID from Zapier SDK credentials (zapier.com/app/assets/connections/sdk-credentials or `npx @zapier/zapier-sdk-cli create-client-credentials`)",
        is_required,
        trim
    )]
    pub client_id: String,

    /// OAuth client secret
    #[field(
        display_name = "Client Secret",
        description = "Client Secret paired with the Client ID (shown once at creation)",
        secret,
        is_required,
        trim
    )]
    pub client_secret: String,
}

/// HTTP extractor for Zapier client-credentials connections.
///
/// The Bearer token is minted and attached at request time by `seal`
/// (`describe_connection_auth`); this extractor validates non-secret fields
/// only and pins the Zapier API origin.
pub struct ZapierClientCredentialsExtractor;

impl HttpConnectionExtractor for ZapierClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "zapier_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        params
            .get("client_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                "Invalid zapier_client_credentials connection parameters: missing client_id"
                    .to_string()
            })?;

        Ok(HttpConnectionConfig {
            headers: HashMap::new(),
            query_parameters: HashMap::new(),
            url_prefix: ZAPIER_BASE_URL.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// MCP (Model Context Protocol) Connection Type
// ============================================================================

/// Parameters for connecting to an external MCP (Model Context Protocol) server.
///
/// The connection is used by the `runtara-agent-mcp` WASM agent (see
/// `crates/agents/runtara-agent-mcp`). Each AI Agent step that wants to call
/// an MCP server gets one labeled edge `mcp.<toolset>` to an Agent step
/// pointing at the `mcp` agent, parameterized with this connection.
///
/// Auth is configured via `auth_mode`:
///   - `none`   — no Authorization header is injected.
///   - `bearer` — `Authorization: Bearer <bearer_token>` is injected by the proxy.
///   - `api_key` — `<api_key_header>: <api_key_value>` is injected by the proxy.
///
/// `tool_hints` is a free-form map of `tool_name → extra description text` that
/// the search ranker treats as additional documentation per tool. Use it to
/// nudge the LLM toward (or away from) specific tools without renaming them.
///
/// `tool_scope`, when non-empty, restricts the agent to that allowlist of
/// tool names. The agent-side enforces this on both search and invoke.
///
/// OAuth2 is intentionally NOT supported in v1 — extend `auth_mode` later.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "mcp",
    display_name = "MCP Server",
    description = "Connect to an external MCP (Model Context Protocol) server for dynamic tool discovery and invocation from AI Agent steps.",
    category = "api",
    auth_type = "api_key"
)]
pub struct McpConnectionParams {
    /// Streamable-HTTP endpoint URL of the MCP server.
    #[field(
        display_name = "Server URL",
        description = "Streamable-HTTP endpoint URL of the MCP server (e.g. https://mcp.example.com/jsonrpc).",
        placeholder = "https://mcp.example.com/jsonrpc"
    )]
    pub url: String,

    /// Authentication mode: `none`, `bearer`, or `api_key`.
    #[serde(default = "default_mcp_auth_mode")]
    #[field(
        display_name = "Auth Mode",
        description = "Authentication mode: none, bearer, or api_key.",
        default = "none",
        enum_values = "none,bearer,api_key"
    )]
    pub auth_mode: String,

    /// Bearer token (only used when auth_mode = "bearer").
    #[serde(default)]
    #[field(
        display_name = "Bearer Token",
        description = "Bearer token (when auth_mode = \"bearer\").",
        secret, trim,
        clearable,
        visible = mcp_auth_is_bearer,
        required = mcp_auth_is_bearer
    )]
    pub bearer_token: Option<String>,

    /// API key header name (only used when auth_mode = "api_key"). Defaults to X-API-Key.
    #[serde(default)]
    #[field(
        display_name = "API Key Header",
        description = "Header name for the API key (when auth_mode = \"api_key\"). Defaults to X-API-Key.",
        placeholder = "X-API-Key",
        visible = mcp_auth_is_api_key
    )]
    pub api_key_header: Option<String>,

    /// API key value (only used when auth_mode = "api_key").
    #[serde(default)]
    #[field(
        display_name = "API Key",
        description = "API key value (when auth_mode = \"api_key\").",
        secret, trim,
        clearable,
        visible = mcp_auth_is_api_key,
        required = mcp_auth_is_api_key
    )]
    pub api_key_value: Option<String>,

    /// Extra static headers to forward on every request.
    #[serde(default)]
    #[field(
        display_name = "Extra Headers",
        description = "Extra static headers to forward on every request (header_name → value).",
        section = "advanced",
        section_label = "Advanced settings",
        section_description = "Optional request and discovery customization.",
        section_order = 200,
        section_advanced = true
    )]
    pub extra_headers: HashMap<String, String>,

    /// Optional per-tool hint strings to bias the tool_search ranker.
    #[serde(default)]
    #[field(
        display_name = "Tool Hints",
        description = "Optional per-tool hint strings (tool_name → extra description) used by the search ranker.",
        section = "advanced"
    )]
    pub tool_hints: HashMap<String, String>,

    /// Optional allowlist of tool names — empty allows everything.
    #[serde(default)]
    #[field(
        display_name = "Tool Scope",
        description = "Optional allowlist of tool names. Empty = allow all tools advertised by the MCP server."
    )]
    pub tool_scope: Vec<String>,
}

fn mcp_auth_is_bearer() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::field_equals("auth_mode", "bearer")
}

fn mcp_auth_is_api_key() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::field_equals("auth_mode", "api_key")
}

fn default_mcp_auth_mode() -> String {
    "none".to_string()
}

/// HTTP extractor for MCP connections. The agent embeds the auth choice in
/// the parameters JSON; the proxy reads `auth_mode` + matching fields at
/// request time and injects the right `Authorization` / api-key header.
pub struct McpExtractor;

impl HttpConnectionExtractor for McpExtractor {
    fn integration_id(&self) -> &'static str {
        "mcp"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: McpConnectionParams = serde_json::from_value(params.clone())
            .map_err(|e| format!("Invalid mcp connection parameters: {}", e))?;

        let url = p.url.trim();
        if url.is_empty() {
            return Err("MCP connection: `url` is required".to_string());
        }
        // Allow http(s) for local dev / loopback; the proxy is server-side so
        // there's no risk of leaking the request out of the cluster.
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!(
                "MCP connection: `url` must start with http:// or https://, got `{}`",
                url
            ));
        }

        let mut headers = HashMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        for (k, v) in &p.extra_headers {
            headers.insert(k.clone(), v.clone());
        }

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: url.to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Generic HTTP OAuth2 (Client Credentials) Connection Type
// ============================================================================

/// Generic OAuth2 client-credentials (machine-to-machine) connection.
///
/// Bring-your-own endpoints: the token is minted server-side from the
/// user-supplied `token_url` (cached + single-flighted) and injected as a
/// Bearer header; the proxy pins all credentialed egress to `base_url`. The
/// hardened egress client (no redirects, DNS-guarded) makes the mint call.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "http_oauth2_client_credentials",
    display_name = "HTTP OAuth2 (Client Credentials)",
    description = "Authenticate HTTP requests with an OAuth2 client-credentials (M2M) token minted from your own token endpoint",
    category = "http",
    auth_type = "oauth2_client_credentials"
)]
pub struct HttpOAuth2ClientCredentialsParams {
    /// OAuth2 token endpoint the mint request is POSTed to
    #[field(
        display_name = "Token URL",
        description = "OAuth2 token endpoint (must be https)",
        placeholder = "https://auth.example.com/oauth/token",
        is_url,
        is_required
    )]
    pub token_url: String,

    /// OAuth2 client id
    #[field(display_name = "Client ID", description = "OAuth2 client id", trim)]
    pub client_id: String,

    /// OAuth2 client secret
    #[field(
        display_name = "Client Secret",
        description = "OAuth2 client secret",
        secret,
        trim
    )]
    pub client_secret: String,

    /// Space-separated OAuth2 scopes (optional)
    #[serde(default)]
    #[field(
        display_name = "Scope",
        description = "Space-separated OAuth2 scopes (optional)"
    )]
    pub scope: Option<String>,

    /// API base URL — the proxy pins every credentialed request to this host
    #[serde(default)]
    #[field(
        display_name = "Base URL",
        description = "API base URL — all requests using this connection are pinned to it (must be https)",
        placeholder = "https://api.example.com",
        is_url,
        is_required
    )]
    pub base_url: Option<String>,

    /// How client credentials reach the token endpoint
    #[serde(default = "default_generic_token_auth")]
    #[field(
        display_name = "Token Endpoint Auth",
        description = "How client credentials are sent to the token endpoint: 'form_body' (default) or 'basic' (HTTP Basic header)",
        default = "form_body",
        enum_values = "form_body,basic"
    )]
    pub token_auth: String,

    /// Optional `audience` body parameter (Auth0-style M2M)
    #[serde(default)]
    #[field(
        display_name = "Audience",
        description = "Optional 'audience' parameter sent with the token request (Auth0-style)"
    )]
    pub audience: Option<String>,

    /// Optional `resource` body parameter
    #[serde(default)]
    #[field(
        display_name = "Resource",
        description = "Optional 'resource' parameter sent with the token request"
    )]
    pub resource: Option<String>,
}

fn default_generic_token_auth() -> String {
    "form_body".to_string()
}

/// HTTP extractor for generic OAuth2 client-credentials connections.
///
/// The Bearer token is minted + injected at request time by the connection
/// subsystem (`describe_connection_auth`); this extractor only pins the base
/// URL and Content-Type.
pub struct HttpOAuth2ClientCredentialsExtractor;

impl HttpConnectionExtractor for HttpOAuth2ClientCredentialsExtractor {
    fn integration_id(&self) -> &'static str {
        "http_oauth2_client_credentials"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: HttpOAuth2ClientCredentialsParams =
            serde_json::from_value(params.clone()).map_err(|e| {
                format!(
                    "Invalid http_oauth2_client_credentials connection parameters: {}",
                    e
                )
            })?;

        let base_url = p.base_url.as_deref().map(str::trim).unwrap_or("");
        if base_url.is_empty() {
            return Err(
                "Invalid http_oauth2_client_credentials connection: missing base_url".to_string(),
            );
        }

        let mut headers = HashMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: base_url.trim_end_matches('/').to_string(),
            rate_limit_config: None,
        })
    }
}

// ============================================================================
// Generic HTTP OAuth2 (Authorization Code) Connection Type
// ============================================================================

/// Generic OAuth2 authorization-code (interactive) connection.
///
/// Bring-your-own endpoints: the user supplies auth/token URLs and app
/// credentials; runtara runs the standard popup flow (PKCE on by default),
/// captures + refreshes the tokens, and pins credentialed egress to
/// `base_url`. `oauth_params_driven` is what lets this ONE type read its OAuth
/// config from connection parameters — curated providers never do.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "http_oauth2_authorization_code",
    display_name = "HTTP OAuth2 (Authorization Code)",
    description = "Interactive OAuth2 authorization-code flow against your own endpoints; runtara captures and refreshes the token",
    category = "http",
    auth_type = "oauth2_authorization_code",
    oauth_auth_url = "",
    oauth_token_url = "",
    oauth_reauth_on_error_codes = "invalid_grant",
    oauth_params_driven = true
)]
pub struct HttpOAuth2AuthorizationCodeParams {
    /// OAuth2 authorization endpoint the user's browser is sent to
    #[field(
        display_name = "Authorization URL",
        description = "OAuth2 authorization endpoint (must be https)",
        placeholder = "https://auth.example.com/oauth/authorize",
        is_url,
        is_required,
        requires_reauthorization
    )]
    pub auth_url: String,

    /// OAuth2 token endpoint (code exchange + refresh)
    #[field(
        display_name = "Token URL",
        description = "OAuth2 token endpoint for the code exchange and refreshes (must be https)",
        placeholder = "https://auth.example.com/oauth/token",
        is_url,
        is_required,
        requires_reauthorization
    )]
    pub token_url: String,

    /// OAuth2 client id
    #[field(
        display_name = "Client ID",
        description = "OAuth2 client id",
        requires_reauthorization,
        trim
    )]
    pub client_id: String,

    /// OAuth2 client secret
    #[field(
        display_name = "Client Secret",
        description = "OAuth2 client secret",
        secret,
        trim,
        requires_reauthorization
    )]
    pub client_secret: String,

    /// Space-separated OAuth2 scopes to request
    #[serde(default)]
    #[field(
        display_name = "Scopes",
        description = "Space-separated OAuth2 scopes to request at authorization",
        requires_reauthorization
    )]
    pub scopes: Option<String>,

    /// API base URL — the proxy pins every credentialed request to this host
    #[serde(default)]
    #[field(
        display_name = "Base URL",
        description = "API base URL — all requests using this connection are pinned to it (must be https)",
        placeholder = "https://api.example.com",
        is_url,
        is_required,
        requires_reauthorization
    )]
    pub base_url: Option<String>,

    /// How client credentials reach the token endpoint
    #[serde(default = "default_generic_token_auth")]
    #[field(
        display_name = "Token Endpoint Auth",
        description = "How client credentials are sent to the token endpoint: 'form_body' (default) or 'basic' (HTTP Basic header)",
        default = "form_body",
        enum_values = "form_body,basic",
        requires_reauthorization
    )]
    pub token_auth: String,

    /// PKCE (RFC 7636) — on by default; disable only for providers that reject code_challenge
    #[serde(default)]
    #[field(
        display_name = "PKCE",
        description = "Use PKCE (S256 code challenge) on the authorization flow — recommended, on by default",
        default = "true"
    )]
    pub pkce: Option<bool>,

    /// Whether the provider rotates the refresh token on every refresh
    #[serde(default)]
    #[field(
        display_name = "Refresh Token Rotates",
        description = "Whether the provider rotates the refresh token on every refresh (default on — safest)",
        default = "true"
    )]
    pub refresh_rotates: Option<bool>,

    /// Optional token revocation endpoint, called on disconnect
    #[serde(default)]
    #[field(
        display_name = "Revocation URL",
        description = "Optional token revocation endpoint called when the connection is deleted (must be https)",
        is_url
    )]
    pub revocation_url: Option<String>,
}

/// HTTP extractor for generic OAuth2 authorization-code connections.
///
/// The Bearer token is resolved (and refreshed) at request time by the
/// connection subsystem; this extractor only pins the base URL and Content-Type.
pub struct HttpOAuth2AuthorizationCodeExtractor;

impl HttpConnectionExtractor for HttpOAuth2AuthorizationCodeExtractor {
    fn integration_id(&self) -> &'static str {
        "http_oauth2_authorization_code"
    }

    fn extract(&self, params: &Value) -> Result<HttpConnectionConfig, String> {
        let p: HttpOAuth2AuthorizationCodeParams =
            serde_json::from_value(params.clone()).map_err(|e| {
                format!(
                    "Invalid http_oauth2_authorization_code connection parameters: {}",
                    e
                )
            })?;

        let base_url = p.base_url.as_deref().map(str::trim).unwrap_or("");
        if base_url.is_empty() {
            return Err(
                "Invalid http_oauth2_authorization_code connection: missing base_url".to_string(),
            );
        }

        let mut headers = HashMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        Ok(HttpConnectionConfig {
            headers,
            query_parameters: HashMap::new(),
            url_prefix: base_url.trim_end_matches('/').to_string(),
            rate_limit_config: None,
        })
    }
}

#[cfg(test)]
mod form_condition_tests {
    use super::*;
    use runtara_dsl::form::{analyze_form, connection_form_definition};
    use serde_json::json;

    #[test]
    fn mcp_generated_form_uses_auth_mode_conditions() {
        let definition = connection_form_definition(&__CONNECTION_META_McpConnectionParams);

        let none = analyze_form(
            &definition,
            &json!({
                "url": "https://mcp.example.com/jsonrpc",
                "auth_mode": "none",
                "extra_headers": {},
                "tool_hints": {},
                "tool_scope": []
            }),
        );
        assert!(!none.fields["bearer_token"].visible);
        assert!(!none.fields["api_key_header"].visible);
        assert!(!none.fields["api_key_value"].visible);
        assert!(none.valid);

        let bearer = analyze_form(
            &definition,
            &json!({
                "url": "https://mcp.example.com/jsonrpc",
                "auth_mode": "bearer",
                "bearer_token": "secret",
                "extra_headers": {},
                "tool_hints": {},
                "tool_scope": []
            }),
        );
        assert!(bearer.fields["bearer_token"].visible);
        assert!(bearer.fields["bearer_token"].required);
        assert!(!bearer.fields["api_key_value"].visible);
        assert!(bearer.valid);

        let api_key_missing = analyze_form(
            &definition,
            &json!({
                "url": "https://mcp.example.com/jsonrpc",
                "auth_mode": "api_key",
                "extra_headers": {},
                "tool_hints": {},
                "tool_scope": []
            }),
        );
        assert!(!api_key_missing.fields["bearer_token"].visible);
        assert!(api_key_missing.fields["api_key_header"].visible);
        assert!(api_key_missing.fields["api_key_value"].visible);
        assert!(api_key_missing.fields["api_key_value"].required);
        assert!(!api_key_missing.valid);
        assert!(
            __CONNECTION_META_McpConnectionParams
                .fields
                .iter()
                .find(|field| field.name == "bearer_token")
                .unwrap()
                .behavior
                .clearable
        );
    }

    #[test]
    fn freshbooks_default_scopes_are_written_alike() {
        // The descriptor's, the form's and serde's defaults are three copies:
        // the attributes take literals only.
        let meta = &__CONNECTION_META_FreshBooksOAuthParams;
        let scopes = meta
            .fields
            .iter()
            .find(|field| field.name == "scopes")
            .unwrap();
        let descriptor = meta.oauth_config.unwrap().default_scopes;
        assert_eq!(scopes.default_value, Some(descriptor));
        assert_eq!(default_freshbooks_scopes(), descriptor);
    }

    #[test]
    fn interactive_oauth_descriptors_mark_authorization_sensitive_fields() {
        for (meta, expected) in [
            (
                &__CONNECTION_META_HubSpotPrivateAppParams,
                &["client_id", "client_secret", "scopes"][..],
            ),
            (
                &__CONNECTION_META_QuickBooksOnlineParams,
                &["client_id", "client_secret", "environment", "scopes"][..],
            ),
            (
                &__CONNECTION_META_XeroOAuthParams,
                &["client_id", "client_secret", "scopes"][..],
            ),
            (
                &__CONNECTION_META_FreshBooksOAuthParams,
                &["client_id", "client_secret", "account_id", "scopes"][..],
            ),
            (
                &__CONNECTION_META_ZohoCrmOAuthParams,
                &["client_id", "client_secret", "data_center", "scopes"][..],
            ),
            (
                &__CONNECTION_META_EbayOAuthParams,
                &[
                    "client_id",
                    "client_secret",
                    "ru_name",
                    "environment",
                    "scopes",
                ][..],
            ),
            (
                &__CONNECTION_META_HttpOAuth2AuthorizationCodeParams,
                &[
                    "auth_url",
                    "token_url",
                    "client_id",
                    "client_secret",
                    "scopes",
                    "base_url",
                    "token_auth",
                ][..],
            ),
        ] {
            let marked = meta
                .fields
                .iter()
                .filter(|field| field.behavior.requires_reauthorization)
                .map(|field| field.name)
                .collect::<Vec<_>>();
            assert_eq!(marked, expected, "{}", meta.integration_id);
        }
    }
}
