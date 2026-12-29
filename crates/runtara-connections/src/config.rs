use std::sync::Arc;

use sqlx::PgPool;

use crate::integration_compatibility::IntegrationCompatibility;

/// Configuration for the connections crate.
///
/// The host application builds this from its own environment / settings
/// and passes it to the router factory functions.
#[derive(Clone)]
pub struct ConnectionsConfig {
    /// PostgreSQL connection pool.
    pub db_pool: PgPool,

    /// Shared Redis/Valkey connection manager for rate-limit state storage.
    /// `None` disables real-time rate-limit tracking (graceful degradation).
    ///
    /// Built once by the host at startup (`redis::aio::ConnectionManager::new`)
    /// and shared across all handlers. Cheap to clone — internally an `Arc`.
    pub redis_manager: Option<redis::aio::ConnectionManager>,

    /// Public base URL used to construct OAuth2 redirect URIs.
    /// Example: `"https://api.example.com"`
    pub public_base_url: String,

    /// The console's OAuth landing page (`oauth-complete.html`), where the
    /// OAuth callback sends the consent popup once it is done. The console may
    /// be on another host than this API. `None` when there is no console: the
    /// callback then answers with a plain-text outcome.
    pub oauth_complete_url: Option<url::Url>,

    /// Shared HTTP client for outbound requests (OAuth token exchange, etc.).
    pub http_client: reqwest::Client,

    /// Maps each agent id a connection may be the default for to the
    /// integration ids it serves. Built by the host from the runtime
    /// [`AgentCatalog`] at boot.
    pub compatibility: Arc<IntegrationCompatibility>,

    /// Runtime agent catalog. Handlers translate `(agent id) →
    /// integration ids` here at request time using
    /// [`runtara_dsl::agent_meta::AgentCatalog::integration_ids_for`];
    /// the connection service itself stays agent-agnostic.
    pub agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,

    /// Optional sink for connection lifecycle analytics events. `None` disables them. The
    /// host implements [`crate::events::ConnectionEventSink`] and injects it here; the crate
    /// stays unaware of the host's product-events pipeline. See [`crate::events`].
    #[allow(clippy::type_complexity)]
    pub connection_events: crate::events::ConnectionEvents,

    /// How OAuth authorization-code flows are started and completed.
    pub oauth: OAuthOptions,

    /// seal, which holds every connection's secrets: a secret is sealed as
    /// its connection is saved, and used only through seal.
    pub sealed: Arc<crate::sealed::SealedCredentials>,

    /// Optional host callbacks for space/tag placement validation, usage lookups,
    /// and summary/overview projections. `None` uses [`NoOpConnectionHostHooks`].
    pub host_hooks: Option<Arc<dyn ConnectionHostHooks>>,
}

/// Future returned by [`ConnectionHostHooks`].
pub type HostHookFuture<'a, T> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, ConnectionHostError>> + Send + 'a>,
>;

/// Error returned by [`ConnectionHostHooks`].
#[derive(Debug, Clone)]
pub enum ConnectionHostError {
    NotFound(String),
    Invalid(String),
    Internal(String),
}

/// Query parameters forwarded to [`ConnectionHostHooks::list_connection_summaries`].
#[derive(Debug, Clone, Default)]
pub struct ConnectionSummaryQuery {
    pub space_id: Option<String>,
    pub cut: Option<String>,
    pub deep: Option<bool>,
    pub q: Option<String>,
    pub flag: Option<String>,
    pub sort: Option<String>,
    pub page: Option<u32>,
    pub size: Option<u32>,
}

/// Kind of connection mutation passed to [`ConnectionHostHooks::on_connection_changed`].
#[derive(Debug, Clone)]
pub enum ConnectionChangeKind {
    Upserted {
        prev_space_id: Option<String>,
        prev_tags: Vec<String>,
    },
    Deleted {
        space_id: Option<String>,
        tags: Vec<String>,
    },
}

/// Optional host hooks supplied by `runtara-server` (Engine) to validate
/// connection space/tag placements and build summary/overview views without
/// pulling server services into `runtara-connections`.
pub trait ConnectionHostHooks: Send + Sync {
    fn resolve_space_and_tags<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: Option<&'a str>,
        tags: Option<&'a [String]>,
        default_to_top: bool,
    ) -> HostHookFuture<'a, (Option<String>, Vec<String>)>;

    fn connection_used_by<'a>(
        &'a self,
        tenant_id: &'a str,
        connection_id: &'a str,
    ) -> HostHookFuture<'a, Vec<serde_json::Value>>;

    fn list_connection_summaries<'a>(
        &'a self,
        tenant_id: &'a str,
        query: ConnectionSummaryQuery,
    ) -> HostHookFuture<'a, Option<serde_json::Value>>;

    fn connection_overview<'a>(
        &'a self,
        tenant_id: &'a str,
        connection_id: &'a str,
    ) -> HostHookFuture<'a, Option<serde_json::Value>>;

    /// Runs a declared connection type's hook as a guest where this host
    /// places them (a runner), its requests answered by `http`, and hands
    /// back what it posted. A host that places no guests refuses: a type
    /// with hooks cannot be connected through it.
    fn run_connection_hook<'a>(
        &'a self,
        _request: crate::hooks::HookRequest,
        _http: std::sync::Arc<dyn crate::hooks::HookHttp>,
    ) -> HostHookFuture<'a, Vec<u8>> {
        Box::pin(async {
            Err(ConnectionHostError::Internal(
                "this server runs no connection hooks".to_owned(),
            ))
        })
    }

    /// Optional Space/cut filter for the non-summary `GET /connections` list view.
    /// Returns `Ok(None)` when no filtering is requested or the host has no Spaces layer.
    fn filter_connections_by_space<'a>(
        &'a self,
        _tenant_id: &'a str,
        _space_id: Option<&'a str>,
        _cut: Option<&'a str>,
        _deep: Option<bool>,
        _items: Vec<(String, Option<String>, Vec<String>)>,
    ) -> HostHookFuture<'a, Option<std::collections::HashSet<String>>> {
        Box::pin(async { Ok(None) })
    }

    /// Notified after a connection mutation commits to PostgreSQL.
    fn on_connection_changed<'a>(
        &'a self,
        _tenant_id: &'a str,
        _connection_id: &'a str,
        _kind: ConnectionChangeKind,
    ) -> HostHookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// Default no-op host hooks used by standalone `runtara-connections` callers/tests.
pub struct NoOpConnectionHostHooks;

impl ConnectionHostHooks for NoOpConnectionHostHooks {
    fn resolve_space_and_tags<'a>(
        &'a self,
        _tenant_id: &'a str,
        space_id: Option<&'a str>,
        tags: Option<&'a [String]>,
        _default_to_top: bool,
    ) -> HostHookFuture<'a, (Option<String>, Vec<String>)> {
        let resolved_space = space_id.map(str::to_string);
        let resolved_tags = tags.unwrap_or(&[]).to_vec();
        Box::pin(async move { Ok((resolved_space, resolved_tags)) })
    }

    fn connection_used_by<'a>(
        &'a self,
        _tenant_id: &'a str,
        _connection_id: &'a str,
    ) -> HostHookFuture<'a, Vec<serde_json::Value>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn list_connection_summaries<'a>(
        &'a self,
        _tenant_id: &'a str,
        _query: ConnectionSummaryQuery,
    ) -> HostHookFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move { Ok(None) })
    }

    fn connection_overview<'a>(
        &'a self,
        _tenant_id: &'a str,
        _connection_id: &'a str,
    ) -> HostHookFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move { Ok(None) })
    }
}

/// Whether connection type `integration_id` is offered: a compiled type, one
/// declared whole (`crate::declared`), or one an installed agent declared.
/// Unknown types are not offered.
pub fn connection_type_offered(integration_id: &str) -> bool {
    crate::registry::find_compiled_connection_type(integration_id).is_some()
        || crate::declared::find(integration_id).is_some()
        || crate::derived::find(integration_id).is_some()
}

/// The work a request leaves to the host, as a boxed future.
pub type HostFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = axum::response::Response> + Send + 'static>>;

/// What the host knows about the tenants this process serves, for the OAuth
/// callback that names no tenant: it learns the tenant from the flow, then
/// asks whether it is served here and runs the rest in that tenant's scope.
pub trait TenantHost: Send + Sync {
    /// Whether this process serves `tenant`.
    fn serves(&self, tenant: &str) -> bool;
    /// `work`, run in `tenant`'s scope (for example, row-level security).
    fn scoped(&self, tenant: String, work: HostFuture) -> HostFuture;
}

/// A host that serves every tenant and has no scope to enter.
pub struct EveryTenant;

impl TenantHost for EveryTenant {
    fn serves(&self, _tenant: &str) -> bool {
        true
    }

    fn scoped(&self, _tenant: String, work: HostFuture) -> HostFuture {
        work
    }
}

/// How OAuth authorization-code flows run.
#[derive(Clone)]
pub struct OAuthOptions {
    /// Serve the callback that names no tenant (`/api/oauth/callback`), and
    /// give new connections that redirect URI. Off: new connections keep the
    /// tenant's own callback (`/api/oauth/{tenant}/callback`).
    pub tenantless_callback: bool,
    /// Bind flows started in the console to the browser by a cookie. Off:
    /// they need a member's confirmation, like flows started without a
    /// browser (for a console on another origin than the callback).
    pub browser_binding: bool,
    /// The tenants this process serves, for the tenant-less callback.
    pub tenants: Arc<dyn TenantHost>,
    /// OAuth apps the platform registered, which connections may use in
    /// place of their own client credentials. `None`: there are none.
    pub apps: Option<Arc<dyn crate::oauth_apps::OAuthApps>>,
}

impl Default for OAuthOptions {
    fn default() -> Self {
        Self {
            tenantless_callback: true,
            browser_binding: true,
            tenants: Arc::new(EveryTenant),
            apps: None,
        }
    }
}

/// Runtime state shared across all handlers in the connections crate.
///
/// Built from [`ConnectionsConfig`] and used as Axum router state.
/// Handlers extract specific fields via [`axum::extract::FromRef`].
#[derive(Clone)]
pub struct ConnectionsState {
    pub db_pool: PgPool,
    pub redis_manager: Option<redis::aio::ConnectionManager>,
    pub public_base_url: String,
    pub oauth_complete_url: Option<url::Url>,
    pub http_client: reqwest::Client,
    pub compatibility: Arc<IntegrationCompatibility>,
    pub agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    pub connection_events: crate::events::ConnectionEvents,
    pub oauth: OAuthOptions,
    /// See [`ConnectionsConfig::sealed`].
    pub sealed: Arc<crate::sealed::SealedCredentials>,
    /// See [`ConnectionsConfig::host_hooks`].
    pub host_hooks: Arc<dyn ConnectionHostHooks>,
}

impl ConnectionsState {
    pub fn from_config(config: ConnectionsConfig) -> Self {
        Self {
            db_pool: config.db_pool,
            redis_manager: config.redis_manager,
            public_base_url: config.public_base_url,
            oauth_complete_url: config.oauth_complete_url,
            http_client: config.http_client,
            compatibility: config.compatibility,
            agent_catalog: config.agent_catalog,
            connection_events: config.connection_events,
            oauth: config.oauth,
            sealed: config.sealed,
            host_hooks: config
                .host_hooks
                .unwrap_or_else(|| Arc::new(NoOpConnectionHostHooks)),
        }
    }
}

impl axum::extract::FromRef<ConnectionsState> for Arc<dyn ConnectionHostHooks> {
    fn from_ref(state: &ConnectionsState) -> Self {
        state.host_hooks.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for Arc<crate::sealed::SealedCredentials> {
    fn from_ref(state: &ConnectionsState) -> Self {
        state.sealed.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for PgPool {
    fn from_ref(state: &ConnectionsState) -> PgPool {
        state.db_pool.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for Arc<IntegrationCompatibility> {
    fn from_ref(state: &ConnectionsState) -> Arc<IntegrationCompatibility> {
        state.compatibility.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for Arc<runtara_dsl::agent_meta::AgentCatalog> {
    fn from_ref(state: &ConnectionsState) -> Arc<runtara_dsl::agent_meta::AgentCatalog> {
        state.agent_catalog.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for crate::events::ConnectionEvents {
    fn from_ref(state: &ConnectionsState) -> crate::events::ConnectionEvents {
        state.connection_events.clone()
    }
}

impl axum::extract::FromRef<ConnectionsState> for OAuthOptions {
    fn from_ref(state: &ConnectionsState) -> OAuthOptions {
        state.oauth.clone()
    }
}
