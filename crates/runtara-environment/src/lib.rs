// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara Environment - Instance Lifecycle Management
//!
//! This crate provides the control plane for managing workflow instances.
//! It handles image registration, instance lifecycle, workflow execution,
//! and wake scheduling for durable sleeps.
//!
//! # A library, not a service
//!
//! Environment is transport-free: no listener, no binary, no wire format.
//! Its protocol is a set of async functions in [`handlers`] over a shared
//! [`handlers::EnvironmentHandlerState`], and [`runtime::EnvironmentRuntime`]
//! owns the background workers — the wake scheduler, the launch dispatcher,
//! the heartbeat monitor and the cleanup trio — and nothing else.
//!
//! `runtara-server` is the only consumer. It embeds `EnvironmentRuntime` in
//! the same process, on the same tokio runtime and the same connection pool,
//! and calls the [`handlers`] functions directly.
//!
//! # Architecture
//!
//! ```text
//!                        runtara-server (the only host)
//!                                    │
//!                    calls handlers:: functions in-process
//!                                    │
//!                                    ▼
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                   runtara-environment (this crate)                      │
//! │                                                                         │
//! │   ┌───────────┐  ┌───────────┐  ┌────────────┐  ┌──────────────────┐    │
//! │   │   Image   │  │ Instance  │  │   Launch   │  │ Wake scheduler + │    │
//! │   │ registry  │  │ lifecycle │  │   queue    │  │ cleanup workers  │    │
//! │   └───────────┘  └───────────┘  └─────┬──────┘  └──────────────────┘    │
//! └───────────────────────────────────────┼─────────────────────────────────┘
//!            │                            │ hands one generation to
//!            │ Arc<dyn Persistence>       ▼ the runner
//!            │                  ┌──────────────────────────┐
//!            │                  │  ProviderRunner          │
//!            │                  │  (places each run on a   │
//!            │                  │   runner elsewhere)      │
//!            │                  └────────────┬─────────────┘
//!            │                               │ the workflow API, served
//!            │                               ▼ over the run channel
//!            │                  ┌──────────────────────────┐
//!            ├─────────────────►│      runtara-core        │
//!            │                  └────────────┬─────────────┘
//!            ▼                               ▼
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                              PostgreSQL                                 │
//! │        images · instances · instance_launches · container_registry      │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Operations
//!
//! Images: register (single-frame or streamed), list, get, delete.
//!
//! Instances: start, stop with a grace period, resume, query status, list,
//! count by status. Cancel/pause/resume signals are written to Core, which
//! stores them for the running instance to consume at its next checkpoint.
//!
//! Reads served on Core's behalf: checkpoints, events, step summaries, scope
//! ancestors and per-tenant metrics.
//!
//! # Runner
//!
//! No workflow runs in this process. `ProviderRunner` places each run with a
//! provider: `runtara-runner-executor`'s executors (one sandboxed
//! `runtara-run` process per run), or a host's own (a VM per run). Runs reach
//! the workflow API over the run channel. `MockRunner` exists for tests. The
//! `runner::Runner` trait keeps that seam.
//!
//! # Instance Status State Machine
//!
//! ```text
//!                     ┌─────────┐
//!                     │ PENDING │
//!                     └────┬────┘
//!                          │ register
//!                          ▼
//!                     ┌─────────┐
//!          ┌──────────│ RUNNING │──────────┐
//!          │          └────┬────┘          │
//!          │               │               │
//!     pause│          sleep│          cancel
//!          │               │               │
//!          ▼               ▼               ▼
//!     ┌──────────┐   ┌──────────┐   ┌───────────┐
//!     │SUSPENDED │   │SUSPENDED │   │ CANCELLED │
//!     └────┬─────┘   └────┬─────┘   └───────────┘
//!          │               │
//!     resume│          wake│
//!          │               │
//!          └───────┬───────┘
//!                  │
//!                  ▼
//!             ┌─────────┐
//!             │ RUNNING │──────────┬──────────┐
//!             └─────────┘          │          │
//!                             complete      fail
//!                                  │          │
//!                                  ▼          ▼
//!                            ┌───────────┐ ┌────────┐
//!                            │ COMPLETED │ │ FAILED │
//!                            └───────────┘ └────────┘
//! ```
//!
//! # Configuration
//!
//! A host supplies the pool, the runner, the persistence layer, the data
//! directory and the execution-timeout policy through
//! [`runtime::EnvironmentRuntimeBuilder`]. Everything the builder does not
//! name is read from the process environment, and the two do not overlap: a
//! builder setter always wins over an environment variable for the same
//! setting, because the variables below are only consulted while constructing
//! the default the setter replaces.
//!
//! Wake scheduler (read at `EnvironmentRuntimeBuilder::default()`, each
//! overridable by the matching setter): `RUNTARA_WAKE_POLL_INTERVAL_MS`,
//! `RUNTARA_WAKE_BATCH_SIZE`, `RUNTARA_WAKE_CONCURRENCY`,
//! `RUNTARA_WAKE_CLAIM_LEASE_SECS`.
//!
//! Runner: built by the host ([`runner::RunnerFactory`]); this crate reads no
//! runner setting of its own.
//!
//! Background workers: the `RUNTARA_{RUN_DIR,DB,IMAGE}_CLEANUP_*` families,
//! `RUNTARA_EVENT_DEBUG_RETENTION_HOURS`, `RUNTARA_AUTO_RECOVER` and
//! `RUNTARA_MAX_AUTO_RESTARTS`.
//!
//! Two rules cover all of the above, and both live in [`config`]. Every
//! `*_ENABLED` switch and `RUNTARA_AUTO_RECOVER` go through
//! [`config::parse_enabled`], so all of them answer to
//! `false`/`0`/`no`/`off`/`disabled` and default to on. Every interval, batch
//! size, age, timeout and concurrency goes through the positive-only rule, so a
//! value that is zero, negative or unparseable leaves the documented default in
//! place instead of being obeyed — see `config::positive_or_default` for why
//! obeying a zero is the worse of the two.
//!
//! `RUNTARA_EVENT_DEBUG_RETENTION_HOURS` is the deliberate exception: zero
//! means "do not sweep" there, and it says so.
//!
//! Two of the variables above are read and then have no effect, which is
//! worth knowing before setting one and expecting something to change.
//! (An execution is bounded by [`execution_timeout::ExecutionTimeoutPolicy`],
//! built by the server from its own configuration.)
//! `RUNTARA_RUN_DIR_CLEANUP_POLL_INTERVAL_SECS` and
//! `RUNTARA_RUN_DIR_CLEANUP_MAX_AGE_DAYS` are parsed and then overwritten:
//! `runtime::EnvironmentRuntimeConfig::start` replaces both fields with builder
//! values that no caller sets, so the run-directory worker always runs on the
//! builder's hour and three days. That worker's `_ENABLED` flag is not
//! overwritten and does take effect. Both are long-standing and none is
//! settled here; each is a question about the contract it belongs to rather
//! than about how settings are parsed.
//!
//! Nothing outside `config::ProcessEnv` reads the process environment. That is
//! what lets a `from_env` constructor be tested against supplied values rather
//! than against global state every other test in the binary shares.
//!
//! # Modules
//!
//! - [`handlers`]: the protocol — lifecycle operations and Core-backed reads
//! - [`launch_queue`] / [`launch_dispatcher`]: the durable launch generation
//!   state machine, and the only worker that hands one to a runner
//! - [`runner`]: the in-process wasmtime execution backend and its trait
//! - [`runtime_host`]: guest host imports, served straight from persistence
//! - [`instance_repository`] / [`image_registry`] / [`container_registry`]:
//!   PostgreSQL access, each owning the table it reads and writes
//! - [`wake_scheduler`] / [`heartbeat_monitor`] / [`recovery`]: reconcilers
//! - [`cleanup_worker`] / [`db_cleanup_worker`] / [`image_cleanup_worker`]:
//!   retention
//! - [`runtime`]: the builder that starts and drains all of the above

#![deny(missing_docs)]

/// Database migrations for runtara-environment.
///
/// Environment extends runtara-core's schema. Calling `migrations::run()` will
/// apply both core and environment migrations in the correct order.
///
/// ```ignore
/// use runtara_environment::migrations;
///
/// let pool = PgPool::connect(&database_url).await?;
/// migrations::run(&pool).await?;
/// ```
pub mod migrations;

/// Typed, bounded active-execution timeout policy.
pub mod execution_timeout;

/// Raw SQL behind the repositories.
///
/// Crate-private: callers go through the module that owns the table —
/// [`instance_repository`], [`image_registry`], [`container_registry`] — so a
/// query is reachable only where its invariants are.
pub(crate) mod db;

/// Durable queue state and transactions for runner launch generations.
pub mod launch_queue;

/// Background dispatcher for durable runner launch generations.
pub mod launch_dispatcher;

/// Error types for Environment operations.
pub mod error;

/// Environment protocol request handlers.
pub mod handlers;

/// Image storage and retrieval.
pub mod image_registry;

/// Running container tracking and management.
pub mod container_registry;

/// The instance columns Environment owns, and the only place it writes them.
pub mod instance_repository;

/// Narrow, capped instance reads for the control service.
pub mod control_reads;

/// Hand-offs: runs a space's workflows started in another space.
pub mod handoff;

/// Materialized per-instance, per-model AI token usage ledger and rollups.
pub mod ai_usage;

pub mod operations;
/// Removing a workflow's records: a label's next generation.
pub mod record_removal;

/// Queries over one workflow's runs: filters, groups and aggregates by
/// run columns and paths into state.
pub mod run_query;
/// Moving a parked run onto another version of its workflow.
pub mod run_upgrade;
/// Moving a workflow's parked runs in the background.
pub mod run_upgrade_jobs;
/// Filters over a run's published state.
pub mod state_filter;

/// In-process WASM execution backend.
pub mod runner;

/// The host's side of a guest's outbound HTTP: a connection's request through
/// seal, pinned to its base URL and rate-limited, and a public one guarded
/// against private addresses.
pub mod outbound_http;

/// The workflow event vocabulary handed to `runtara-core` per query.
pub mod step_vocabulary;

/// Durable sleep wake scheduling.
pub mod wake_scheduler;

/// Whose work this process claims.
pub mod claim_scope;

/// Pure configuration parsing shared by environment and server callers.
pub mod config;

/// The shutdown-aware polling loop the periodic workers share.
pub(crate) mod periodic;

/// Background worker for cleaning up old run directories.
pub mod cleanup_worker;

/// Background worker for garbage-collecting expired `BlobRef` objects.
pub mod blob_gc_worker;
/// Background worker for cleaning up old database records.
pub mod db_cleanup_worker;
pub mod metrics;
pub mod pipeline_metrics;

/// Background worker for cleaning up unused images.
pub mod image_cleanup_worker;

/// Background worker for detecting and failing stale instances.
pub mod heartbeat_monitor;

/// Whole-run ownership retained from the durable launch queue.
pub mod execution_lease;
/// Runs blocked in an in-process wait on this host.
pub mod in_process_waits;
mod nested_guard;
mod observed_exit;

/// Automatic recovery of instances killed by an Environment restart.
pub mod recovery;

/// Embeddable runtime for runtara-environment.
pub mod runtime;

/// Persistence-backed implementation of the component host's `RuntimeHost` —
/// the native replacement for the composed guest runtime's HTTP loopback.
pub mod runtime_host;

/// Content-addressed artifact storage: images name their workflow artifact by
/// digest and runners read it from the store.
pub use runtara_artifact_store as artifacts;
/// The workflow API served to runs, which lives in the component host.
pub use runtara_component_host::api_launches as workflow_api;
/// Workflow API idempotency receipts in the runtime database.
pub mod workflow_api_receipts;

/// Shared Postgres fixtures for this crate's database-backed unit tests.
#[cfg(all(test, feature = "db-integration-tests"))]
pub(crate) mod test_support;

pub use error::Error;

mod core_types;
