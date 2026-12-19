//! Platform connection type definitions.
//!
//! The connection types compiled into runtara: the generic HTTP types, the AI
//! providers, storage, the chat platforms and MCP. A vendor's connection type
//! is declared outside runtara (`runtara-integrations`, `connections/<id>/`).
//!
//! These connection types are included in the static agent registry and returned
//! by the `/api/runtime/connections/types` endpoint.

use runtara_agent_macro::ConnectionParams;
use serde::Deserialize;
use std::collections::HashMap;

// ============================================================================
// OpenAI Connection Type
// ============================================================================

/// Parameters for OpenAI API authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "openai_api_key",
    display_name = "OpenAI",
    summary = "Use OpenAI models to write text, create images and more.",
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
    summary = "Use Google's Gemini models with your Google AI Studio key.",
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

// ============================================================================
// Mistral Connection Type
// ============================================================================

/// Mistral's API (La Plateforme). It speaks OpenAI's chat-completions
/// protocol: paths are `/v1/...` under this base.
pub const MISTRAL_API_BASE_URL: &str = "https://api.mistral.ai";

/// Parameters for Mistral API key authentication
#[derive(Deserialize, ConnectionParams)]
#[connection(
    integration_id = "mistral_api_key",
    display_name = "Mistral AI",
    summary = "Use Mistral AI models with your Mistral API key.",
    description = "Connect to Mistral models with a La Plateforme API key",
    category = "llm",
    auth_type = "api_key"
)]
pub struct MistralApiKeyParams {
    /// Mistral API key
    #[field(
        display_name = "API Key",
        description = "API key from the Mistral console (console.mistral.ai)",
        secret,
        trim
    )]
    pub api_key: String,
}

// ============================================================================
// OpenAI-compatible Connection Type
// ============================================================================

/// Parameters for any API that speaks OpenAI's chat-completions protocol
/// (vLLM, Ollama, OpenRouter, LiteLLM, a company gateway)
#[derive(Deserialize, ConnectionParams)]
#[connection(
    integration_id = "openai_compatible",
    display_name = "OpenAI-compatible API",
    summary = "Use any AI service that works like OpenAI's, such as Ollama or OpenRouter.",
    description = "Connect to any LLM API that speaks OpenAI's chat-completions protocol (vLLM, Ollama, OpenRouter, a gateway)",
    category = "llm",
    auth_type = "api_key"
)]
pub struct OpenAiCompatibleParams {
    /// The API's base URL
    #[field(
        display_name = "Base URL",
        description = "The API's base URL, with or without its /v1 (e.g. https://openrouter.ai/api/v1)",
        placeholder = "https://llm.example.com/v1",
        trim
    )]
    pub base_url: String,

    /// API key
    #[field(
        display_name = "API Key",
        description = "Sent as a bearer token. For a server that takes none, any value.",
        secret,
        trim
    )]
    pub api_key: String,
}

// ============================================================================
// Anthropic Connection Type
// ============================================================================

/// The Anthropic API. Paths are relative to this base (`/v1/messages`).
pub const ANTHROPIC_API_BASE_URL: &str = "https://api.anthropic.com";

/// The Messages API version every request names (`anthropic-version`).
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Parameters for Anthropic API key authentication
#[derive(Deserialize, ConnectionParams)]
#[connection(
    integration_id = "anthropic_api_key",
    display_name = "Anthropic",
    summary = "Use Anthropic's Claude models with your Anthropic API key.",
    description = "Connect to Claude models with an Anthropic API key",
    category = "llm",
    auth_type = "api_key"
)]
pub struct AnthropicApiKeyParams {
    /// Anthropic API key
    #[field(
        display_name = "API Key",
        description = "API key from the Anthropic Console (console.anthropic.com), starts with sk-ant-",
        placeholder = "sk-ant-xxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub api_key: String,
}

// ============================================================================
// Amazon Bedrock API key
// ============================================================================

/// Parameters for an Amazon Bedrock API key: a bearer token for the Bedrock
/// runtime of one region, instead of an AWS access key that signs requests.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "bedrock_api_key",
    display_name = "Amazon Bedrock API key",
    summary = "Use AI models on Amazon Bedrock with a Bedrock API key.",
    description = "Connect to models on Amazon Bedrock with a Bedrock API key",
    category = "llm",
    auth_type = "api_key"
)]
pub struct BedrockApiKeyParams {
    /// Bedrock API key
    #[field(
        display_name = "API Key",
        description = "A Bedrock API key from the Amazon Bedrock console (long-term keys start with ABSK)",
        placeholder = "ABSKxxxxxxxxxxxxx",
        secret,
        trim
    )]
    pub api_key: String,

    /// AWS region whose Bedrock runtime the key is for
    #[field(
        display_name = "Region",
        description = "The AWS region the key was made in (e.g., us-east-1)",
        placeholder = "us-east-1",
        default = "us-east-1"
    )]
    #[serde(default = "default_aws_region")]
    pub region: String,
}

// ============================================================================
// AWS Bedrock Connection Type
// ============================================================================

/// Parameters for AWS Bedrock authentication
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "aws_credentials",
    display_name = "AWS Credentials",
    summary = "Use your AWS account's access keys for Bedrock and other AWS services.",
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
    summary = "Let people start and talk to workflows through your Telegram bot.",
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
    summary = "Let people start and talk to workflows through your Slack bot.",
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
    summary = "Call APIs that Microsoft Entra protects, as your registered app.",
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
    summary = "Send email through your Mailgun account.",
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

// ============================================================================
// PostgreSQL Database Connection Type (for Object Store)
// ============================================================================

/// Parameters for a PostgreSQL database connection (used by the PostgreSQL agent).
///
/// Entered as its parts: where the database is, as whom, and how the session is
/// protected, with the password apart. The server stores the parts as
/// `database_target` (the URL without its password) and the password sealed in
/// `database_url`, the name it has always been stored under. A caller may send
/// `database_target` itself instead of the parts, but not both.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "postgres",
    display_name = "PostgreSQL Database",
    summary = "Read and write your own PostgreSQL database.",
    description = "Connect to a PostgreSQL database for Object Store operations",
    category = "database"
)]
pub struct PostgresDatabaseParams {
    /// The database server's hostname or IP address
    #[field(
        display_name = "Host",
        description = "The database server's hostname or IP address",
        placeholder = "db.example.com",
        trim
    )]
    pub host: String,

    /// The database server's port (default: 5432)
    #[serde(default = "default_postgres_port")]
    #[field(
        display_name = "Port",
        description = "The database server's port (default: 5432)",
        default = "5432"
    )]
    pub port: u16,

    /// The database to connect to
    #[field(
        display_name = "Database",
        description = "The name of the database",
        placeholder = "app",
        trim
    )]
    pub database: String,

    /// The database user to log in as
    #[field(
        display_name = "Username",
        description = "The database user to log in as",
        placeholder = "app_user",
        trim
    )]
    pub username: String,

    /// The database user's password, stored sealed
    #[field(
        display_name = "Password",
        description = "The database user's password",
        secret
    )]
    pub database_url: String,

    /// How the session is protected
    #[serde(default = "default_postgres_sslmode")]
    #[field(
        display_name = "TLS",
        description = "verify-full: TLS, and the server's certificate is verified (default). require: TLS, without verifying the server. disable: no TLS, only for a host this deployment lets be reached without it.",
        enum_values = "verify-full,require,disable",
        default = "verify-full"
    )]
    pub sslmode: String,
}

fn default_postgres_port() -> u16 {
    5432
}

fn default_postgres_sslmode() -> String {
    "verify-full".to_string()
}

// ============================================================================
// SFTP Connection Type (sealed SSH credentials + pinned host keys)
// ============================================================================

/// Parameters for an SFTP server connection over SSH.
///
/// Always opens `SshChannel::Sftp` through seal — never `SshChannel::Exec`.
/// Credentials (an unencrypted OpenSSH private key or a password) are sealed
/// against the pinned `host`, `port`, `username`, and `host_keys`.
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "sftp",
    display_name = "SFTP Server",
    summary = "Read and write files on your SFTP server.",
    description = "Connect to an SFTP server over SSH with pinned host keys and sealed credentials",
    category = "storage"
)]
pub struct SftpConnectionParams {
    /// SFTP server hostname or IP address (lowercase, no scheme or port)
    #[field(
        display_name = "Host",
        description = "SFTP server hostname or IP address (no scheme or port)",
        placeholder = "sftp.example.com",
        trim
    )]
    pub host: String,

    /// SSH port (default: 22)
    #[serde(default = "default_sftp_port")]
    #[field(
        display_name = "Port",
        description = "SSH port (default: 22)",
        default = "22"
    )]
    pub port: u16,

    /// SSH login username
    #[field(
        display_name = "Username",
        description = "SSH login username",
        placeholder = "ingest",
        trim
    )]
    pub username: String,

    /// Pinned SSH server public keys in OpenSSH format (e.g. `ssh-ed25519 AAAA...`)
    #[field(
        display_name = "Host Keys",
        description = "Pinned SSH server public keys (OpenSSH format, e.g. ssh-ed25519 AAAA...). Use Fetch host key to inspect the server fingerprint before trusting.",
        placeholder = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA..."
    )]
    pub host_keys: Vec<String>,

    /// Authentication method: `private_key` or `password`
    #[serde(default = "default_sftp_auth_method")]
    #[field(
        display_name = "Auth Method",
        description = "Authentication method: private_key (unencrypted OpenSSH private key) or password.",
        default = "private_key",
        enum_values = "private_key,password"
    )]
    pub auth_method: String,

    /// Unencrypted OpenSSH private key (ed25519, ecdsa, or rsa)
    #[serde(default)]
    #[field(
        display_name = "Private Key",
        description = "Unencrypted OpenSSH private key (ed25519, ecdsa, or rsa). seal encrypts the key under the workspace KMS; passphrase-locked keys are not accepted.",
        secret,
        clearable,
        visible = sftp_auth_is_private_key,
        required = sftp_auth_is_private_key
    )]
    pub private_key: Option<String>,

    /// SSH login password (when auth_method = "password")
    #[serde(default)]
    #[field(
        display_name = "Password",
        description = "SSH login password (when auth_method = \"password\").",
        secret,
        clearable,
        visible = sftp_auth_is_password,
        required = sftp_auth_is_password
    )]
    pub password: Option<String>,

    /// Optional remote root directory confining all SFTP operations
    #[serde(default)]
    #[field(
        display_name = "Base Path",
        description = "Optional remote root directory (e.g. /incoming). When set, all SFTP operations are confined under this directory.",
        placeholder = "/incoming",
        trim,
        section = "advanced",
        section_label = "Advanced settings",
        section_description = "Optional remote path confinement.",
        section_order = 200,
        section_advanced = true
    )]
    pub base_path: Option<String>,
}

fn default_sftp_port() -> u16 {
    22
}

fn default_sftp_auth_method() -> String {
    "private_key".to_string()
}

fn sftp_auth_is_private_key() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::field_equals("auth_method", "private_key")
}

fn sftp_auth_is_password() -> runtara_dsl::ConditionExpression {
    runtara_dsl::form::field_equals("auth_method", "password")
}

// ============================================================================
// S3-Compatible Storage Connection Type
// ============================================================================

/// Parameters for S3-compatible storage connection (RustFS, MinIO, AWS S3, etc.)
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "s3_compatible",
    display_name = "S3-Compatible Storage",
    summary = "Store and read files in Amazon S3, or any storage that works like it.",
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
// Google Cloud Storage (GCS) Connection Type
// ============================================================================

/// Parameters for Google Cloud Storage via the XML S3-interoperability API (HMAC keys).
#[derive(Debug, Deserialize, ConnectionParams)]
#[connection(
    integration_id = "gcs",
    display_name = "Google Cloud Storage",
    summary = "Store and read files in your Google Cloud Storage buckets.",
    description = "Connect to Google Cloud Storage using sealed HMAC interoperability keys",
    category = "storage"
)]
pub struct GcsParams {
    /// GCS HMAC Access ID (e.g., `GOOG1...`)
    #[field(
        display_name = "HMAC Access ID",
        description = "Google Cloud Storage HMAC Access ID (service account or user HMAC key)",
        placeholder = "GOOG1E...",
        trim
    )]
    pub access_key_id: String,

    /// GCS HMAC Secret Key (sealed inside `seal`)
    #[field(
        display_name = "HMAC Secret",
        description = "Google Cloud Storage HMAC secret key (signed per request inside seal)",
        secret,
        trim
    )]
    pub secret_access_key: String,

    /// Optional custom GCS endpoint (defaults to https://storage.googleapis.com)
    #[serde(default)]
    #[field(
        display_name = "Endpoint",
        description = "Optional custom GCS XML API endpoint (defaults to https://storage.googleapis.com)",
        placeholder = "https://storage.googleapis.com"
    )]
    pub endpoint: Option<String>,

    /// GCS region for SigV4 signing (defaults to `auto`)
    #[serde(default = "default_gcs_region")]
    #[field(
        display_name = "Region",
        description = "Signing region for GCS XML API requests (defaults to auto)",
        default = "auto"
    )]
    pub region: String,
}

fn default_gcs_region() -> String {
    "auto".to_string()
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
    summary = "Give AI agents the tools an MCP server offers.",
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
    summary = "Call your own API with a token your sign-in server gives your app.",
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
    summary = "Call your own API as someone who signs in to it once.",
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
    fn interactive_oauth_descriptor_marks_authorization_sensitive_fields() {
        let marked = __CONNECTION_META_HttpOAuth2AuthorizationCodeParams
            .fields
            .iter()
            .filter(|field| field.behavior.requires_reauthorization)
            .map(|field| field.name)
            .collect::<Vec<_>>();
        assert_eq!(
            marked,
            [
                "auth_url",
                "token_url",
                "client_id",
                "client_secret",
                "scopes",
                "base_url",
                "token_auth",
            ]
        );
    }

    #[test]
    fn sftp_generated_form_uses_auth_method_conditions() {
        let definition = connection_form_definition(&__CONNECTION_META_SftpConnectionParams);

        let key_missing = analyze_form(
            &definition,
            &json!({
                "host": "sftp.example.com",
                "port": 22,
                "username": "ingest",
                "host_keys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey"],
                "auth_method": "private_key"
            }),
        );
        assert!(key_missing.fields["private_key"].visible);
        assert!(key_missing.fields["private_key"].required);
        assert!(!key_missing.fields["password"].visible);
        assert!(!key_missing.valid);

        let key_ok = analyze_form(
            &definition,
            &json!({
                "host": "sftp.example.com",
                "port": 22,
                "username": "ingest",
                "host_keys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey"],
                "auth_method": "private_key",
                "private_key": "-----BEGIN OPENSSH PRIVATE KEY-----\n...\n-----END OPENSSH PRIVATE KEY-----"
            }),
        );
        assert!(key_ok.valid);

        let password_ok = analyze_form(
            &definition,
            &json!({
                "host": "sftp.example.com",
                "port": 22,
                "username": "ingest",
                "host_keys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey"],
                "auth_method": "password",
                "password": "secret"
            }),
        );
        assert!(!password_ok.fields["private_key"].visible);
        assert!(password_ok.fields["password"].visible);
        assert!(password_ok.fields["password"].required);
        assert!(password_ok.valid);
    }
}
