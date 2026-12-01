pub mod auth;
pub mod config;
pub mod crypto;
pub mod error;
pub mod events;
pub mod facade;
pub mod handler;
pub mod integration_compatibility;
pub mod net;
pub mod oauth_apps;
pub mod repository;
pub mod resolution;
pub mod resource_resolver;
pub mod router;
pub mod sealed;
pub mod service;
pub mod tenant;
pub mod types;
pub mod util;
pub mod webhooks;

pub use auth::aws_signing::AwsSigningParams;
pub use auth::azure_signing::AzureSigningParams;
pub use auth::provider_auth::{ResolvedConnectionAuth, resolve_connection_auth};
pub use auth::token_cache::AuthResolutionError;
pub use config::{
    AgentAccess, ConnectionChangeKind, ConnectionHostError, ConnectionHostHooks,
    ConnectionSummaryQuery, ConnectionsConfig, ConnectionsState, EveryAgent, EveryTenant,
    HostFuture, HostHookFuture, NoOpConnectionHostHooks, OAuthOptions, TenantHost,
    connection_type_offered,
};
pub use crypto::{
    CipherError, CredentialCipher, ENCRYPTION_KEY_ENV, ENVELOPE_ALG, ENVELOPE_VERSION,
    TenantKeyedCipher, cipher_from_env,
};
pub use error::ConnectionsError;
pub use events::{ConnectionEventSink, ConnectionEvents, ConnectionLifecycleEvent};
pub use facade::{ConnectionsFacade, SignatureCheck};
pub use integration_compatibility::{IntegrationCompatibility, OBJECT_STORAGE_DEFAULT_FOR};
pub use oauth_apps::{
    NewOAuthApp, OAuthAppCredentials, OAuthAppSummary, OAuthApps, StoredOAuthApps,
};
pub use repository::connections::{ConnectionWithParameters, ReencryptionStats};
pub use resolution::{
    ConnectionDescriptor, ConnectionResourceDefinition, ConnectionResourceItem,
    ConnectionResourcePage, ConnectionResourceRequest,
};
pub use router::{connections_router, oauth_callback_router};
pub use tenant::{Caller, CallerChannel, TenantId};
pub use types::{
    ConnectionDto, ConnectionStatus, CreateConnectionRequest, RateLimitConfigDto,
    RateLimitEventType, RuntimeConnectionResponse, UpdateConnectionRequest,
};
