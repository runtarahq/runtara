// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runner trait definitions.
//!
//! Defines the abstract interface for instance runners.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::any::Any;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{Notify, watch};

/// Errors from runner operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RunnerError {
    /// Binary executable was not found.
    #[error("Binary not found: {0}")]
    BinaryNotFound(String),

    /// The workflow guest failed to start.
    #[error("Start failed: {0}")]
    StartFailed(String),

    /// No runner capacity is available right now.
    ///
    /// Callers that own a durable queue must return the launch to that queue
    /// rather than await a semaphore permit in a request or worker task.
    #[error("Runner capacity unavailable")]
    CapacityUnavailable,

    /// No independently bounded preparation capacity is available right now.
    ///
    /// Preparation (artifact validation, component compilation, and linking)
    /// must never wait while holding a run permit. Durable dispatchers return
    /// this condition to PostgreSQL and retry it there instead of accumulating
    /// local compiler waiters.
    #[error("Preparation capacity unavailable")]
    PreparationCapacityUnavailable,

    /// A cancellable preparation operation exceeded its durable lease-derived
    /// deadline. The dispatcher returns this incarnation to the durable queue
    /// rather than treating a slow database/filesystem operation as a guest
    /// execution failure.
    #[error("Preparation timed out: {0}")]
    PreparationTimedOut(String),

    /// Other error.
    #[error("Other: {0}")]
    Other(String),
}

/// Result type for runner operations.
pub type Result<T> = std::result::Result<T, RunnerError>;

/// Opaque result of preparing a launch before a runner permit is acquired.
///
/// The production runner stores a verified, linked component in this token.
/// Keeping the payload private means the durable dispatcher can carry it
/// between the preparation and start-gated handoff phases without learning
/// about wasmtime types. The token is deliberately consumed by
/// [`Runner::try_launch_prepared_detached`]: a failed handoff drops its
/// preparation reservation rather than retaining an unbounded in-memory
/// cache of compiled artifacts.
pub struct PreparedLaunch {
    launch_id: String,
    payload: Box<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for PreparedLaunch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedLaunch")
            .field("launch_id", &self.launch_id)
            .finish_non_exhaustive()
    }
}

impl PreparedLaunch {
    /// Build a passthrough token for runners whose preparation is a no-op.
    pub fn passthrough(launch_id: impl Into<String>) -> Self {
        Self {
            launch_id: launch_id.into(),
            payload: Box::new(()),
        }
    }

    /// Wrap an implementation-specific prepared artifact.
    pub(crate) fn new<T>(launch_id: impl Into<String>, payload: T) -> Self
    where
        T: Any + Send + Sync,
    {
        Self {
            launch_id: launch_id.into(),
            payload: Box::new(payload),
        }
    }

    /// Identifier this preparation belongs to.
    pub fn launch_id(&self) -> &str {
        &self.launch_id
    }

    /// Whether preparation was a no-op, so discarding this token costs nothing.
    ///
    /// [`Self::passthrough`] boxes a unit payload; [`Self::new`] boxes real
    /// work — a compiled component, a held preparation permit. That difference
    /// is what makes the default [`Runner::try_launch_prepared_detached`] safe
    /// for one and wrong for the other.
    pub fn is_passthrough(&self) -> bool {
        self.payload.downcast_ref::<()>().is_some()
    }

    /// Take an implementation-specific payload back out of this token.
    pub(crate) fn take<T>(self) -> Result<T>
    where
        T: Any + Send + Sync,
    {
        self.payload
            .downcast::<T>()
            .map(|payload| *payload)
            .map_err(|_| {
                RunnerError::StartFailed(
                    "prepared launch was passed to a different runner implementation".to_string(),
                )
            })
    }
}

/// Result of waiting for a supervisor-owned launch gate.
///
/// A detached runner may reserve a bounded run slot before its owner has
/// finished installing durable ownership.  It must not execute guest code in
/// that interval: the gate makes the handoff explicit, and its deadline makes
/// a process loss during handoff self-releasing rather than a leaked permit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartGateOutcome {
    /// The runner durably confirmed its handoff and may begin guest work.
    Opened,
    /// The supervisor rejected the handoff before guest work began.
    Cancelled,
    /// The supervisor did not open the gate, or the runner did not confirm its
    /// handoff, before the absolute handoff deadline.
    TimedOut,
    /// The runner reached the gate but could not durably confirm its handoff.
    ///
    /// The durable marker deliberately remains in place in this case, so
    /// queue recovery can terminalize the generation without a guest running.
    ConfirmationFailed,
}

/// Durable confirmation performed by the runner at the guest-execution
/// boundary.
///
/// The dispatcher can open an in-memory [`StartGate`] after it records the
/// running generation, but that is not permission to load guest code. The
/// runner invokes this hook immediately before guest instantiation. A process
/// loss before that point therefore leaves the durable gate marker intact for
/// recovery.
#[async_trait]
pub trait StartGateConfirmation: Send + Sync {
    /// Confirm that the runner is crossing the durable guest-execution gate.
    async fn confirm(&self) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartGateState {
    Pending,
    Opened,
    Cancelled,
}

/// A one-way gate between a generation supervisor and a detached runner task.
///
/// The gate starts closed. Only one of [`Self::open`], [`Self::cancel`], or the
/// absolute deadline may win; once it has a terminal outcome it cannot be
/// reopened. The state sits behind a mutex so an expiry racing the supervisor
/// cannot overwrite a successful open (or vice versa), while a watch channel
/// makes the runner's wait cancel-safe without polling.
#[derive(Clone)]
pub struct StartGate {
    state: Arc<Mutex<StartGateState>>,
    updates: watch::Sender<StartGateState>,
    confirmation: Option<Arc<dyn StartGateConfirmation>>,
    confirmation_started: Arc<Mutex<bool>>,
    confirmation_updates: watch::Sender<Option<StartGateOutcome>>,
    deadline: tokio::time::Instant,
    root_lease: Arc<std::sync::OnceLock<runtara_core::persistence::invocations::InvocationLease>>,
}

impl std::fmt::Debug for StartGate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StartGate")
            .field("state", &self.state())
            .field("deadline", &self.deadline)
            .finish()
    }
}

impl StartGate {
    /// Build a closed gate whose owner must decide before `handoff_timeout`.
    pub fn new(handoff_timeout: Duration) -> Self {
        Self::until(tokio::time::Instant::now() + handoff_timeout)
    }

    /// Build a closed gate with an explicit monotonic deadline.
    pub fn until(deadline: tokio::time::Instant) -> Self {
        let (updates, _) = watch::channel(StartGateState::Pending);
        let (confirmation_updates, _) = watch::channel(None);
        Self {
            state: Arc::new(Mutex::new(StartGateState::Pending)),
            updates,
            confirmation: None,
            confirmation_started: Arc::new(Mutex::new(false)),
            confirmation_updates,
            deadline,
            root_lease: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Hand the runner the root lease the supervisor claimed when it promoted
    /// this generation to `running`. Bind before [`Self::open`]: the runner
    /// reads it once the gate opens and presents it on every durable write.
    /// Returns `false` if a different lease is already bound.
    pub fn bind_root_lease(
        &self,
        lease: runtara_core::persistence::invocations::InvocationLease,
    ) -> bool {
        match self.root_lease.set(lease) {
            Ok(()) => true,
            Err(lease) => self.root_lease.get() == Some(&lease),
        }
    }

    /// The root lease bound by the supervisor, if any.
    pub fn root_lease(&self) -> Option<runtara_core::persistence::invocations::InvocationLease> {
        self.root_lease.get().cloned()
    }

    /// Require a runner-owned durable confirmation before guest preparation.
    ///
    /// This is intentionally configured by the durable dispatcher and invoked
    /// only by [`Self::wait_and_confirm`], which the runner calls at its
    /// last safe boundary before loading the guest.
    pub fn with_confirmation(mut self, confirmation: Arc<dyn StartGateConfirmation>) -> Self {
        self.confirmation = Some(confirmation);
        self
    }

    /// The absolute monotonic deadline at which a still-closed gate expires.
    pub fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    /// Allow the runner to attempt its durable guest-execution handoff.
    ///
    /// A gate with [`Self::with_confirmation`] does not permit guest execution
    /// until the runner calls [`Self::wait_and_confirm`] and that confirmation
    /// succeeds. Returns `false` when cancellation or timeout already won the
    /// handoff.
    pub fn open(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *state != StartGateState::Pending {
            return false;
        }
        // `wait()` may not have polled precisely at the deadline yet. Do not
        // let a delayed supervisor turn that scheduling gap into a late guest
        // start after durable lease recovery became legal.
        if tokio::time::Instant::now() >= self.deadline {
            *state = StartGateState::Cancelled;
            self.updates.send_replace(StartGateState::Cancelled);
            return false;
        }
        *state = StartGateState::Opened;
        self.updates.send_replace(StartGateState::Opened);
        true
    }

    /// Prevent guest execution exactly once.
    ///
    /// Returns `false` when the gate is already open or cancelled.
    pub fn cancel(&self) -> bool {
        self.transition(StartGateState::Cancelled)
    }

    /// Wait until the owner opens or cancels the gate, or its deadline passes.
    ///
    /// If expiry wins it atomically cancels the gate before returning, so a
    /// delayed supervisor cannot later start the old generation.
    pub async fn wait(&self) -> StartGateOutcome {
        let mut updates = self.updates.subscribe();
        loop {
            match *updates.borrow_and_update() {
                StartGateState::Opened => return StartGateOutcome::Opened,
                StartGateState::Cancelled => return StartGateOutcome::Cancelled,
                StartGateState::Pending => {}
            }

            tokio::select! {
                changed = updates.changed() => {
                    // The sender belongs to the gate itself, so a closed
                    // channel can only happen while all gate owners are being
                    // dropped. Treat it as a cancellation rather than letting
                    // a runner retain a permit indefinitely.
                    if changed.is_err() {
                        return StartGateOutcome::Cancelled;
                    }
                }
                _ = tokio::time::sleep_until(self.deadline) => {
                    if self.cancel() {
                        return StartGateOutcome::TimedOut;
                    }
                }
            }
        }
    }

    /// Wait at the runner's guest-execution boundary and durably confirm it.
    ///
    /// This must be used by the runner immediately before it loads or invokes
    /// a guest. It is intentionally separate from [`Self::wait`], so a
    /// monitor cannot clear a durable marker merely because it was scheduled
    /// before the runner reached that boundary.
    pub async fn wait_and_confirm(&self) -> StartGateOutcome {
        let outcome = self.wait().await;
        if outcome != StartGateOutcome::Opened {
            return outcome;
        }
        let Some(confirmation) = self.confirmation.as_ref().cloned() else {
            return StartGateOutcome::Opened;
        };

        let should_confirm = {
            let mut started = self
                .confirmation_started
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *started {
                false
            } else {
                *started = true;
                true
            }
        };
        if should_confirm {
            // Confirmation performs a database round trip. It must share the
            // handoff's absolute deadline: otherwise a stalled pool or
            // network can leave a detached runner holding a scarce run slot
            // forever after the durable generation is eligible for recovery.
            let outcome = match tokio::time::timeout_at(self.deadline, confirmation.confirm()).await
            {
                Ok(Ok(())) => StartGateOutcome::Opened,
                Ok(Err(_)) => StartGateOutcome::ConfirmationFailed,
                Err(_) => StartGateOutcome::TimedOut,
            };
            self.confirmation_updates.send_replace(Some(outcome));
        }

        self.wait_for_runner_confirmation().await
    }

    /// The runner will not start this generation's guest: where it runs
    /// refused it, so there is nothing to confirm. A monitor waiting for the
    /// confirmation learns so at once rather than at the deadline, and reads
    /// the runner's exit report for why. It does nothing once a confirmation
    /// has begun.
    pub fn decline(&self) {
        let mut started = self
            .confirmation_started
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*started {
            *started = true;
            self.confirmation_updates
                .send_replace(Some(StartGateOutcome::ConfirmationFailed));
        }
    }

    /// Wait for the runner's durable confirmation after the gate opens.
    ///
    /// Monitors use this rather than [`Self::wait_and_confirm`]: only the
    /// runner is allowed to clear the durable marker. If the runner never
    /// reaches its boundary, this returns at the same absolute deadline and
    /// leaves the marker for durable recovery.
    pub async fn wait_for_runner_confirmation(&self) -> StartGateOutcome {
        let outcome = self.wait().await;
        if outcome != StartGateOutcome::Opened || self.confirmation.is_none() {
            return outcome;
        }

        let mut updates = self.confirmation_updates.subscribe();
        loop {
            if let Some(outcome) = *updates.borrow_and_update() {
                return outcome;
            }
            tokio::select! {
                changed = updates.changed() => {
                    if changed.is_err() {
                        return StartGateOutcome::ConfirmationFailed;
                    }
                }
                _ = tokio::time::sleep_until(self.deadline) => {
                    // `select!` may choose the timer when the sender's
                    // `Opened` update became ready in the same poll. Read
                    // once more before declaring the durable handoff lost;
                    // otherwise a monitor could stop a just-confirmed guest.
                    if let Some(outcome) = *updates.borrow_and_update() {
                        return outcome;
                    }
                    return StartGateOutcome::TimedOut;
                }
            }
        }
    }

    fn state(&self) -> StartGateState {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn transition(&self, next: StartGateState) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *state != StartGateState::Pending {
            return false;
        }
        *state = next;
        self.updates.send_replace(next);
        true
    }
}

/// A workflow compile for a compiler placed as a guest
/// ([`Runner::compile_elsewhere`]).
pub struct CompileElsewhere {
    /// Whose workflow it is.
    pub tenant_id: String,
    /// The compiler, in the artifact store: a WASI command that compiles
    /// one request over the workflow API (`runtara-compile-guest`).
    pub compiler: runtara_artifact_store::Digest,
    /// The compile request, as the compiler reads it.
    pub request: Vec<u8>,
    /// The files the compiler may fetch, each by its SHA-256.
    pub components: std::collections::BTreeMap<String, std::path::PathBuf>,
    /// The compiler's memory.
    pub memory_bytes: u64,
    /// How long it may take, from when it is placed.
    pub timeout: Duration,
}

/// One ephemeral call (an agent capability test or WASM REPL eval), to be run
/// as a guest with no durable run behind it ([`Runner::test_elsewhere`]).
pub struct TestElsewhere {
    /// Who is testing.
    pub tenant_id: String,
    /// The guest, in the artifact store.
    pub artifact: runtara_artifact_store::Digest,
    /// Its input, as a run's.
    pub input: Vec<u8>,
    /// Whether the call may read the tenant's runs, as a test of the control
    /// agent does.
    pub acts_for_tenant: bool,
    /// The guest's memory.
    pub memory_bytes: u64,
    /// How long it may take, from when it is placed.
    pub timeout: Duration,
    /// Optional initial in-memory workflow state map (`wf/get-state` / `wf/set-state`).
    pub initial_state: Option<serde_json::Map<String, serde_json::Value>>,
    /// Run it as a dry run ([`DryRunSetup`]): `artifact` is the artifact a
    /// real run runs, and its host says it is a dry run. Its agent calls,
    /// signals and actions are answered from the mocks, its waits end at once
    /// on a virtual clock, and it is invoked again after each park until it
    /// completes or fails. `None` for an ordinary test or REPL eval.
    pub dry_run: Option<DryRunSetup>,
}

/// One guest placed by [`Runner::run_hosted`].
pub struct HostedRun {
    /// The tenant it runs for.
    pub tenant_id: String,
    /// The instance its runtime answers for.
    pub instance_id: String,
    /// The workflow, in the runner's artifact store.
    pub artifact: runtara_artifact_store::Digest,
    /// What `GET /v1/run/input` answers.
    pub input: Vec<u8>,
    /// What answers the guest's workflow API calls.
    pub runtime: std::sync::Arc<dyn runtara_component_host::runtime_host::RuntimeHost>,
    /// How the launch started (`start`, `wake`, `resume`).
    pub launch_kind: String,
    /// The guest's linear memory.
    pub memory_bytes: u64,
    /// How long it may run.
    pub timeout: Duration,
}

/// One capability's schemas and side-effect flag, for a dry run.
pub use runtara_component_host::dry_run::DryRunCapability;
/// One dry run: its mocks, clock and what it knows of capabilities.
pub use runtara_component_host::dry_run::DryRunSetup;
/// One effect a dry run answered or passed.
pub use runtara_component_host::dry_run::DryRunTraceEntry;
/// How a dry run answers what it was not given a mock for.
pub use runtara_component_host::dry_run::UnmockedMode;

/// The code of a dry run that kept parking after every wait was ended.
pub const DRY_RUN_PARKED: &str = "DRY_RUN_PARKED";
/// How many times a dry run is invoked again after it parks.
pub const DRY_RUN_MAX_ROUNDS: u64 = 1_000;

/// What a test or ephemeral REPL eval placed as a guest ended with.
#[derive(Debug)]
pub enum TestedElsewhere {
    /// It returned: its output, optional updated ephemeral state, and any captured events.
    Completed {
        /// Serialized JSON output bytes returned by the guest workflow.
        output: Vec<u8>,
        /// Updated in-memory workflow state snapshot if the guest modified or carried state.
        state: Option<serde_json::Map<String, serde_json::Value>>,
        /// The custom events `(event_type, payload)` it reported: each step's
        /// `step_debug_start` / `step_debug_end`, among others.
        events: Vec<(String, Vec<u8>)>,
        /// What a dry run answered or passed, in order; empty otherwise.
        dry_run_trace: Vec<DryRunTraceEntry>,
    },
    /// It failed.
    Failed {
        /// The error's code.
        code: String,
        /// What it says.
        message: String,
        /// What a dry run answered or passed before it failed; empty
        /// otherwise.
        dry_run_trace: Vec<DryRunTraceEntry>,
    },
}

/// What one invocation of a dry run ended with, for [`DryRunRounds`].
#[derive(Debug)]
pub enum DryRunRound {
    /// It returned its output.
    Completed(Vec<u8>),
    /// It failed with this code and message.
    Failed {
        /// The error's code.
        code: String,
        /// What it says.
        message: String,
    },
    /// It parked: invoke it again once the clock reaches the latest of
    /// `deadlines`. One that waits on other runs (`instances`) cannot go on.
    Parked {
        /// The `at` deadlines it parked on.
        deadlines: Vec<u64>,
        /// Whether it waits on other runs.
        waits_on_instances: bool,
    },
}

/// Drives a dry run to its end: after each park its waits are ended at once
/// on the virtual clock, and it is invoked again, as the wake scheduler would
/// have, with what it kept (its checkpoints) in its runtime.
pub struct DryRunRounds {
    host: std::sync::Arc<runtara_component_host::dry_run::DryRunHost>,
    rounds: u64,
}

impl DryRunRounds {
    /// The rounds of the dry run whose runtime is `host`.
    pub fn new(host: std::sync::Arc<runtara_component_host::dry_run::DryRunHost>) -> Self {
        Self { host, rounds: 0 }
    }

    /// What to do after an invocation ended with `round`: `Ok(None)` to
    /// invoke it again, else how the test ended.
    pub fn after(&mut self, round: DryRunRound) -> Option<TestedElsewhere> {
        let trace = || self.host.trace();
        // A failure of the dry run's own (no mock, a bad mock) says more
        // than the trap or failure it caused in the guest.
        if let Some(failure) = self.host.failure() {
            return Some(TestedElsewhere::Failed {
                code: failure.code,
                message: failure.message,
                dry_run_trace: trace(),
            });
        }
        match round {
            DryRunRound::Completed(output) => Some(TestedElsewhere::Completed {
                output,
                state: self.host.state_snapshot(),
                events: self.host.take_events(),
                dry_run_trace: trace(),
            }),
            DryRunRound::Failed { code, message } => Some(TestedElsewhere::Failed {
                code,
                message,
                dry_run_trace: trace(),
            }),
            DryRunRound::Parked {
                deadlines,
                waits_on_instances,
            } => {
                self.rounds += 1;
                if waits_on_instances || self.rounds > DRY_RUN_MAX_ROUNDS {
                    return Some(TestedElsewhere::Failed {
                        code: DRY_RUN_PARKED.into(),
                        message: if waits_on_instances {
                            "the dry run waits on other runs, which it does not start".into()
                        } else {
                            format!(
                                "the dry run parked again after {DRY_RUN_MAX_ROUNDS} invocations"
                            )
                        },
                        dry_run_trace: trace(),
                    });
                }
                for deadline in deadlines {
                    self.host.advance_clock_to(deadline);
                }
                self.host.next_round();
                None
            }
        }
    }
}

/// What a compiler placed as a guest answered. Input to whoever asked: it is
/// what a guest said.
#[derive(Debug)]
pub struct CompiledElsewhere {
    /// The outcome it posted.
    pub outcome: Vec<u8>,
    /// The composed component it handed back, if it did.
    pub made: Option<Vec<u8>>,
}

/// Options for launching an instance.
///
/// This is a launch spec and may carry secrets (the guest environment, the
/// run's input), so its `Debug` names those fields without their values.
#[derive(Clone)]
pub struct LaunchOptions {
    /// Immutable identifier for this physical launch attempt.
    ///
    /// An instance may park and later resume several times.  Each attempt needs
    /// a distinct owner so stale task cleanup, monitor results, and cancellation
    /// can never affect a newer attempt of the same durable instance.
    pub launch_id: String,
    /// Instance ID (UUID)
    pub instance_id: String,
    /// Tenant ID
    pub tenant_id: String,
    /// Digest of the image's composed `workflow.wasm` in the artifact store.
    /// The runner fetches it from its store, and refuses bytes whose digest
    /// differs or a component without the workflow entry.
    pub workflow_digest: runtara_artifact_store::Digest,
    /// Durable preparation claim incarnation, when this came from the launch
    /// queue. It distinguishes an old timed-out compiler from a later claim
    /// with the same launch id and dispatcher owner.
    pub preparation_attempt: Option<i32>,
    /// Absolute local deadline derived from the durable preparation lease.
    ///
    /// Cancellable Core/database/filesystem futures must observe this. Native
    /// blocking compiler/file tasks intentionally retain their preparation
    /// permit until they really end; cancelling only their join handle would
    /// falsely free capacity while they still consume host resources.
    pub preparation_deadline: Option<tokio::time::Instant>,
    /// Input data for the instance
    pub input: Value,
    /// Execution timeout
    pub timeout: Duration,
    /// Checkpoint ID to resume from (for wakes/resumes)
    pub checkpoint_id: Option<String>,
    /// Custom environment variables (applied after system vars, can override)
    pub env: std::collections::HashMap<String, String>,
    /// The instance's enriched input envelope, exactly as it was just written
    /// to the store, for a caller that has the authoritative bytes in hand.
    ///
    /// `None` means "read them back from the store", which is what a wake or a
    /// resume MUST do: their `input` field is a relaunch placeholder, not the
    /// instance's real input, so serving it to the guest would silently change
    /// what a woken workflow sees. Only the first-start path may set this, and
    /// only once `store_instance_input` has actually succeeded.
    pub prepersisted_input: Option<Vec<u8>>,
    /// Which durable launch this is (from the launch queue row). Trusted
    /// calls under an earlier approved pin run only on `Wake` or `Resume`;
    /// callers without a queued launch pass `Start`, the strictest.
    pub launch_kind: crate::launch_queue::LaunchKind,
    /// Optional supervisor gate that must open before the detached task loads
    /// or invokes the guest. Direct/legacy callers leave this unset; durable
    /// dispatchers always provide one.
    pub start_gate: Option<StartGate>,
    /// The workflow's memory setting, in bytes: a cap on the sum of the
    /// guest's linear memories. The runner's own ceiling still applies;
    /// `None` leaves only that ceiling.
    pub memory_limit_bytes: Option<u64>,
}

impl std::fmt::Debug for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        env_keys.sort_unstable();
        f.debug_struct("LaunchOptions")
            .field("launch_id", &self.launch_id)
            .field("instance_id", &self.instance_id)
            .field("tenant_id", &self.tenant_id)
            .field("workflow_digest", &self.workflow_digest)
            .field("preparation_attempt", &self.preparation_attempt)
            .field("preparation_deadline", &self.preparation_deadline)
            .field("input", &"<redacted>")
            .field("timeout", &self.timeout)
            .field("checkpoint_id", &self.checkpoint_id)
            .field("env_keys", &env_keys)
            .field(
                "prepersisted_input",
                &self.prepersisted_input.as_ref().map(|b| b.len()),
            )
            .field("launch_kind", &self.launch_kind)
            .field("start_gate", &self.start_gate.is_some())
            .field("memory_limit_bytes", &self.memory_limit_bytes)
            .finish()
    }
}

/// Handle for a launched instance (detached execution).
#[derive(Debug, Clone)]
pub struct RunnerHandle {
    /// Durable launch queue identity. Pre-start recovery may reuse it for
    /// another physical execution.
    pub launch_id: String,
    /// Opaque identity of this physical execution, unique across runner
    /// handoffs even when `launch_id` is reused. Runner control and monitoring
    /// must use this identity so stale handles cannot target a replacement.
    pub handle_id: String,
    /// Instance ID
    pub instance_id: String,
    /// Tenant ID
    pub tenant_id: String,
    /// When the instance was started
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// Resource metrics sampled while the process is alive.
    pub metrics: Option<std::sync::Arc<tokio::sync::Mutex<ContainerMetrics>>>,
}

/// How an exited run ended, when its durable state cannot say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunExitReport {
    /// The guest exited to suspend durably, but the park did not commit
    /// after retries, so the instance is still `running`. It is resumable:
    /// the monitor hands it to recovery rather than failing it.
    SuspendNotParked {
        /// The last park error.
        error: String,
    },
    /// The guest trapped without posting an outcome; `reason` says why (its
    /// memory limit, for example). The run is a crash with this reason.
    Trapped {
        /// The host's account of the trap.
        reason: String,
    },
    /// The runner lost the executor (its node or its link went away) and
    /// cannot say how the guest ended; it may still be running. The run is
    /// resumable: recovery revokes its lease, so anything the lost executor
    /// still writes is fenced, and relaunches it from its checkpoints.
    Lost {
        /// What the runner observed.
        reason: String,
    },
}

/// Resource metrics collected from the instance execution.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContainerMetrics {
    /// Peak memory usage in bytes
    pub memory_peak_bytes: Option<u64>,
    /// Current memory usage in bytes (at time of collection)
    pub memory_current_bytes: Option<u64>,
    /// Total CPU time in microseconds
    pub cpu_usage_usec: Option<u64>,
}

/// Cancellation token for stopping execution.
pub type CancelToken = Arc<AtomicBool>;

/// Cheap process-local run capacity, read from the operational semaphore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerOccupancy {
    /// Configured concurrency bound.
    pub limit: u64,
    /// Permits currently held.
    pub held: u64,
}

/// Cheap preparation capacity used by the dispatcher to bound claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparationOccupancy {
    /// Configured preparation bound.
    pub limit: u64,
    /// Permits currently held.
    pub held: u64,
}

/// Trait for instance runners.
///
/// Runners are responsible for launching and managing workflow guests.
/// `EmbeddedWasmRunner` is the only production implementation; `MockRunner`
/// backs the tests.
///
/// A launch is two phases: [`Runner::try_prepare_launch`] does the bounded,
/// permit-free work (artifact validation, compilation, reading the persisted
/// input), and [`Runner::try_launch_prepared_detached`] takes a run permit and
/// starts the guest. Database writes (registration, status updates) and reading
/// what the guest reported are the caller's, not the runner's.
#[async_trait]
pub trait Runner: Send + Sync {
    /// Runner type identifier (e.g., "wasm-embedded", "mock")
    fn runner_type(&self) -> &'static str;

    /// Runs one guest of a workflow where this runner runs workflows, its
    /// workflow API answered by a runtime the caller supplies, and reports
    /// how it ended, as a run's launch ends. What drives a workflow under a
    /// runtime of its own (a test of the runtime module, of checkpoints and
    /// suspension) uses it. `None` from a runner that cannot.
    async fn run_hosted(&self, _run: HostedRun) -> Option<runtara_component_host::InvokeRunResult> {
        None
    }

    /// Runs one call of an agent's capability where this runner runs
    /// workflows, with no run behind it: a test of the capability. `None`
    /// from a runner that runs its guests in this process.
    async fn test_elsewhere(
        &self,
        _test: TestElsewhere,
    ) -> Option<std::result::Result<TestedElsewhere, String>> {
        None
    }

    /// Compiles a workflow where this runner runs them: the compiler is
    /// placed as a guest that is given the request and the components it
    /// names, and nothing else. `None` from a runner that runs its guests in
    /// this process, which has nowhere else to place one.
    async fn compile_elsewhere(
        &self,
        _compile: CompileElsewhere,
    ) -> Option<std::result::Result<CompiledElsewhere, String>> {
        None
    }

    /// Offers `tenant`'s workflow `workflow` to wherever this runner runs
    /// guests, ahead of its first run, so that run does not wait for it to
    /// be fetched and made ready there. Best effort: nothing waits on it, and
    /// a runner that runs its guests in this process does nothing.
    async fn prewarm(&self, _tenant: &str, _workflow: &runtara_artifact_store::Digest) {}

    /// Launch an instance without waiting for completion, but only when
    /// runner capacity is immediately available.
    ///
    /// Returns a handle the caller uses to check status or stop the instance;
    /// registering the instance in the database is the caller's job. A full
    /// runner returns [`RunnerError::CapacityUnavailable`] rather than parking
    /// the caller on an in-memory permit waiter, because the callers that
    /// matter own a durable queue and must return the launch to it.
    ///
    /// An implementation that satisfies this by calling
    /// [`Self::try_prepare_launch`] then [`Self::try_launch_prepared_detached`]
    /// MUST also override the latter, whose default delegates back here. A
    /// runner that overrides one and inherits the other recurses forever.
    /// Runners with no preparation phase inherit both defaults and are fine.
    async fn try_launch_detached(&self, options: &LaunchOptions) -> Result<RunnerHandle>;

    /// Prepare an artifact without acquiring a live guest permit.
    ///
    /// Production runners use this for child-owned artifact identity
    /// validation/compilation, parent-side linking, and persisted-input reads.
    /// Durable embedded launches deliberately do not create run directories or
    /// stderr files here: a parent-side filesystem operation can wedge outside
    /// the killable child boundary. The default preserves simple runners and
    /// tests that have no preparation phase; durable dispatchers still carry
    /// the token through the same state-machine fence.
    async fn try_prepare_launch(&self, options: &LaunchOptions) -> Result<PreparedLaunch> {
        Ok(PreparedLaunch::passthrough(&options.launch_id))
    }

    /// Acquire a run permit and start a previously prepared launch.
    ///
    /// Implementations must consume `prepared`; dropping it releases any
    /// preparation reservation on every stale/cancel/error path.
    ///
    /// The default discards the token and delegates to
    /// [`Self::try_launch_detached`], which is correct only for a runner whose
    /// preparation is a no-op — the passthrough token costs nothing to drop.
    /// A real token is refused here rather than dropped: silently discarding a
    /// compiled component and its preparation permit would re-do that work on
    /// the delegated path, doubling preparation pressure precisely when
    /// preparation is the bottleneck, and it would do so without a symptom
    /// anyone could trace back to a missing override.
    async fn try_launch_prepared_detached(
        &self,
        options: &LaunchOptions,
        prepared: PreparedLaunch,
    ) -> Result<RunnerHandle> {
        if prepared.launch_id() != options.launch_id {
            return Err(RunnerError::StartFailed(
                "prepared launch does not match the requested generation".to_string(),
            ));
        }
        if !prepared.is_passthrough() {
            return Err(RunnerError::StartFailed(
                "runner prepared a real launch but does not implement \
                 try_launch_prepared_detached; the default would discard it"
                    .to_string(),
            ));
        }
        drop(prepared);
        self.try_launch_detached(options).await
    }

    /// Check if an instance is still running.
    async fn is_running(&self, handle: &RunnerHandle) -> bool;

    /// Immediately abort the whole running execution.
    async fn stop(&self, handle: &RunnerHandle) -> Result<()>;

    /// Arm whole-execution abort at an absolute monotonic deadline. This does
    /// not deliver cooperative cancellation; the caller uses lifecycle signals.
    /// Repeated requests may shorten but never extend grace. False means this
    /// runner no longer owns the execution. Implementations must not wait here.
    async fn schedule_abort(
        &self,
        _handle: &RunnerHandle,
        _deadline: tokio::time::Instant,
    ) -> Result<bool> {
        Err(RunnerError::Other(
            "runner does not support a cancellation grace deadline".into(),
        ))
    }

    /// Take what the runner learned about how an exited run ended that the
    /// durable state does not show. Taken once, by the monitor that observed
    /// the exit; `None` for an ordinary exit.
    async fn take_exit_report(&self, _handle: &RunnerHandle) -> Option<RunExitReport> {
        None
    }

    /// Collect metrics and cleanup after instance has finished.
    ///
    /// Returns (output, error, metrics).
    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (Option<Value>, Option<String>, ContainerMetrics);

    /// Current occupancy of this runner's concurrency bound, if it has one.
    ///
    /// Defaults to `None` — "this runner does not report occupancy" — which is
    /// distinct from `Some` with a zero `held`, i.e. "nothing is running". A
    /// caller must render the two differently: collapsing an unavailable source
    /// to zero is how a dashboard invents an idle system that is actually
    /// unobserved.
    fn occupancy(&self) -> Option<RunnerOccupancy> {
        None
    }

    /// Current occupancy of the independently bounded preparation pool.
    ///
    /// `None` means this runner does not expose a preparation pool. It is not
    /// interpreted as idle; dispatchers may use their batch bound as
    /// conservative fallback capacity for compatibility runners.
    fn preparation_occupancy(&self) -> Option<PreparationOccupancy> {
        None
    }

    /// Signalled each time a run gives back its slot in [`Self::occupancy`],
    /// so a dispatcher holding launches back for want of a slot claims the
    /// next one at once instead of at its next poll.
    ///
    /// `None` means the runner does not signal; dispatchers then notice freed
    /// slots by polling, as before.
    fn capacity_released(&self) -> Option<Arc<Notify>> {
        None
    }

    /// Wait for the instance to exit, polling with the given interval.
    ///
    /// The default implementation polls [`Runner::is_running`] at `poll_interval`.
    /// Runners that can await their run directly should override it.
    ///
    /// Implementations must be cancel-safe: when the surrounding `select!` drops
    /// this future on a timeout, no resources should leak.
    async fn wait_for_exit(&self, handle: &RunnerHandle, poll_interval: Duration) {
        while self.is_running(handle).await {
            tokio::time::sleep(poll_interval).await;
        }
    }
}

#[cfg(test)]
mod start_gate_tests {
    use super::{Result, StartGate, StartGateConfirmation, StartGateOutcome};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct RecordingConfirmation {
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl StartGateConfirmation for RecordingConfirmation {
        async fn confirm(&self) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct NeverResolvingConfirmation;

    #[async_trait::async_trait]
    impl StartGateConfirmation for NeverResolvingConfirmation {
        async fn confirm(&self) -> Result<()> {
            std::future::pending::<Result<()>>().await
        }
    }

    #[tokio::test]
    async fn gate_opens_exactly_once() {
        let gate = StartGate::new(Duration::from_secs(1));
        let waiter = gate.clone();
        let waiting = tokio::spawn(async move { waiter.wait().await });

        assert!(gate.open());
        assert!(!gate.open(), "a gate may not be opened twice");
        assert!(!gate.cancel(), "an opened gate may not be cancelled later");
        assert_eq!(
            waiting.await.expect("gate waiter must not panic"),
            StartGateOutcome::Opened
        );
    }

    #[tokio::test]
    async fn deadline_closes_a_gate_before_a_late_owner_can_open_it() {
        let gate = StartGate::new(Duration::from_millis(10));
        let outcome = tokio::time::timeout(Duration::from_secs(1), gate.wait())
            .await
            .expect("gate deadline must wake its waiter");
        assert_eq!(outcome, StartGateOutcome::TimedOut);
        assert!(
            !gate.open(),
            "an owner delayed beyond the durable handoff deadline must not start a guest"
        );
    }

    #[tokio::test]
    async fn durable_confirmation_runs_at_the_runner_boundary_not_gate_open() {
        let confirmation = Arc::new(RecordingConfirmation {
            calls: AtomicUsize::new(0),
        });
        let gate = StartGate::new(Duration::from_secs(1)).with_confirmation(confirmation.clone());

        assert!(gate.open());
        assert_eq!(
            confirmation.calls.load(Ordering::SeqCst),
            0,
            "opening an in-memory gate must retain the durable marker"
        );

        let monitor_gate = gate.clone();
        let monitor =
            tokio::spawn(async move { monitor_gate.wait_for_runner_confirmation().await });
        tokio::task::yield_now().await;
        assert_eq!(
            confirmation.calls.load(Ordering::SeqCst),
            0,
            "a monitor cannot clear the marker before the runner reaches its boundary"
        );

        assert_eq!(gate.wait_and_confirm().await, StartGateOutcome::Opened);
        assert_eq!(confirmation.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            monitor.await.expect("monitor must not panic"),
            StartGateOutcome::Opened
        );
    }

    #[tokio::test]
    async fn stalled_confirmation_expires_for_runner_and_monitor() {
        let gate = StartGate::new(Duration::from_millis(20))
            .with_confirmation(Arc::new(NeverResolvingConfirmation));
        assert!(gate.open());

        let monitor_gate = gate.clone();
        let monitor =
            tokio::spawn(async move { monitor_gate.wait_for_runner_confirmation().await });

        let outcome = tokio::time::timeout(Duration::from_secs(1), gate.wait_and_confirm())
            .await
            .expect("stalled durable confirmation must respect gate deadline");
        assert_eq!(outcome, StartGateOutcome::TimedOut);
        assert_eq!(
            monitor.await.expect("monitor must not panic"),
            StartGateOutcome::TimedOut,
            "the monitor must not remain behind a stalled confirmation"
        );
    }
}

#[cfg(test)]
mod prepared_launch_tests {
    use super::{
        ContainerMetrics, LaunchOptions, PreparedLaunch, Result, Runner, RunnerError, RunnerHandle,
    };

    /// A runner that does real preparation but forgets to override
    /// `try_launch_prepared_detached` — the mistake the default guards against.
    struct ForgetfulRunner;

    struct RealPreparation {
        _artifact: Vec<u8>,
    }

    #[async_trait::async_trait]
    impl Runner for ForgetfulRunner {
        fn runner_type(&self) -> &'static str {
            "forgetful"
        }

        async fn try_launch_detached(&self, _options: &LaunchOptions) -> Result<RunnerHandle> {
            panic!("the default must refuse before it ever delegates here");
        }

        async fn try_prepare_launch(&self, options: &LaunchOptions) -> Result<PreparedLaunch> {
            Ok(PreparedLaunch::new(
                &options.launch_id,
                RealPreparation {
                    _artifact: vec![0u8; 8],
                },
            ))
        }

        async fn is_running(&self, _handle: &RunnerHandle) -> bool {
            false
        }

        async fn stop(&self, _handle: &RunnerHandle) -> Result<()> {
            Ok(())
        }

        async fn collect_result(
            &self,
            _handle: &RunnerHandle,
        ) -> (Option<serde_json::Value>, Option<String>, ContainerMetrics) {
            (None, None, ContainerMetrics::default())
        }
    }

    fn options(launch_id: &str) -> LaunchOptions {
        LaunchOptions {
            launch_id: launch_id.to_string(),
            instance_id: "instance-1".to_string(),
            tenant_id: "tenant-1".to_string(),
            workflow_digest: runtara_artifact_store::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::Value::Null,
            timeout: std::time::Duration::from_secs(1),
            checkpoint_id: None,
            env: std::collections::HashMap::new(),
            prepersisted_input: None,
            launch_kind: crate::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
        }
    }

    #[test]
    fn debug_never_prints_the_launch_environment_or_input() {
        let mut launch = options("launch-1");
        launch
            .env
            .insert("RUN_CREDENTIAL".to_string(), "env-secret-value".to_string());
        launch.input = serde_json::json!({ "password": "input-secret-value" });
        launch.prepersisted_input = Some(b"stored-secret-value".to_vec());
        let printed = format!("{launch:?} {launch:#?}");
        // Failure messages name the field, never the value or the output.
        for (field, secret) in [
            ("env", "env-secret-value"),
            ("input", "input-secret-value"),
            ("prepersisted_input", "stored-secret-value"),
        ] {
            assert!(
                !printed.contains(secret),
                "launch {field} leaked into Debug"
            );
        }
        assert!(
            printed.contains("RUN_CREDENTIAL"),
            "Debug no longer names the env keys"
        );
        assert!(printed.contains("launch-1"), "{printed}");
    }

    #[test]
    fn a_passthrough_token_is_recognised_as_free_to_drop() {
        assert!(PreparedLaunch::passthrough("launch-1").is_passthrough());
        assert!(
            !PreparedLaunch::new("launch-1", RealPreparation { _artifact: vec![1] })
                .is_passthrough(),
            "a real payload must never look free to discard"
        );
    }

    /// The default consumes the token by dropping it, which is only free for a
    /// passthrough. Handed real preparation it refuses, rather than throwing a
    /// compiled component away and silently re-doing the work on the delegated
    /// path — a cost that would show up only as preparation pressure.
    #[tokio::test]
    async fn the_default_refuses_to_discard_real_preparation() {
        let runner = ForgetfulRunner;
        let options = options("launch-1");
        let prepared = runner.try_prepare_launch(&options).await.expect("prepare");

        let error = runner
            .try_launch_prepared_detached(&options, prepared)
            .await
            .expect_err("the default must not silently drop real preparation");

        assert!(
            matches!(error, RunnerError::StartFailed(ref message)
                if message.contains("try_launch_prepared_detached")),
            "the refusal must name the override that is missing: {error}"
        );
    }

    #[tokio::test]
    async fn a_mismatched_generation_is_refused_before_the_payload_is_examined() {
        let runner = ForgetfulRunner;
        let prepared = runner
            .try_prepare_launch(&options("launch-1"))
            .await
            .expect("prepare");

        let error = runner
            .try_launch_prepared_detached(&options("launch-2"), prepared)
            .await
            .expect_err("a token from another generation must be refused");

        assert!(
            matches!(error, RunnerError::StartFailed(ref message)
                if message.contains("does not match the requested generation")),
            "generation mismatch must be reported as such: {error}"
        );
    }
}
