// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runner module - where instances run.
//!
//! No workflow runs in this process: a [`ProviderRunner`] places each run with
//! a provider (`runtara-runner-executor`'s executors, or a host's own), and
//! serves the workflow API runs reach over the run channel. [`MockRunner`]
//! backs the tests.

pub mod connection_hooks;
pub mod lifecycle;
pub mod mock;
pub mod provider;
mod traits;

pub use lifecycle::{
    LaunchLifecycle, PersistenceRunState, RootLease, publish_terminal, run_launch_lifecycle,
};
pub use mock::MockRunner;
pub use provider::{
    LaunchWorkflows, Provider, ProviderEnd, ProviderRunner, RunChannel, RunChannelCa,
    WarmCompilers, WarmSettings,
};
pub use traits::*;

/// Native services shared across runs; each invocation supplies its own identity.
#[derive(Default)]
pub struct HostServices {
    /// Host-side presigned URL generation via seal.
    pub presign: Option<std::sync::Arc<dyn runtara_component_host::PresignHost>>,
    /// Safe connection metadata and resource resolution.
    pub connections: Option<std::sync::Arc<dyn runtara_component_host::ConnectionResolverHost>>,
    /// Evaluates space/tag connection permission rules for runs.
    pub connection_scope: Option<std::sync::Arc<dyn runtara_component_host::ConnectionScopeHost>>,
    /// Native SQL execution against connection-owned databases.
    pub database: Option<std::sync::Arc<dyn runtara_component_host::DatabaseHost>>,
    /// Native SFTP operations and streaming transfers via seal.
    pub sftp: Option<std::sync::Arc<dyn runtara_component_host::SftpHost>>,
    /// Host-mediated `BlobRef` operations (`/v1/blobs/*`).
    pub blobs: Option<std::sync::Arc<dyn runtara_component_host::BlobHost>>,
    /// Credential-aware outbound HTTP.
    pub outbound_http: Option<std::sync::Arc<dyn runtara_component_host::OutboundHttpHost>>,
    /// Streamed outbound HTTP timeout override (defaults to `StreamLimits::from_env()`).
    pub stream_limits: Option<runtara_component_host::outbound_http::StreamLimits>,
    /// The control service behind every run's `/v1/instances` calls.
    pub control_host: Option<std::sync::Arc<dyn runtara_component_host::control_host::ControlHost>>,
    /// Durable instance waits of every run.
    pub instance_waits: Option<std::sync::Arc<dyn runtara_component_host::InstanceWaitHost>>,
}

/// What a workflow runner is built from: the persistence runs record into,
/// the instance-event observer and the native services every run reaches.
pub struct RunnerParts {
    /// Durable state: instances, checkpoints, events.
    pub persistence: std::sync::Arc<dyn runtara_core::persistence::Persistence>,
    /// Observes instance events (step counts and the like).
    pub event_observer:
        Option<std::sync::Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>>,
    /// The native services every run reaches.
    pub services: HostServices,
    /// Where workflow artifacts are kept: a launch names its workflow by
    /// digest and the runner reads it from here.
    pub artifacts: std::sync::Arc<dyn runtara_artifact_store::ArtifactStore>,
}

/// Builds the workflow runner from its parts: a [`ProviderRunner`] over the
/// executors (`runtara-runner-executor`), or a host's own.
pub type RunnerFactory =
    std::sync::Arc<dyn Fn(RunnerParts) -> Result<std::sync::Arc<dyn Runner>> + Send + Sync>;
