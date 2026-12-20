// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! runtara-server's integration tests, as modules of one test binary.
//!
//! One binary links the server once instead of once per file. Run a module
//! with a filter, e.g. `cargo test -p runtara-server --features
//! db-integration-tests --test it tenants::`. A module that needs a live
//! service is gated by the marker feature that names it; each fails closed
//! when the feature is on and the service is not there.
//!
//! Tests here share one process: what one sets process-wide (the server
//! configuration, environment variables) the others see. A test that must
//! configure the process for itself belongs in a binary of its own (see
//! `[[test]]` in Cargo.toml).

#[cfg(feature = "db-integration-tests")]
mod support;

// No service needed.
mod build_metadata;
mod jwks_recovery;
mod migration_versions_test;
mod oidc_provider;
mod runtime_types;

// Postgres (`TEST_RUNTARA_SERVER_DATABASE_URL`, and for the runtime schema
// `TEST_RUNTARA_DATABASE_URL`).
#[cfg(feature = "db-integration-tests")]
mod ai_agent_harness;
#[cfg(feature = "db-integration-tests")]
mod api_keys;
#[cfg(feature = "db-integration-tests")]
mod audit_events;
#[cfg(feature = "db-integration-tests")]
mod authz_ownership;
#[cfg(feature = "db-integration-tests")]
mod compilation_failure_terminality;
#[cfg(feature = "db-integration-tests")]
mod current_version_rule;
#[cfg(feature = "db-integration-tests")]
mod execution_outbox_test;
#[cfg(feature = "db-integration-tests")]
mod invocation_cleanup_test;
#[cfg(feature = "db-integration-tests")]
mod lisp_source_gate;
#[cfg(feature = "db-integration-tests")]
mod managed_actions;
#[cfg(feature = "db-integration-tests")]
mod members;
#[cfg(feature = "db-integration-tests")]
mod tenant_row_security;
#[cfg(feature = "db-integration-tests")]
mod tenants;
#[cfg(feature = "db-integration-tests")]
mod termination_reason_enum;
#[cfg(feature = "db-integration-tests")]
mod trigger_address;
#[cfg(feature = "db-integration-tests")]
mod workflow_placement;
#[cfg(feature = "db-integration-tests")]
mod workflow_trigger_cleanup;
#[cfg(feature = "db-integration-tests")]
mod workspace_spaces_onboarding;

// Valkey (`VALKEY_HOST`, `VALKEY_PORT`).
#[cfg(feature = "valkey-integration-tests")]
mod shared_valkey;
#[cfg(feature = "valkey-integration-tests")]
mod valkey_auth;

// Postgres and Valkey.
#[cfg(all(feature = "db-integration-tests", feature = "valkey-integration-tests"))]
mod peers;

// A TLS-only Valkey: scripts/test-valkey-tls.sh.
#[cfg(feature = "valkey-tls-integration-tests")]
mod valkey_tls;
