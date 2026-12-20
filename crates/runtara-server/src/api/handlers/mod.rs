// HTTP route handlers (thin layer - HTTP concerns only)
// Handlers extract parameters, call services, map responses to HTTP
// NOTE: Connection, OAuth, and rate limit handlers are now in runtara-connections crate.

pub mod agent_testing;
pub mod ai_usage;
pub mod api_keys;
pub mod blobs;
pub mod common;
pub mod connection_test;
pub mod dry_run;
pub mod events;
pub mod executions;
pub mod live;
pub mod oidc_discovery;
pub mod onboarding;
pub mod operators;
pub mod people;
pub mod repl;
pub mod run_query;
pub mod spaces;
pub mod ssh_keyscan;
pub mod step_events;
pub mod step_summaries;
pub mod triggers;
pub mod workflow_source;
pub mod workflows;
pub mod workflows_sync;
pub mod workspace;

pub mod console;

pub mod operations;
