// Handlers and middleware return a ready `axum::Response` as their refusal.
#![allow(clippy::result_large_err)]

pub mod agent_release;
pub mod agent_test_placed;
pub mod api;
pub mod audit;
pub mod auth;
pub mod authz;
pub mod bind;
pub mod boot;
pub mod compile_executor;
pub mod compile_placed;
pub mod compiler;
pub mod config;
pub mod conn_limit;
pub mod connection_hooks_placed;
pub mod destroy_seal_keys;
pub mod dry_run_placed;
pub mod egress_client;
pub mod embedded_runtara;
pub mod engine;
pub mod environment_client;
pub mod limit_error;
pub mod limits;
pub mod mcp;
pub mod members;
pub mod members_command;
pub mod middleware;
pub mod migrate_tenant;
pub mod oauth_apps;
pub mod observability;
pub mod peers;
pub mod prewarm;
pub mod product_events;
pub mod publish_release;
pub mod release_version;
pub mod repl_placed;
pub mod roles;
pub mod runtime_client;
pub mod runtime_types;
pub mod seal_keys;
pub mod server;
pub mod shutdown;
pub mod step_events;
pub mod tenant_concurrency;
pub mod tenant_quota;
pub mod tenant_status;
pub mod tenants;
pub mod tenants_command;
#[cfg(feature = "db-integration-tests")]
pub mod test_db;
#[cfg(test)]
pub(crate) mod test_env;
pub mod types;
pub mod validation_placed;
pub mod valkey;
pub mod workers;
pub mod workflow_agents;

pub use server::{ServerOptions, skip_migrations, start, start_with};

// Re-export DatabasePoolManager for use by host applications
pub use runtara_database::DatabasePoolManager;

/// What this deployment lets seal reach that seal refuses by default: the
/// outbound proxy's development allowances are seal's too. A secret is
/// sealed with them, so the server and its maintenance commands must agree.
pub(crate) fn seal_allowances() -> runtara_connections::sealed::Allowances {
    let mut allowances = runtara_admin::seal::allowances_from_env();
    // Respect outbound_http's test-support loopback override and parsed config.
    allowances.plain_http_hosts = runtara_environment::outbound_http::proxy_allow_http_hosts();
    allowances.private_databases = config::try_get()
        .is_some_and(|config| !config.database_connection_guard)
        || allowances.private_databases;
    allowances
}

/// `RUNTARA_STAND_IN_API_BASES`: for end-to-end tests, a stand-in for the
/// API of a connection type whose API is otherwise fixed, by type
/// (`slack_bot=http://127.0.0.1:18996,…`).
pub(crate) fn stand_in_api_bases() -> &'static std::collections::BTreeMap<String, String> {
    runtara_admin::seal::stand_in_api_bases()
}
