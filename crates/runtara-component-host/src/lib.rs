//! The server's side of the workflow API, and of runs on runners.
//!
//! No workflow or agent runs in the process that uses this crate: every guest
//! runs on a runner (`runtara-run`, in a sandboxed process or a VM), and
//! reaches the platform only through the workflow API. This crate is what
//! answers it: the `/v1` backend relayed calls reach ([`api_launches`]), the
//! run channel's credentials ([`run_channel`]), the host-service traits the
//! server implements (control, instance waits, run state, operation scope,
//! connections, database, outbound HTTP, presign), dry runs ([`dry_run`]), and
//! how a run that ran elsewhere ended ([`invoke`]).

#[cfg(test)]
extern crate self as runtara_component_host;

pub mod agent_metadata;
pub mod api_launches;
pub mod blob_host;
pub use blob_host::{BlobContext, BlobHost};
mod cleanup_alarm;
pub mod compile_worker;
pub mod connection_resolver_host;
pub mod control_host;
pub mod database_host;
pub mod event_budget;
pub use database_host::DatabaseHost;
pub mod outbound_http;
pub use outbound_http::OutboundHttpHost;
pub mod dry_run;
pub mod instance_wait_host;
pub use instance_wait_host::InstanceWaitHost;
pub mod invoke;
pub mod run_channel;
pub mod run_state_host;
pub use run_state_host::RunStateHost;
pub mod lifecycle;
pub mod lisp_module;
pub mod operation_scope_host;
pub mod presign_host;
pub mod runtime_host;
pub mod sftp_host;
pub mod upgrade_check;
pub use presign_host::{PresignError, PresignErrorKind, PresignHost};
pub use sftp_host::SftpHost;
pub mod workflow_manifest;

pub use connection_resolver_host::{ConnectionResolverHost, ConnectionScopeHost};
pub use invoke::{InvokeExit, InvokeRunResult, RemoteGuestExit, remote_invoke_result};

/// Agent metadata loaded from a sidecar `<agent>.meta.json` next to the
/// component `.wasm`, in the canonical `runtara_dsl::agent_meta::AgentInfo`
/// shape.
pub use runtara_dsl::agent_meta::AgentInfo;

/// The canonical WIT source this host is designed against.
pub const AGENT_WIT: &str = runtara_wit::agent::WIT;
