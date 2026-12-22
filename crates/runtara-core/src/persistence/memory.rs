// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An in-memory [`Persistence`] backend.
//!
//! Written from the [`Persistence`] trait's own documentation — the contract a
//! backend author actually has — rather than from another implementation or the
//! conformance suite. Where the trait says a default implementation is adequate
//! for an in-memory backend, this takes the default rather than overriding it,
//! so any gap between what the docs promise and what the contract requires
//! shows up as a conformance failure instead of being papered over.
//!
//! A single mutex covers the whole store, which is what makes the claim and
//! guard operations atomic.

mod blobs;
mod continuations;
mod control_receipts;
mod inputs;
mod invocations;
mod run_state;
mod waits;

use crate::domain::InstanceStatus as CoreInstanceStatus;
use crate::lifecycle::{
    self, Change, Decision, Receipt, SuspensionReason, Transition, WakeDeadline,
};

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::CoreError;
use crate::persistence::{
    CheckpointRecord, CheckpointWrite, CompleteInstanceGuard, CompleteInstanceParams,
    CustomSignalRecord, EventRecord, EventSortOrder, EventVocabulary, InstanceRecord,
    ListEventsFilter, ListPairedRecordsFilter, PairedRecordStatus, PairedRecordSummary,
    Persistence, SignalRecord, checkpoint_scope,
};

#[derive(Default)]
struct Store {
    input_requests: HashMap<(String, String), crate::persistence::inputs::InputRequest>,
    input_batch_receipts: HashMap<(String, String), crate::persistence::inputs::InputBatchReceipt>,
    input_parks: HashMap<String, inputs::InputPark>,
    invocation_leases: HashMap<String, (crate::persistence::invocations::InvocationLease, bool)>,
    /// The lease whose execution gave up the root through an owned transition,
    /// and which transition it was.
    released_by: HashMap<
        String,
        (
            crate::persistence::invocations::InvocationLease,
            lifecycle::LeaseRelease,
        ),
    >,
    instances: HashMap<String, InstanceRecord>,
    /// Ordered by insertion; `(instance_id, checkpoint_id)` is unique.
    checkpoints: Vec<CheckpointRecord>,
    /// Rows each instance lost to scope collapses, so that
    /// `checkpoint_progress` does not fall when a collapse deletes them.
    collapsed_checkpoints: HashMap<String, i64>,
    /// The child namespaces each run's steps may share. A run missing here
    /// keeps every child namespace.
    shared_child_steps: HashMap<String, checkpoint_scope::SharedChildSteps>,
    /// Ordered by insertion, which is also the tiebreak for equal timestamps.
    events: Vec<EventRecord>,
    /// One pending signal per instance.
    signals: HashMap<String, SignalRecord>,
    custom_signals: HashMap<(String, String), CustomSignalRecord>,
    control_receipts:
        HashMap<(String, String), crate::persistence::control_receipts::ControlReceipt>,
    /// Fenced outcomes of children that never launched, by instance id.
    external_outcomes: HashMap<String, crate::persistence::ExternalOutcomeRecord>,
    /// Instance waits by `(waiter, wait_id)`.
    instance_waits: HashMap<(String, String), waits::MemWait>,
    /// Agent continuations by `(instance_id, op_hash)`: `(attempt, state)`.
    agent_continuations: HashMap<(String, String), (u32, Vec<u8>)>,
    /// Run state by instance id.
    run_state: HashMap<String, crate::persistence::run_state::RunStateRecord>,
    /// The state write log: `(instance_id, operation_id)` pairs applied.
    run_state_writes: std::collections::HashSet<(String, String)>,
    /// Ordered patches for `run_state_writes` so retry truncation can rebuild `run_state`.
    run_state_write_log: Vec<(String, String, crate::persistence::run_state::StatePatch)>,
    /// Archived step attempts recorded across retries.
    step_attempts: Vec<crate::persistence::StepAttemptRecord>,
    /// Blob metadata ledger rows by `blob_id`.
    blobs: HashMap<String, crate::persistence::blobs::BlobRecord>,
    /// Run-to-blob pin join set `(blob_id, instance_id)`.
    blob_pins: std::collections::HashSet<(String, String)>,
    /// Active quota usage per tenant.
    tenant_blob_usage: HashMap<String, crate::persistence::blobs::TenantBlobUsage>,
    /// Stands in for a sequence: the only monotonic id source a store without
    /// one has to invent.
    next_id: i64,
}

impl Store {
    fn revoke_inactive_execution(&mut self, instance_id: &str) {
        if self.instances[instance_id].status != CoreInstanceStatus::Running
            && let Some((_, active)) = self.invocation_leases.get_mut(instance_id)
        {
            *active = false;
        }
    }

    /// Fence a guest write: see [`crate::persistence::ExecutionWriter`].
    fn admit_writer(
        &self,
        instance_id: &str,
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        let current = self.invocation_leases.get(instance_id);
        let admitted = match owner {
            Some(lease) => current.is_some_and(|(held, active)| *active && held == lease),
            None => !current.is_some_and(|(_, active)| *active),
        };
        if admitted {
            Ok(())
        } else {
            Err(CoreError::Superseded {
                instance_id: instance_id.to_string(),
            })
        }
    }

    fn push_event(&mut self, event: &EventRecord) {
        let id = self.next_id();
        let mut stored = event.clone();
        // The docs are explicit: store the emitter's `created_at` verbatim.
        stored.id = Some(id);
        self.events.push(stored);
    }

    /// Stamp a checkpoint write strictly after every existing checkpoint on
    /// this instance so back-to-back writes inside one clock tick preserve
    /// write order instead of falling back to lexicographical id tie-breaks.
    fn next_checkpoint_timestamp(&self, instance_id: &str) -> DateTime<Utc> {
        let now = Utc::now();
        let max_existing = self
            .checkpoints
            .iter()
            .filter(|c| c.instance_id == instance_id)
            .map(|c| c.created_at)
            .max();
        match max_existing {
            Some(prev) if now <= prev => prev + chrono::Duration::microseconds(1),
            _ => now,
        }
    }

    fn upsert_checkpoint(&mut self, instance_id: &str, checkpoint_id: &str, state: &[u8]) {
        let stamp = self.next_checkpoint_timestamp(instance_id);
        if let Some(existing) = self
            .checkpoints
            .iter_mut()
            .find(|c| c.instance_id == instance_id && c.checkpoint_id == checkpoint_id)
        {
            existing.state = state.to_vec();
            // A refresh restamps: the trait dates a checkpoint by when its
            // state was written, and `list_checkpoints` pages on that field.
            existing.created_at = stamp;
            return;
        }
        self.checkpoints.push(CheckpointRecord {
            instance_id: instance_id.to_string(),
            checkpoint_id: checkpoint_id.to_string(),
            state: state.to_vec(),
            created_at: stamp,
        });
    }

    fn delete_capture_checkpoints(&mut self, instance_id: &str) {
        self.checkpoints.retain(|c| {
            c.instance_id != instance_id
                || !checkpoint_scope::is_capture_checkpoint(&c.checkpoint_id)
        });
    }

    /// Delete the rows that recording `checkpoint_id` makes obsolete, if its
    /// kind has a closure (see [`checkpoint_scope::closure`]).
    fn collapse_checkpoints(&mut self, instance_id: &str, checkpoint_id: &str) {
        if let Some(closure) = checkpoint_scope::closure(checkpoint_id) {
            self.collapse_scope(instance_id, checkpoint_id, &closure);
        }
    }

    /// Delete the instance's rows that `closure` covers, keeping
    /// `checkpoint_id` itself and any child namespace the run's steps may
    /// share, and count them toward progress. Rows with no address are never
    /// covered.
    fn collapse_scope(
        &mut self,
        instance_id: &str,
        checkpoint_id: &str,
        closure: &checkpoint_scope::ScopeClosure,
    ) -> usize {
        let shared = self
            .shared_child_steps
            .get(instance_id)
            .cloned()
            .unwrap_or_default();
        let before = self.checkpoints.len();
        self.checkpoints.retain(|c| {
            c.instance_id != instance_id
                || c.checkpoint_id == checkpoint_id
                || !checkpoint_scope::scope(&c.checkpoint_id)
                    .is_some_and(|scope| closure.covers_in(&scope, &shared))
        });
        let removed = before - self.checkpoints.len();
        if removed > 0 {
            *self
                .collapsed_checkpoints
                .entry(instance_id.to_string())
                .or_default() += removed as i64;
        }
        removed
    }

    /// Apply a completion request to a locked store.
    fn complete(&mut self, params: CompleteInstanceParams<'_>) -> Result<bool, CoreError> {
        let Some(inst) = self.instances.get_mut(params.instance_id) else {
            return match params.guard {
                CompleteInstanceGuard::Any => Err(CoreError::InstanceNotFound {
                    instance_id: params.instance_id.to_string(),
                }),
                CompleteInstanceGuard::OnlyRunning => Ok(false),
            };
        };
        if params.guard == CompleteInstanceGuard::OnlyRunning
            && inst.status != CoreInstanceStatus::Running
        {
            return Ok(false);
        }

        let was_terminal = inst.status.is_terminal();
        inst.status = params.status;
        // Replaced: a transition that carries no output or error clears the
        // previous one, so a failure cannot be read as still holding a stale
        // success payload.
        inst.output = params.output.map(<[u8]>::to_vec);
        inst.error = params.error.map(str::to_string);
        // Merged: omitting these leaves what an earlier transition recorded.
        if let Some(v) = params.termination_reason {
            inst.termination_reason = Some(v.to_string());
        }
        if let Some(v) = params.exit_code {
            inst.exit_code = Some(v);
        }
        if let Some(v) = params.checkpoint_id {
            inst.checkpoint_id = Some(v.to_string());
        }
        if stamps_finished_at(params.status) {
            inst.finished_at = Some(Utc::now());
        }
        self.revoke_inactive_execution(params.instance_id);
        if params.status.is_terminal() {
            let now = Utc::now();
            inputs::close_root(self, params.instance_id, now);
            self.delete_capture_checkpoints(params.instance_id);
            if !was_terminal {
                waits::target_finished(self, params.instance_id, now);
                waits::waiter_finished(self, params.instance_id);
            }
        }
        Ok(true)
    }

    /// Evaluate the park policy and apply it with its targets.
    fn park(
        &mut self,
        instance_id: &str,
        request: lifecycle::ParkRequest,
        targets: crate::persistence::ParkTargets<'_>,
    ) -> Result<Decision, CoreError> {
        let decision = lifecycle::park(self.instance_mut(instance_id)?.status, request);
        if let Decision::Applied(effects) = decision {
            let now = Utc::now();
            self.apply_transition(instance_id, effects, now)?;
            let signals =
                request.reason == lifecycle::ParkReason::Signal && !targets.signal_ids.is_empty();
            if signals || !targets.wait_ids.is_empty() {
                self.input_parks.insert(
                    instance_id.into(),
                    inputs::InputPark {
                        signals: targets.signal_ids.to_vec(),
                        wake_scheduled: false,
                        waits: targets.wait_ids.to_vec(),
                    },
                );
            }
            if signals {
                inputs::schedule_accepted(self, instance_id, now, true);
            }
            if !targets.wait_ids.is_empty() {
                waits::park_on(self, instance_id, targets.wait_ids, now);
            }
        }
        Ok(decision)
    }

    fn next_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    fn apply_transition(
        &mut self,
        instance_id: &str,
        effects: Transition,
        now: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        let instance = self.instance_mut(instance_id)?;
        let was_terminal = instance.status.is_terminal();
        if let Some(status) = effects.status {
            instance.status = status;
        }
        if effects.clear_result {
            instance.output = None;
            instance.error = None;
        }
        if effects.finish_now {
            instance.finished_at = Some(now);
        }
        match effects.reason {
            Change::Keep => {}
            Change::Clear => instance.termination_reason = None,
            Change::Set(reason) => {
                instance.termination_reason = Some(
                    match reason {
                        SuspensionReason::Shutdown => "shutdown_requested",
                        SuspensionReason::Sleeping => "sleeping",
                        SuspensionReason::WaitingSignal => "waiting_signal",
                        SuspensionReason::WaitingInstances => "waiting_instances",
                    }
                    .into(),
                )
            }
        }
        match effects.wake {
            Change::Keep => {}
            Change::Clear => instance.sleep_until = None,
            Change::Set(WakeDeadline::Now) => instance.sleep_until = Some(now),
            Change::Set(WakeDeadline::At(deadline)) => instance.sleep_until = Some(deadline),
        }
        match effects.wake_reason {
            Change::Keep => {}
            Change::Clear => instance.wake_reason = None,
            Change::Set(reason) => instance.wake_reason = Some(reason),
        }
        if !matches!(effects.reason, Change::Keep)
            || effects.status.is_some_and(CoreInstanceStatus::is_terminal)
        {
            self.input_parks.remove(instance_id);
        }
        if let Some(event_type) = effects.event {
            let id = self.next_id();
            self.events.push(EventRecord {
                id: Some(id),
                instance_id: instance_id.into(),
                event_type,
                checkpoint_id: None,
                payload: None,
                created_at: now,
                subtype: None,
            });
        }
        self.revoke_inactive_execution(instance_id);
        if self.instances[instance_id].status.is_terminal() {
            inputs::close_root(self, instance_id, now);
            self.delete_capture_checkpoints(instance_id);
            if !was_terminal {
                waits::target_finished(self, instance_id, now);
                waits::waiter_finished(self, instance_id);
            }
        }
        if effects.acknowledge {
            self.signals
                .get_mut(instance_id)
                .expect("policy requires a stored command")
                .acknowledged_at = Some(now);
        }
        Ok(())
    }

    fn instance_mut(&mut self, instance_id: &str) -> Result<&mut InstanceRecord, CoreError> {
        self.instances
            .get_mut(instance_id)
            .ok_or_else(|| CoreError::InstanceNotFound {
                instance_id: instance_id.to_string(),
            })
    }
}

/// Synthetic non-truncatable `operation_id` used to preserve `carryStateForward`
/// baseline state across `prepare_retry_from_step`.
pub const BASELINE_STATE_OPERATION_ID: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// A `Persistence` implementation backed by process memory.
#[derive(Default)]
pub struct InMemoryPersistence {
    store: Mutex<Store>,
    /// Polls of `reconcile_wait_wakes`, which runs its full pass on one in
    /// every `FULL_RECONCILE_EVERY`.
    wait_polls: std::sync::atomic::AtomicU64,
}

impl InMemoryPersistence {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn seed_instance(&self, instance: InstanceRecord) {
        self.store
            .lock()
            .unwrap()
            .instances
            .insert(instance.instance_id.clone(), instance);
    }

    #[cfg(test)]
    pub(crate) fn seed_checkpoint(&self, checkpoint: CheckpointRecord) {
        let mut store = self.store.lock().unwrap();
        store.checkpoints.retain(|c| {
            !(c.instance_id == checkpoint.instance_id
                && c.checkpoint_id == checkpoint.checkpoint_id)
        });
        store.checkpoints.push(checkpoint);
    }

    #[cfg(test)]
    pub(crate) fn seed_signal(&self, signal: SignalRecord) {
        self.store
            .lock()
            .unwrap()
            .signals
            .insert(signal.instance_id.clone(), signal);
    }

    #[cfg(test)]
    pub(crate) fn seed_custom_signal(&self, signal: CustomSignalRecord) {
        self.store.lock().unwrap().custom_signals.insert(
            (signal.instance_id.clone(), signal.checkpoint_id.clone()),
            signal,
        );
    }

    #[cfg(test)]
    pub(crate) fn all_events(&self) -> Vec<EventRecord> {
        self.store.lock().unwrap().events.clone()
    }

    /// Seed initial `carryStateForward` baseline state for an instance that has
    /// not written state yet, recording a non-truncatable baseline write row so
    /// `prepare_retry_from_step` preserves carried keys.
    pub fn seed_carried_state(
        &self,
        tenant_id: &str,
        instance_id: &str,
        carried: serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        let matches = store
            .instances
            .get(instance_id)
            .is_some_and(|inst| inst.tenant_id == tenant_id);
        if !matches {
            return Err(CoreError::InstanceNotFound {
                instance_id: instance_id.to_string(),
            });
        }
        if store.run_state.contains_key(instance_id) {
            return Ok(());
        }
        let patch = crate::persistence::run_state::StatePatch::from_object(&carried);
        store.run_state.insert(
            instance_id.to_owned(),
            crate::persistence::run_state::RunStateRecord {
                state: carried,
                updated_at: Utc::now(),
            },
        );
        store.run_state_writes.insert((
            instance_id.to_owned(),
            BASELINE_STATE_OPERATION_ID.to_owned(),
        ));
        store.run_state_write_log.push((
            instance_id.to_owned(),
            BASELINE_STATE_OPERATION_ID.to_owned(),
            patch,
        ));
        Ok(())
    }

    /// Test hook: forget a parked waiter's wake as a crash before its stamp
    /// would (back on its timer, no wake claim, no nudges).
    #[cfg(test)]
    fn lose_wait_wake(&self, waiter: &str) {
        let mut store = self.store.lock().unwrap();
        let root = store.instances.get_mut(waiter).unwrap();
        root.sleep_until = Some(Utc::now() + chrono::Duration::hours(1));
        root.wake_reason = Some(crate::domain::WakeReason::Timer);
        if let Some(park) = store.input_parks.get_mut(waiter) {
            park.wake_scheduled = false;
        }
        for ((owner, _), wait) in store.instance_waits.iter_mut() {
            if owner == waiter {
                wait.nudged.clear();
            }
        }
    }
}

impl InMemoryPersistence {
    /// Apply a parked-command policy (`cancel_parked`, `pause_parked`) to
    /// suspended instances holding that pending command.
    fn apply_parked(
        &self,
        instance_id: Option<&str>,
        limit: i64,
        decide: fn(CoreInstanceStatus, Option<crate::lifecycle::Command<'_>>) -> Decision,
    ) -> Result<Vec<crate::persistence::CancelledInstance>, CoreError> {
        let mut store = self.store.lock().unwrap();
        let mut candidates: Vec<_> = store
            .instances
            .values()
            .filter(|instance| instance_id.is_none_or(|id| id == instance.instance_id))
            .filter_map(|instance| {
                let Decision::Applied(effects) = decide(
                    instance.status,
                    store
                        .signals
                        .get(&instance.instance_id)
                        .map(SignalRecord::command),
                ) else {
                    return None;
                };
                Some((
                    instance.instance_id.clone(),
                    instance.tenant_id.clone(),
                    effects,
                ))
            })
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        candidates.truncate(limit.max(0) as usize);
        let now = Utc::now();
        let mut cancelled = Vec::new();
        for (id, tenant_id, effects) in candidates {
            store.apply_transition(&id, effects, now)?;
            cancelled.push(crate::persistence::CancelledInstance {
                instance_id: id,
                tenant_id,
            });
        }
        Ok(cancelled)
    }
}

/// A child is pinned while its parent exists and has not been terminal
/// since before `older_than`.
fn retention_pinned(store: &Store, instance: &InstanceRecord, older_than: DateTime<Utc>) -> bool {
    instance
        .parent
        .as_ref()
        .is_some_and(|link| !parent_released(store, &link.parent_instance_id, older_than))
}

/// Strip a pinned terminal child down to what `get` and `wait` read (see
/// `Persistence::prune_pinned_terminal`). Returns whether anything changed.
fn prune_instance(store: &mut Store, id: &str) -> bool {
    use crate::persistence::inputs::InputState;
    let mut changed = false;
    let mut note = |before: usize, after: usize| changed |= before != after;
    let n = store.checkpoints.len();
    store.checkpoints.retain(|c| c.instance_id != id);
    note(n, store.checkpoints.len());
    store.collapsed_checkpoints.remove(id);
    store.shared_child_steps.remove(id);
    let n = store.signals.len();
    store.signals.remove(id);
    note(n, store.signals.len());
    let n = store.custom_signals.len();
    store.custom_signals.retain(|(inst, _), _| inst != id);
    note(n, store.custom_signals.len());
    let n = store.input_requests.len();
    store.input_requests.retain(|(inst, _), request| {
        inst != id || !matches!(request.state, InputState::Closed { .. })
    });
    note(n, store.input_requests.len());
    let n = store.input_parks.len();
    store.input_parks.remove(id);
    note(n, store.input_parks.len());
    let n = store.invocation_leases.len();
    store.invocation_leases.remove(id);
    note(n, store.invocation_leases.len());
    // State stays (readers see it after the prune); its write log goes, since
    // a terminal run never replays.
    let n = store.run_state_writes.len();
    store.run_state_writes.retain(|(inst, _)| inst != id);
    store.run_state_write_log.retain(|(inst, _, _)| inst != id);
    note(n, store.run_state_writes.len());
    if let Some(instance) = store.instances.get_mut(id)
        && instance.input.take().is_some()
    {
        changed = true;
    }
    changed
}

/// The parent no longer pins its children: it is gone, or terminal and
/// finished before `older_than`.
fn parent_released(store: &Store, parent_instance_id: &str, older_than: DateTime<Utc>) -> bool {
    match store.instances.get(parent_instance_id) {
        None => true,
        Some(parent) => {
            parent.status.is_terminal() && parent.finished_at.is_some_and(|t| t < older_than)
        }
    }
}

/// The error a launch gets once the child's outcome is published.
fn launch_fenced(instance_id: &str, outcome: crate::persistence::ExternalOutcomeKind) -> CoreError {
    CoreError::InvalidInstanceState {
        instance_id: instance_id.into(),
        expected: "unlaunched child without a published outcome".into(),
        actual: outcome.as_str().into(),
    }
}

/// Statuses that stamp `finished_at`.
fn stamps_finished_at(status: CoreInstanceStatus) -> bool {
    matches!(
        status,
        CoreInstanceStatus::Completed
            | CoreInstanceStatus::Failed
            | CoreInstanceStatus::Cancelled
            | CoreInstanceStatus::Suspended
    )
}

#[async_trait]
impl Persistence for InMemoryPersistence {
    fn input_requests(&self) -> Option<&dyn crate::persistence::inputs::InputRequests> {
        Some(self)
    }

    fn instance_waits(&self) -> Option<&dyn crate::persistence::waits::InstanceWaits> {
        Some(self)
    }

    fn invocation_fences(&self) -> Option<&dyn crate::persistence::invocations::InvocationFences> {
        Some(self)
    }

    fn control_receipts(
        &self,
    ) -> Option<&dyn crate::persistence::control_receipts::ControlReceipts> {
        Some(self)
    }

    fn agent_continuations(
        &self,
    ) -> Option<&dyn crate::persistence::continuations::AgentContinuations> {
        Some(self)
    }

    fn run_state(&self) -> Option<&dyn crate::persistence::run_state::RunState> {
        Some(self)
    }

    fn blobs(&self) -> Option<&dyn crate::persistence::blobs::BlobLedger> {
        Some(self)
    }

    async fn set_shared_child_steps(
        &self,
        instance_id: &str,
        shared: &checkpoint_scope::SharedChildSteps,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?;
        store
            .shared_child_steps
            .insert(instance_id.to_string(), shared.clone());
        Ok(())
    }

    async fn register_instance(&self, instance_id: &str, tenant_id: &str) -> Result<(), CoreError> {
        if self
            .try_register_instance_with_label(instance_id, tenant_id, None, None)
            .await?
        {
            Ok(())
        } else {
            Err(CoreError::InstanceAlreadyExists {
                instance_id: instance_id.into(),
            })
        }
    }

    async fn try_register_instance_with_label(
        &self,
        instance_id: &str,
        tenant_id: &str,
        input: Option<&[u8]>,
        run_label: Option<&str>,
    ) -> Result<bool, CoreError> {
        let run_label =
            runtara_dsl::run_label::normalize_run_label(run_label).map_err(|message| {
                CoreError::ValidationError {
                    field: "runLabel".into(),
                    message,
                }
            })?;
        let mut store = self.store.lock().unwrap();
        if store.instances.contains_key(instance_id) {
            return Ok(false);
        }
        store.instances.insert(
            instance_id.to_string(),
            InstanceRecord {
                run_label,
                instance_id: instance_id.to_string(),
                tenant_id: tenant_id.to_string(),
                definition_version: 1,
                status: CoreInstanceStatus::Pending,
                checkpoint_id: None,
                attempt: 1,
                max_attempts: 3,
                created_at: Utc::now(),
                started_at: None,
                finished_at: None,
                input: input.map(ToOwned::to_owned),
                output: None,
                error: None,
                sleep_until: None,
                wake_reason: None,
                termination_reason: None,
                exit_code: None,
                recovery_attempts: 0,
                recovery_marker: None,
                parent: None,
                retried_at: None,
                retried_from_step: None,
            },
        );
        Ok(true)
    }

    async fn try_register_child_instance(
        &self,
        instance_id: &str,
        tenant_id: &str,
        input: Option<&[u8]>,
        run_label: Option<&str>,
        parent: &crate::persistence::ParentLink,
    ) -> Result<bool, CoreError> {
        parent.validate(instance_id)?;
        let run_label =
            runtara_dsl::run_label::normalize_run_label(run_label).map_err(|message| {
                CoreError::ValidationError {
                    field: "runLabel".into(),
                    message,
                }
            })?;
        // One lock: the launch fence against a published outcome, the parent
        // check and the insert are a single step.
        let mut store = self.store.lock().unwrap();
        if store.instances.contains_key(instance_id) {
            return Ok(false);
        }
        if let Some(published) = store.external_outcomes.get(instance_id) {
            return Err(launch_fenced(instance_id, published.outcome.outcome));
        }
        if !store
            .instances
            .get(&parent.parent_instance_id)
            .is_some_and(|row| row.tenant_id == tenant_id)
        {
            return Err(CoreError::ValidationError {
                field: "parentInstanceId".into(),
                message: "the parent is not a run of this tenant".into(),
            });
        }
        store.instances.insert(
            instance_id.to_string(),
            InstanceRecord {
                run_label,
                instance_id: instance_id.to_string(),
                tenant_id: tenant_id.to_string(),
                definition_version: 1,
                status: CoreInstanceStatus::Pending,
                checkpoint_id: None,
                attempt: 1,
                max_attempts: 3,
                created_at: Utc::now(),
                started_at: None,
                finished_at: None,
                input: input.map(ToOwned::to_owned),
                output: None,
                error: None,
                sleep_until: None,
                wake_reason: None,
                termination_reason: None,
                exit_code: None,
                recovery_attempts: 0,
                recovery_marker: None,
                parent: Some(parent.clone()),
                retried_at: None,
                retried_from_step: None,
            },
        );
        Ok(true)
    }

    async fn publish_external_outcome(
        &self,
        outcome: &crate::persistence::ExternalOutcome,
    ) -> Result<crate::persistence::PublishOutcome, CoreError> {
        use crate::persistence::PublishOutcome;
        outcome.validate()?;
        let mut store = self.store.lock().unwrap();
        if store.instances.contains_key(&outcome.instance_id) {
            return Ok(PublishOutcome::Launched);
        }
        if store.external_outcomes.contains_key(&outcome.instance_id) {
            return Ok(PublishOutcome::AlreadyPublished);
        }
        let now = Utc::now();
        store.external_outcomes.insert(
            outcome.instance_id.clone(),
            crate::persistence::ExternalOutcomeRecord {
                outcome: outcome.clone(),
                published_at: now,
            },
        );
        waits::target_finished(&mut store, &outcome.instance_id, now);
        Ok(PublishOutcome::Published)
    }

    async fn get_external_outcome(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<crate::persistence::ExternalOutcomeRecord>, CoreError> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .external_outcomes
            .get(instance_id)
            .filter(|record| record.outcome.tenant_id == tenant_id)
            .cloned())
    }

    async fn get_instance(&self, instance_id: &str) -> Result<Option<InstanceRecord>, CoreError> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .instances
            .get(instance_id)
            .cloned())
    }

    async fn update_instance_status(
        &self,
        instance_id: &str,
        status: CoreInstanceStatus,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        let inst = store.instance_mut(instance_id)?;
        let was_terminal = inst.status.is_terminal();
        inst.status = status;
        if let Some(at) = started_at {
            inst.started_at = Some(at);
            // Stamping `started_at` means the row is entering a run, so the
            // terminal fields left by the previous one no longer describe it.
            // Keeping them would put `finished_at` before `started_at` and
            // render a resumed run as a negative duration.
            inst.finished_at = None;
            inst.termination_reason = None;
        }
        store.revoke_inactive_execution(instance_id);
        if status.is_terminal() {
            let now = Utc::now();
            inputs::close_root(&mut store, instance_id, now);
            store.delete_capture_checkpoints(instance_id);
            if !was_terminal {
                waits::target_finished(&mut store, instance_id, now);
                waits::waiter_finished(&mut store, instance_id);
            }
        }
        Ok(())
    }

    async fn update_instance_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?.checkpoint_id = Some(checkpoint_id.to_string());
        Ok(())
    }

    async fn complete_instance(
        &self,
        params: CompleteInstanceParams<'_>,
    ) -> Result<bool, CoreError> {
        self.store.lock().unwrap().complete(params)
    }

    async fn complete_execution(
        &self,
        lease: &crate::persistence::invocations::InvocationLease,
        params: CompleteInstanceParams<'_>,
        event: Option<&EventRecord>,
    ) -> Result<lifecycle::TransitionOutcome, CoreError> {
        let mut store = self.store.lock().unwrap();
        let status = store.instance_mut(params.instance_id)?.status;
        let release = lifecycle::LeaseRelease::Status(params.status);
        match store.invocation_leases.get(params.instance_id) {
            Some((current, true)) if current == lease => {
                if let Some(event) = event {
                    store.push_event(event);
                }
                let instance_id = params.instance_id;
                store.complete(params.if_running())?;
                store
                    .released_by
                    .insert(instance_id.into(), (lease.clone(), release));
                Ok(lifecycle::TransitionOutcome::Applied)
            }
            Some((current, false))
                if current == lease
                    && status == params.status
                    && store.released_by.get(params.instance_id)
                        == Some(&(lease.clone(), release)) =>
            {
                Ok(lifecycle::TransitionOutcome::AlreadyApplied)
            }
            _ => Ok(lifecycle::TransitionOutcome::Superseded),
        }
    }

    async fn store_instance_input(&self, instance_id: &str, input: &[u8]) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        if let Some(inst) = store.instances.get_mut(instance_id) {
            inst.input = Some(input.to_vec());
        }
        Ok(())
    }

    async fn save_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
    ) -> Result<(), CoreError> {
        self.store
            .lock()
            .unwrap()
            .upsert_checkpoint(instance_id, checkpoint_id, state);
        Ok(())
    }

    async fn save_sleep_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?;
        store.admit_writer(instance_id, owner)?;
        store.upsert_checkpoint(instance_id, checkpoint_id, state);
        store.instance_mut(instance_id)?.checkpoint_id = Some(checkpoint_id.to_string());
        Ok(())
    }

    async fn record_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<CheckpointWrite, CoreError> {
        let mut store = self.store.lock().unwrap();
        store.admit_writer(instance_id, owner)?;
        if checkpoint_scope::is_capture_checkpoint(checkpoint_id) {
            store.instance_mut(instance_id)?;
            store.upsert_checkpoint(instance_id, checkpoint_id, state);
            return Ok(CheckpointWrite::Recorded);
        }
        if let Some(existing) = store
            .checkpoints
            .iter()
            .find(|c| c.instance_id == instance_id && c.checkpoint_id == checkpoint_id)
        {
            return Ok(CheckpointWrite::Existing(existing.state.clone()));
        }
        let stamp = store.next_checkpoint_timestamp(instance_id);
        store.instance_mut(instance_id)?.checkpoint_id = Some(checkpoint_id.to_string());
        store.checkpoints.push(CheckpointRecord {
            instance_id: instance_id.to_string(),
            checkpoint_id: checkpoint_id.to_string(),
            state: state.to_vec(),
            created_at: stamp,
        });
        store.collapse_checkpoints(instance_id, checkpoint_id);
        Ok(CheckpointWrite::Recorded)
    }

    async fn load_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointRecord>, CoreError> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .checkpoints
            .iter()
            .find(|c| c.instance_id == instance_id && c.checkpoint_id == checkpoint_id)
            .cloned())
    }

    async fn list_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<Vec<CheckpointRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        let mut found: Vec<&CheckpointRecord> = store
            .checkpoints
            .iter()
            .filter(|c| c.instance_id == instance_id)
            .filter(|c| checkpoint_id.is_none_or(|id| c.checkpoint_id == id))
            .filter(|c| created_after.is_none_or(|t| c.created_at >= t))
            .filter(|c| created_before.is_none_or(|t| c.created_at < t))
            .collect();
        // Ordered by `(created_at, checkpoint_id)`: the id breaks ties so
        // checkpoints written inside one clock tick still page deterministically.
        // Sorting has to precede the skip/take, or `offset` pages the raw
        // insertion order and only the page contents come out sorted.
        found.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
        });
        found.reverse();
        Ok(found
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn count_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<i64, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(store
            .checkpoints
            .iter()
            .filter(|c| c.instance_id == instance_id)
            .filter(|c| checkpoint_id.is_none_or(|id| c.checkpoint_id == id))
            .filter(|c| created_after.is_none_or(|t| c.created_at >= t))
            .filter(|c| created_before.is_none_or(|t| c.created_at < t))
            .count() as i64)
    }

    async fn list_visible_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<(Vec<CheckpointRecord>, i64), CoreError> {
        if checkpoint_id.is_some_and(checkpoint_scope::is_capture_checkpoint) {
            return Ok((Vec::new(), 0));
        }
        let store = self.store.lock().unwrap();
        let mut found: Vec<&CheckpointRecord> = store
            .checkpoints
            .iter()
            .filter(|c| c.instance_id == instance_id)
            .filter(|c| !checkpoint_scope::is_capture_checkpoint(&c.checkpoint_id))
            .filter(|c| checkpoint_id.is_none_or(|id| c.checkpoint_id == id))
            .filter(|c| created_after.is_none_or(|t| c.created_at >= t))
            .filter(|c| created_before.is_none_or(|t| c.created_at < t))
            .collect();
        let total = found.len() as i64;
        found.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
        });
        found.reverse();
        let page = found
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .cloned()
            .collect();
        Ok((page, total))
    }

    async fn checkpoint_progress(&self, instance_id: &str) -> Result<i64, CoreError> {
        let store = self.store.lock().unwrap();
        let stored = store
            .checkpoints
            .iter()
            .filter(|c| c.instance_id == instance_id)
            .count() as i64;
        let collapsed = store
            .collapsed_checkpoints
            .get(instance_id)
            .copied()
            .unwrap_or(0);
        Ok(stored + collapsed)
    }

    async fn insert_event(&self, event: &EventRecord) -> Result<(), CoreError> {
        self.store.lock().unwrap().push_event(event);
        Ok(())
    }

    async fn append_execution_event(
        &self,
        event: &EventRecord,
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.admit_writer(&event.instance_id, owner)?;
        store.push_event(event);
        Ok(())
    }

    async fn insert_signal(
        &self,
        instance_id: &str,
        signal_type: crate::domain::SignalType,
        payload: &[u8],
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?;
        if !lifecycle::may_replace_command(
            store.signals.get(instance_id).map(SignalRecord::command),
        ) {
            return Ok(());
        }
        store.signals.insert(
            instance_id.to_string(),
            SignalRecord {
                command_id: uuid::Uuid::new_v4().to_string(),
                instance_id: instance_id.to_string(),
                signal_type,
                payload: (!payload.is_empty()).then(|| payload.to_vec()),
                created_at: Utc::now(),
                acknowledged_at: None,
            },
        );
        Ok(())
    }

    async fn get_pending_signal(
        &self,
        instance_id: &str,
    ) -> Result<Option<SignalRecord>, CoreError> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .signals
            .get(instance_id)
            .filter(|s| s.acknowledged_at.is_none())
            .cloned())
    }

    async fn apply_lifecycle_command(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: crate::domain::SignalType,
    ) -> Result<Decision, CoreError> {
        self.apply_owned_lifecycle_command(instance_id, command_id, signal_type, None)
            .await
    }

    async fn apply_owned_lifecycle_command(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: crate::domain::SignalType,
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<Decision, CoreError> {
        let mut store = self.store.lock().unwrap();
        if owner.is_some() {
            store.admit_writer(instance_id, owner)?;
        }
        let status = store.instance_mut(instance_id)?.status;
        let decision = lifecycle::acknowledge(
            status,
            store.signals.get(instance_id).map(SignalRecord::command),
            Receipt {
                id: command_id,
                kind: signal_type,
            },
        );
        if let Decision::Applied(effects) = decision {
            store.apply_transition(instance_id, effects, Utc::now())?;
        }
        Ok(decision)
    }

    async fn park_instance(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
    ) -> Result<Decision, CoreError> {
        self.park_instance_on_signals(instance_id, request, &[])
            .await
    }

    async fn park_instance_on_signals(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
        signals: &[String],
    ) -> Result<Decision, CoreError> {
        self.park_instance_on_targets(
            instance_id,
            request,
            crate::persistence::ParkTargets {
                signal_ids: signals,
                wait_ids: &[],
            },
        )
        .await
    }

    async fn park_instance_on_targets(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
        targets: crate::persistence::ParkTargets<'_>,
    ) -> Result<Decision, CoreError> {
        let mut store = self.store.lock().unwrap();
        store.park(instance_id, request, targets)
    }

    async fn park_execution(
        &self,
        lease: &crate::persistence::invocations::InvocationLease,
        request: crate::lifecycle::ParkRequest,
        targets: crate::persistence::ParkTargets<'_>,
    ) -> Result<lifecycle::TransitionOutcome, CoreError> {
        let mut store = self.store.lock().unwrap();
        let instance_id = lease.instance_id.as_str();
        let status = store.instance_mut(instance_id)?.status;
        match store.invocation_leases.get(instance_id) {
            Some((current, true)) if current == lease => {
                match store.park(instance_id, request, targets)? {
                    Decision::Applied(_) => {
                        store.released_by.insert(
                            instance_id.into(),
                            (lease.clone(), lifecycle::LeaseRelease::Park),
                        );
                        Ok(lifecycle::TransitionOutcome::Applied)
                    }
                    _ => Ok(lifecycle::TransitionOutcome::Superseded),
                }
            }
            Some((current, false))
                if current == lease
                    && status == CoreInstanceStatus::Suspended
                    && store.released_by.get(instance_id)
                        == Some(&(lease.clone(), lifecycle::LeaseRelease::Park)) =>
            {
                Ok(lifecycle::TransitionOutcome::AlreadyApplied)
            }
            _ => Ok(lifecycle::TransitionOutcome::Superseded),
        }
    }

    async fn cancel_suspended_instances(
        &self,
        instance_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<crate::persistence::CancelledInstance>, CoreError> {
        self.apply_parked(instance_id, limit, lifecycle::cancel_parked)
    }

    async fn pause_suspended_instances(
        &self,
        instance_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<crate::persistence::PausedInstance>, CoreError> {
        self.apply_parked(instance_id, limit, lifecycle::pause_parked)
    }

    async fn put_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        payload: &[u8],
    ) -> Result<String, CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?;
        if store
            .input_requests
            .values()
            .any(|r| r.instance_id == instance_id && r.spec.signal_id == checkpoint_id)
        {
            return Err(CoreError::SignalDeliveryFailed {
                instance_id: instance_id.into(),
                signal_type: "custom".into(),
                reason: "managed input addresses require validated acceptance".into(),
            });
        }
        let signal_id = uuid::Uuid::new_v4().to_string();
        store.custom_signals.insert(
            (instance_id.to_string(), checkpoint_id.to_string()),
            CustomSignalRecord {
                signal_id: signal_id.clone(),
                instance_id: instance_id.to_string(),
                checkpoint_id: checkpoint_id.to_string(),
                payload: (!payload.is_empty()).then(|| payload.to_vec()),
                created_at: Utc::now(),
            },
        );
        Ok(signal_id)
    }

    async fn get_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CustomSignalRecord>, CoreError> {
        // Non-destructive: a replayed WaitForSignal must re-read the same row.
        Ok(self
            .store
            .lock()
            .unwrap()
            .custom_signals
            .get(&(instance_id.to_string(), checkpoint_id.to_string()))
            .cloned())
    }

    async fn save_retry_attempt(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        attempt: i32,
        _error_message: Option<&str>,
    ) -> Result<(), CoreError> {
        // Stored as a record of the step: `X_r<attempt>`.
        let key = checkpoint_scope::retry_record_key(checkpoint_id, attempt)?;
        self.save_checkpoint(instance_id, &key, b"").await
    }

    async fn record_retry_attempt(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        attempt: i32,
        _error_message: Option<&str>,
        owner: crate::persistence::ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        let key = checkpoint_scope::retry_record_key(checkpoint_id, attempt)?;
        let mut store = self.store.lock().unwrap();
        store.admit_writer(instance_id, owner)?;
        store.upsert_checkpoint(instance_id, &key, b"");
        Ok(())
    }

    async fn list_instances(
        &self,
        tenant_id: Option<&str>,
        status: Option<CoreInstanceStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        let mut found: Vec<_> = store
            .instances
            .values()
            .filter(|i| tenant_id.is_none_or(|t| i.tenant_id == t))
            .filter(|i| status.is_none_or(|s| i.status == s))
            .cloned()
            .collect();
        // Newest first, ordered by `(created_at, instance_id)`: the id breaks
        // ties so instances registered inside one clock tick still page
        // deterministically. `sort_by_key(Reverse(created_at))` alone left
        // tied rows in `HashMap` iteration order, which is arbitrary and
        // re-shuffles as the map rehashes — so `offset` walked a different
        // set on every call. `String::cmp` is bytewise, which is the order
        // the trait specifies.
        found.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.instance_id.cmp(&b.instance_id))
        });
        found.reverse();
        Ok(found
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn health_check(&self) -> Result<bool, CoreError> {
        Ok(true)
    }

    async fn count_active_instances(&self) -> Result<i64, CoreError> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .instances
            .values()
            .filter(|i| i.status == CoreInstanceStatus::Running)
            .count() as i64)
    }

    async fn schedule_wake(
        &self,
        instance_id: &str,
        sleep_until: DateTime<Utc>,
        reason: crate::domain::WakeReason,
    ) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        let instance = store.instance_mut(instance_id)?;
        instance.sleep_until = (!instance.status.is_terminal()).then_some(sleep_until);
        instance.wake_reason = (!instance.status.is_terminal()).then_some(reason);
        Ok(())
    }

    async fn schedule_signal_wake(&self, instance_id: &str) -> Result<bool, CoreError> {
        let mut store = self.store.lock().unwrap();
        let root = store.instance_mut(instance_id)?;
        if root.status != CoreInstanceStatus::Suspended
            || root.termination_reason.as_deref() != Some("waiting_signal")
            || store
                .input_parks
                .get(instance_id)
                .is_some_and(|p| p.wake_scheduled)
        {
            return Ok(false);
        }
        let root = store.instance_mut(instance_id)?;
        let now = Utc::now();
        root.sleep_until = Some(root.sleep_until.map_or(now, |deadline| deadline.min(now)));
        root.wake_reason = Some(crate::domain::WakeReason::CustomSignal);
        if let Some(park) = store.input_parks.get_mut(instance_id) {
            park.wake_scheduled = true;
        }
        Ok(true)
    }

    async fn reschedule_claimed_wake(
        &self,
        instance_id: &str,
        claimed_until: DateTime<Utc>,
        retry_at: DateTime<Utc>,
        reason: crate::domain::WakeReason,
    ) -> Result<bool, CoreError> {
        let mut store = self.store.lock().unwrap();
        let instance = store.instance_mut(instance_id)?;
        if instance.status != CoreInstanceStatus::Suspended
            || instance.sleep_until != Some(claimed_until)
        {
            return Ok(false);
        }
        instance.sleep_until = Some(retry_at);
        instance.wake_reason = Some(reason);
        Ok(true)
    }

    async fn clear_instance_sleep(&self, instance_id: &str) -> Result<(), CoreError> {
        let mut store = self.store.lock().unwrap();
        store.instance_mut(instance_id)?.sleep_until = None;
        Ok(())
    }

    /// Claimed under the store lock, so two concurrent callers cannot both
    /// win -- the default's read-then-clear can.
    async fn claim_sleeping_instance(&self, instance_id: &str) -> Result<bool, CoreError> {
        let mut store = self.store.lock().unwrap();
        let Some(instance) = store.instances.get_mut(instance_id) else {
            return Ok(false);
        };
        // Due-ness, not just presence: an instance leased by a batch claim has
        // `sleep_until` in the future and must lose until the lease expires.
        if instance.status != CoreInstanceStatus::Suspended
            || !instance.sleep_until.is_some_and(|t| t <= Utc::now())
        {
            return Ok(false);
        }
        instance.sleep_until = None;
        if let Some(park) = store.input_parks.get_mut(instance_id) {
            park.wake_scheduled = true;
        }
        Ok(true)
    }

    async fn list_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<EventRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        let mut found = filtered_events(&store, instance_id, filter);
        // Ordered by `(created_at, id)`: the id breaks ties so events written
        // inside one clock tick still read back in insertion order.
        found.sort_by_key(|e| (e.created_at, e.id));
        if filter.sort_order == EventSortOrder::Desc {
            found.reverse();
        }
        Ok(found
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn count_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
    ) -> Result<i64, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(filtered_events(&store, instance_id, filter).len() as i64)
    }

    async fn list_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PairedRecordSummary>, CoreError> {
        let store = self.store.lock().unwrap();
        let mut paired = pair_records(&store, instance_id, vocabulary);
        paired.retain(|record| matches_filter(record, filter));
        paired.sort_by_key(|r| r.started_at);
        if filter.sort_order == EventSortOrder::Desc {
            paired.reverse();
        }
        Ok(paired
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn count_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
    ) -> Result<i64, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(pair_records(&store, instance_id, vocabulary)
            .into_iter()
            .filter(|record| matches_filter(record, filter))
            .count() as i64)
    }

    /// Terminal instances that finished before `older_than`, oldest first,
    /// children pinned by their parent (see the trait).
    ///
    /// The trait's default returns an empty page, which reads as "nothing to
    /// sweep" rather than "not implemented" -- a backend that takes it loses
    /// retention silently, so this implements it.
    async fn get_terminal_instances_older_than(
        &self,
        older_than: DateTime<Utc>,
        after: Option<&crate::persistence::RetentionCursor>,
        limit: i64,
    ) -> Result<crate::persistence::RetentionPage, CoreError> {
        let store = self.store.lock().unwrap();
        let mut terminal: Vec<_> = store
            .instances
            .values()
            .filter(|i| i.status.is_terminal())
            .filter_map(|i| {
                i.finished_at
                    .filter(|t| *t < older_than)
                    .map(|finished| (finished, i))
            })
            .filter(|(finished, i)| {
                after.is_none_or(|cursor| {
                    (*finished, i.instance_id.as_bytes())
                        > (cursor.finished_at, cursor.instance_id.as_bytes())
                })
            })
            .collect();
        terminal.sort_by(|(a, x), (b, y)| {
            (a, x.instance_id.as_bytes()).cmp(&(b, y.instance_id.as_bytes()))
        });
        terminal.truncate(limit.max(0) as usize);
        let mut page = crate::persistence::RetentionPage::default();
        for (_, instance) in &terminal {
            if retention_pinned(&store, instance, older_than) {
                page.pinned += 1;
            } else {
                page.eligible.push(instance.instance_id.clone());
            }
        }
        if limit > 0 && terminal.len() as i64 == limit {
            page.next =
                terminal
                    .last()
                    .map(|(finished, instance)| crate::persistence::RetentionCursor {
                        finished_at: *finished,
                        instance_id: instance.instance_id.clone(),
                    });
        }
        Ok(page)
    }

    /// Pinned terminal children of live parents, oldest first, pruned in
    /// place (see the trait). One store lock per page stands in for the
    /// transaction.
    async fn prune_pinned_terminal(
        &self,
        older_than: DateTime<Utc>,
        after: Option<&crate::persistence::RetentionCursor>,
        limit: i64,
    ) -> Result<crate::persistence::PrunePage, CoreError> {
        let mut store = self.store.lock().unwrap();
        let mut page: Vec<(DateTime<Utc>, String)> = store
            .instances
            .values()
            .filter(|i| i.status.is_terminal())
            .filter(|i| {
                i.parent.as_ref().is_some_and(|link| {
                    store
                        .instances
                        .get(&link.parent_instance_id)
                        .is_some_and(|p| p.tenant_id == i.tenant_id && !p.status.is_terminal())
                })
            })
            .filter_map(|i| {
                i.finished_at
                    .filter(|t| *t < older_than)
                    .map(|finished| (finished, i.instance_id.clone()))
            })
            .filter(|(finished, id)| {
                after.is_none_or(|cursor| {
                    (*finished, id.as_bytes()) > (cursor.finished_at, cursor.instance_id.as_bytes())
                })
            })
            .collect();
        page.sort_by(|(a, x), (b, y)| (a, x.as_bytes()).cmp(&(b, y.as_bytes())));
        page.truncate(limit.max(0) as usize);
        let mut result = crate::persistence::PrunePage::default();
        for (_, id) in &page {
            if prune_instance(&mut store, id) {
                result.pruned += 1;
            }
        }
        if limit > 0 && page.len() as i64 == limit {
            result.next = page
                .last()
                .map(|(finished, id)| crate::persistence::RetentionCursor {
                    finished_at: *finished,
                    instance_id: id.clone(),
                });
        }
        Ok(result)
    }

    async fn delete_external_outcomes_older_than(
        &self,
        older_than: DateTime<Utc>,
        limit: i64,
    ) -> Result<u64, CoreError> {
        let mut store = self.store.lock().unwrap();
        let mut due: Vec<_> = store
            .external_outcomes
            .values()
            .filter(|record| record.published_at < older_than)
            .filter(|record| {
                parent_released(&store, &record.outcome.parent_instance_id, older_than)
            })
            .map(|record| (record.published_at, record.outcome.instance_id.clone()))
            .collect();
        due.sort();
        due.truncate(limit.max(0) as usize);
        for (_, id) in &due {
            store.external_outcomes.remove(id);
        }
        Ok(due.len() as u64)
    }

    /// Delete instances and everything hanging off them.
    ///
    /// Prune every dependent collection under the same store lock.
    async fn delete_instances_batch(&self, instance_ids: &[String]) -> Result<u64, CoreError> {
        let mut store = self.store.lock().unwrap();
        let mut deleted = 0;
        for id in instance_ids {
            if store.instances.remove(id).is_some() {
                deleted += 1;
            }
            store.checkpoints.retain(|c| &c.instance_id != id);
            store.collapsed_checkpoints.remove(id);
            store.shared_child_steps.remove(id);
            store.events.retain(|e| &e.instance_id != id);
            store.signals.remove(id);
            store.input_parks.remove(id);
            store.custom_signals.retain(|(inst, _), _| inst != id);
            store.input_requests.retain(|(inst, _), _| inst != id);
            store.control_receipts.retain(|(caller, _), _| caller != id);
            store.instance_waits.retain(|(waiter, _), _| waiter != id);
            store
                .agent_continuations
                .retain(|(instance, _), _| instance != id);
            store.run_state.remove(id);
            store
                .run_state_writes
                .retain(|(instance, _)| instance != id);
            store
                .run_state_write_log
                .retain(|(instance, _, _)| instance != id);
            store.invocation_leases.remove(id);
        }
        Ok(deleted)
    }

    /// Delete only the paired events the vocabulary names, oldest first.
    ///
    /// Lifecycle events are the run's history and go only when the instance
    /// does; a subtype this vocabulary does not name is left alone even if it
    /// is older than the cutoff.
    async fn delete_paired_events_older_than(
        &self,
        vocabulary: &EventVocabulary,
        older_than: DateTime<Utc>,
        limit: i64,
    ) -> Result<u64, CoreError> {
        let mut store = self.store.lock().unwrap();
        let paired = [vocabulary.start_subtype(), vocabulary.end_subtype()];
        let mut doomed: Vec<i64> = store
            .events
            .iter()
            .filter(|e| e.created_at < older_than)
            .filter(|e| e.subtype.as_deref().is_some_and(|s| paired.contains(&s)))
            .filter_map(|e| e.id)
            .collect();
        doomed.sort_unstable();
        doomed.truncate(limit.max(0) as usize);
        let before = store.events.len();
        store
            .events
            .retain(|e| !e.id.is_some_and(|id| doomed.contains(&id)));
        Ok((before - store.events.len()) as u64)
    }

    async fn get_sleeping_instances_due(
        &self,
        limit: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        let now = Utc::now();
        let store = self.store.lock().unwrap();
        let mut due: Vec<_> = store
            .instances
            .values()
            .filter(|i| i.status == CoreInstanceStatus::Suspended)
            .filter(|i| i.sleep_until.is_some_and(|t| t <= now))
            .cloned()
            .collect();
        due.sort_by_key(|i| i.sleep_until);
        Ok(due.into_iter().take(limit.max(0) as usize).collect())
    }

    /// Selects and leases in a single critical section.
    ///
    /// Holding the store lock across both halves is what makes this a claim
    /// rather than a scan: no other caller can observe -- or claim -- a row
    /// between its selection and its new deadline. Selecting and then leasing
    /// under two separate locks would leave rows briefly unclaimed and, worse,
    /// briefly deadline-less.
    async fn claim_sleeping_instances_due(
        &self,
        limit: i64,
        retry_at: DateTime<Utc>,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        self.claim_sleeping_instances_due_of(limit, retry_at, None)
            .await
    }

    async fn claim_sleeping_instances_due_of(
        &self,
        limit: i64,
        retry_at: DateTime<Utc>,
        tenants: Option<&[String]>,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        let now = Utc::now();
        let mut store = self.store.lock().unwrap();

        // Same candidate set and ordering as `get_sleeping_instances_due`:
        // earliest deadline first, so a backlog drains in the order it fell due.
        let mut candidates: Vec<_> = store
            .instances
            .values()
            .filter(|i| i.status == CoreInstanceStatus::Suspended)
            .filter(|i| i.sleep_until.is_some_and(|t| t <= now))
            .filter(|i| tenants.is_none_or(|tenants| tenants.contains(&i.tenant_id)))
            .map(|i| (i.instance_id.clone(), i.sleep_until))
            .collect();
        candidates.sort_by_key(|(_, sleep_until)| *sleep_until);

        let mut claimed = Vec::new();
        for (instance_id, _) in candidates.into_iter().take(limit.max(0) as usize) {
            let Some(instance) = store.instances.get_mut(&instance_id) else {
                continue;
            };
            instance.sleep_until = Some(retry_at);
            // Cloned after the stamp, so the record carries the lease it was
            // claimed under rather than the deadline it was selected on.
            claimed.push(instance.clone());
            if let Some(park) = store.input_parks.get_mut(&instance_id) {
                park.wake_scheduled = true;
            }
        }
        Ok(claimed)
    }

    async fn prepare_retry_from_step(
        &self,
        tenant_id: &str,
        instance_id: &str,
        plan: &crate::persistence::RetryTruncationPlan,
        vocabulary: &EventVocabulary,
    ) -> Result<crate::persistence::RetryPrepareOutcome, CoreError> {
        use std::collections::{HashMap, HashSet};

        if plan.from_step < 1 {
            return Err(CoreError::ValidationError {
                field: "fromStep".into(),
                message: "fromStep must be >= 1".into(),
            });
        }

        let mut store = self.store.lock().unwrap();
        let instance = store
            .instances
            .get(instance_id)
            .filter(|inst| inst.tenant_id == tenant_id)
            .ok_or_else(|| CoreError::InstanceNotFound {
                instance_id: instance_id.to_string(),
            })?;
        if instance.status != CoreInstanceStatus::Failed {
            return Err(CoreError::InvalidInstanceState {
                instance_id: instance_id.to_string(),
                expected: "failed".to_string(),
                actual: format!("{:?}", instance.status).to_lowercase(),
            });
        }

        let target_steps: HashSet<&str> = plan.target_step_ids.iter().map(String::as_str).collect();
        let use_scopes = !plan.target_step_scopes.is_empty();
        let target_scopes = &plan.target_step_scopes;
        let mut state_ops: HashSet<String> = plan
            .state_operation_ids
            .iter()
            .filter(|op| op.as_str() != BASELINE_STATE_OPERATION_ID)
            .cloned()
            .collect();

        // Build scope ancestry map from all events on this instance so child scopes
        // opened by a target root step (e.g., Split / While / EmbedWorkflow) are
        // identified and truncated alongside the root step.
        // Only `scope_enter` / `scope_exit` events record the scope's own container
        // `step_id`; child step events record the child step executing inside the scope.
        let mut scope_parent: HashMap<String, Option<String>> = HashMap::new();
        let mut scope_step: HashMap<String, String> = HashMap::new();
        for ev in store.events.iter().filter(|e| e.instance_id == instance_id) {
            if let Some(json) = payload_json(ev)
                && let Some(scope_id) = json.get("scope_id").and_then(|v| v.as_str())
            {
                let parent = json
                    .get("parent_scope_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                scope_parent.entry(scope_id.to_string()).or_insert(parent);
                if matches!(ev.subtype.as_deref(), Some("scope_enter" | "scope_exit"))
                    && let Some(step_id) = json
                        .get(vocabulary.correlation_key())
                        .or_else(|| json.get("step_id"))
                        .and_then(|v| v.as_str())
                {
                    scope_step
                        .entry(scope_id.to_string())
                        .or_insert_with(|| step_id.to_string());
                }
            }
        }
        let is_target_scope = |scope_id: &str| -> bool {
            if use_scopes {
                return target_scopes.iter().any(|t| {
                    checkpoint_scope::scope_id_passes_through_target(
                        scope_id,
                        t,
                        Some(&scope_parent),
                        Some(&scope_step),
                    )
                });
            }
            let mut cur = Some(scope_id.to_string());
            let mut hops = 0;
            while let Some(id) = cur {
                if hops > 64 {
                    break;
                }
                hops += 1;
                let parent = scope_parent.get(&id).and_then(|p| p.clone());
                if parent.is_none() {
                    return scope_step
                        .get(&id)
                        .is_some_and(|sid| target_steps.contains(sid.as_str()));
                }
                if scope_step
                    .get(&id)
                    .is_some_and(|sid| target_steps.contains(sid.as_str()))
                {
                    return true;
                }
                cur = parent;
            }
            false
        };
        let is_scoped_record_target = |step_id: &str, scope_id: Option<&str>| -> bool {
            if !use_scopes {
                return target_steps.contains(step_id) || scope_id.is_some_and(is_target_scope);
            }
            match scope_id {
                None => target_scopes
                    .iter()
                    .any(|t| t.step_id == step_id && t.loop_path.is_empty()),
                Some(sid) => target_scopes.iter().any(|t| {
                    (t.step_id == step_id
                        && !t.loop_path.is_empty()
                        && checkpoint_scope::scope_id_matches_loop_path(
                            sid,
                            &t.loop_path,
                            Some(&scope_parent),
                            Some(&scope_step),
                        ))
                        || checkpoint_scope::scope_id_passes_through_target(
                            sid,
                            t,
                            Some(&scope_parent),
                            Some(&scope_step),
                        )
                }),
            }
        };
        let record_targets = &plan.record_targets;
        let is_checkpoint_target = |cid: &str| -> bool {
            if crate::persistence::RetryRecordsCleared::is_target(record_targets, cid) {
                return true;
            }
            if use_scopes {
                checkpoint_scope::checkpoint_matches_targets(cid, target_scopes)
            } else {
                checkpoint_scope::root_step_id(cid)
                    .is_some_and(|sid| target_steps.contains(sid.as_str()))
            }
        };
        // What the passes of the cleared checkpoints recorded elsewhere.
        let mut cleared = crate::persistence::RetryRecordsCleared::default();

        // 1. Archive existing paired step records for target steps before truncating events.
        let paired = pair_records(&store, instance_id, vocabulary);
        let mut archived_attempts = 0usize;
        let is_manual_retry = store
            .instances
            .get(instance_id)
            .is_some_and(|inst| inst.retried_at.is_some());
        for rec in paired {
            let matches_target = plan.from_step == 1
                || is_scoped_record_target(rec.correlation_id.as_str(), rec.scope_id.as_deref());
            if !matches_target {
                continue;
            }
            let next_attempt = store
                .step_attempts
                .iter()
                .filter(|a| {
                    a.instance_id == instance_id
                        && a.step_id == rec.correlation_id
                        && a.scope_id == rec.scope_id
                })
                .map(|a| a.attempt)
                .max()
                .unwrap_or(0)
                + 1;
            let status_str = match rec.status {
                PairedRecordStatus::Completed => "completed",
                PairedRecordStatus::Failed => "failed",
                PairedRecordStatus::Running => "failed",
            };
            let effective_error = rec.error.clone().or_else(|| {
                let outputs = rec.outputs.as_ref()?;
                if outputs
                    .get(vocabulary.error_flag_key())
                    .and_then(|v| v.as_bool())
                    != Some(true)
                {
                    return None;
                }
                Some(
                    outputs
                        .get(vocabulary.error_key())
                        .cloned()
                        .unwrap_or_else(|| {
                            serde_json::json!(format!(
                                "Output reported {}=true",
                                vocabulary.error_flag_key()
                            ))
                        }),
                )
            });
            let error_text = effective_error.as_ref().map(|e| {
                e.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| e.to_string())
            });
            store
                .step_attempts
                .push(crate::persistence::StepAttemptRecord {
                    instance_id: instance_id.to_string(),
                    step_id: rec.correlation_id,
                    scope_id: rec.scope_id,
                    parent_scope_id: rec.parent_scope_id,
                    step_name: rec.label,
                    step_type: rec.kind,
                    attempt: next_attempt,
                    status: status_str.to_string(),
                    started_at: rec.started_at,
                    completed_at: rec.completed_at,
                    duration_ms: rec.duration_ms,
                    waited_ms_before: None,
                    manual: is_manual_retry,
                    error: error_text,
                });
            archived_attempts += 1;
        }

        // 2. Truncate checkpoints belonging to target_step_ids (or all when from_step == 1),
        // plus every Kind::Capture branch pair (`_c`, `x_c`, `each~i_c`) so the retried run
        // cannot jump past the retried step via a stale snapshot, and collect SHA-256 operation
        // IDs for any deleted `state` / `state-local` checkpoints.
        store.checkpoints.retain(|cp| {
            if cp.instance_id != instance_id {
                return true;
            }
            let doomed = plan.from_step == 1
                || checkpoint_scope::is_capture_checkpoint(&cp.checkpoint_id)
                || is_checkpoint_target(&cp.checkpoint_id);
            if doomed {
                cleared.note(record_targets, &cp.checkpoint_id);
            }
            if doomed && checkpoint_scope::is_state_checkpoint_kind(&cp.checkpoint_id) {
                let op_id = checkpoint_scope::state_operation_id_hash(&cp.checkpoint_id);
                if op_id != BASELINE_STATE_OPERATION_ID {
                    state_ops.insert(op_id);
                }
            }
            !doomed
        });
        state_ops.extend(
            cleared
                .state_operation_ids
                .iter()
                .filter(|op| op.as_str() != BASELINE_STATE_OPERATION_ID)
                .cloned(),
        );
        let remaining_checkpoint_id = store
            .checkpoints
            .iter()
            .filter(|cp| cp.instance_id == instance_id)
            .max_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
            })
            .map(|cp| cp.checkpoint_id.clone());

        // 3. Truncate paired debug events / scope events belonging to target_step_ids.
        let paired_subtypes = [vocabulary.start_subtype(), vocabulary.end_subtype()];
        store.events.retain(|ev| {
            if ev.instance_id != instance_id {
                return true;
            }
            let is_step_or_scope = ev.subtype.as_deref().is_some_and(|s| {
                paired_subtypes.contains(&s) || s == "scope_enter" || s == "scope_exit"
            });
            if !is_step_or_scope {
                return true;
            }
            if plan.from_step == 1 {
                return false;
            }
            let Some(json) = payload_json(ev) else {
                return true;
            };
            let ev_step_id = json
                .get(vocabulary.correlation_key())
                .or_else(|| json.get("step_id"))
                .and_then(|v| v.as_str());
            let ev_scope_id = json.get("scope_id").and_then(|v| v.as_str());
            let ev_parent_scope_id = json.get("parent_scope_id").and_then(|v| v.as_str());
            if use_scopes {
                let direct_match =
                    ev_step_id.is_some_and(|sid| is_scoped_record_target(sid, ev_scope_id));
                let scope_match = ev_scope_id.is_some_and(is_target_scope);
                let parent_match = ev_parent_scope_id.is_some_and(is_target_scope);
                !(direct_match || scope_match || parent_match)
            } else {
                let step_match = ev_step_id.is_some_and(|sid| target_steps.contains(sid));
                let scope_match = ev_scope_id.is_some_and(is_target_scope);
                let parent_match = ev_parent_scope_id.is_some_and(is_target_scope);
                !(step_match || scope_match || parent_match)
            }
        });

        // 4. Truncate instance_state_writes for target SetState steps (or all non-baseline
        // writes when from_step == 1) and rebuild run_state.
        let mut deleted_any = false;
        if plan.from_step == 1 {
            store.run_state_writes.retain(|(iid, op)| {
                if iid == instance_id && op != BASELINE_STATE_OPERATION_ID {
                    deleted_any = true;
                    false
                } else {
                    true
                }
            });
            store
                .run_state_write_log
                .retain(|(iid, op, _)| !(iid == instance_id && op != BASELINE_STATE_OPERATION_ID));
        } else if !state_ops.is_empty() {
            store.run_state_writes.retain(|(iid, op)| {
                if iid == instance_id
                    && op != BASELINE_STATE_OPERATION_ID
                    && state_ops.contains(op.as_str())
                {
                    deleted_any = true;
                    false
                } else {
                    true
                }
            });
            store.run_state_write_log.retain(|(iid, op, _)| {
                !(iid == instance_id
                    && op != BASELINE_STATE_OPERATION_ID
                    && state_ops.contains(op.as_str()))
            });
        }
        if deleted_any || plan.from_step == 1 {
            let mut rebuilt = serde_json::Map::new();
            let mut has_remaining = false;
            for (iid, _, patch) in &store.run_state_write_log {
                if iid == instance_id {
                    has_remaining = true;
                    patch.apply_to(&mut rebuilt);
                }
            }
            if has_remaining {
                store.run_state.insert(
                    instance_id.to_string(),
                    crate::persistence::run_state::RunStateRecord {
                        state: rebuilt,
                        updated_at: Utc::now(),
                    },
                );
            } else {
                store.run_state.remove(instance_id);
            }
        }

        // 5. Clear continuations, parks, signals, and target waits / input requests.
        store
            .agent_continuations
            .retain(|(iid, _), _| iid != instance_id);
        store.input_parks.remove(instance_id);
        store.signals.remove(instance_id);
        store.custom_signals.retain(|(iid, cid), _| {
            if iid != instance_id {
                return true;
            }
            if plan.from_step == 1 {
                return false;
            }
            !(is_checkpoint_target(cid) || cleared.signal_ids.contains(cid))
        });
        store.input_requests.retain(|(iid, _), req| {
            if iid != instance_id {
                return true;
            }
            if plan.from_step == 1 {
                return false;
            }
            !(is_checkpoint_target(&req.spec.signal_id)
                || cleared.signal_ids.contains(&req.spec.signal_id))
        });
        store.instance_waits.retain(|(waiter, wait_id), _| {
            if waiter != instance_id {
                return true;
            }
            if plan.from_step == 1 {
                return false;
            }
            !(is_checkpoint_target(wait_id) || cleared.wait_ids.contains(wait_id))
        });

        // 6. Reset instance status to Suspended with ManualResume so LaunchKind::Resume
        // can re-enqueue it without violating single-instance/image bindings.
        let inst = store.instances.get_mut(instance_id).unwrap();
        inst.status = CoreInstanceStatus::Suspended;
        inst.wake_reason = Some(crate::domain::WakeReason::ManualResume);
        inst.termination_reason = None;
        inst.exit_code = None;
        inst.error = None;
        inst.output = None;
        inst.finished_at = None;
        inst.sleep_until = None;
        inst.checkpoint_id = remaining_checkpoint_id.clone();
        inst.recovery_attempts = 0;
        inst.recovery_marker = None;
        inst.retried_at = Some(plan.retried_at);
        inst.retried_from_step = Some(plan.from_step);
        store.revoke_inactive_execution(instance_id);

        Ok(crate::persistence::RetryPrepareOutcome {
            checkpoint_id: remaining_checkpoint_id,
            retried_at: plan.retried_at,
            archived_attempts,
        })
    }

    async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<crate::persistence::StepAttemptRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        if !store
            .instances
            .get(instance_id)
            .is_some_and(|i| i.tenant_id == tenant_id)
        {
            return Err(CoreError::InstanceNotFound {
                instance_id: instance_id.to_string(),
            });
        }
        Ok(store
            .step_attempts
            .iter()
            .filter(|a| a.instance_id == instance_id)
            .cloned()
            .collect())
    }
}

/// Events for one instance that satisfy `filter`.
///
/// `payload_contains` is a case-insensitive substring match over the decoded
/// bytes; scope predicates compare the corresponding payload keys.
fn filtered_events<'s>(
    store: &'s Store,
    instance_id: &str,
    filter: &ListEventsFilter,
) -> Vec<&'s EventRecord> {
    store
        .events
        .iter()
        .filter(|e| e.instance_id == instance_id)
        .filter(|e| {
            filter
                .event_type
                .as_ref()
                .is_none_or(|t| &e.event_type == t)
        })
        .filter(|e| {
            filter
                .subtype
                .as_deref()
                .is_none_or(|s| e.subtype.as_deref() == Some(s))
        })
        .filter(|e| filter.created_after.is_none_or(|t| e.created_at >= t))
        .filter(|e| filter.created_before.is_none_or(|t| e.created_at < t))
        .filter(|e| {
            filter.payload_contains.as_ref().is_none_or(|needle| {
                payload_text(e)
                    .is_some_and(|text| text.to_lowercase().contains(&needle.to_lowercase()))
            })
        })
        .filter(|e| {
            filter
                .scope_id
                .as_deref()
                .is_none_or(|want| payload_str(e, "scope_id").as_deref() == Some(want))
        })
        .filter(|e| {
            filter
                .parent_scope_id
                .as_deref()
                .is_none_or(|want| payload_str(e, "parent_scope_id").as_deref() == Some(want))
        })
        .filter(|e| !filter.root_scopes_only || payload_str(e, "parent_scope_id").is_none())
        .collect()
}

fn payload_text(event: &EventRecord) -> Option<String> {
    let bytes = event.payload.as_ref()?;
    String::from_utf8(bytes.clone()).ok()
}

fn payload_json(event: &EventRecord) -> Option<serde_json::Value> {
    serde_json::from_str(&payload_text(event)?).ok()
}

fn payload_str(event: &EventRecord, key: &str) -> Option<String> {
    payload_json(event)?.get(key)?.as_str().map(str::to_string)
}

/// Pair each start event with its end event, using only the names the caller
/// supplied.
///
/// This function is the reason the in-memory backend is worth having: it
/// implements the pairing rule independently, so a vocabulary key that the
/// kernel secretly special-cased would show up here as a name this code had to
/// know. It knows none of them — every key comes from `vocabulary`.
///
/// A start and an end are the same record when their correlation values match
/// *and* their scopes match, so the same step id inside two different loop
/// iterations stays two records.
///
/// Each (correlation, scope) is one record, however often it was emitted: a
/// resumed run replays its completed steps and re-enters a parked one, which
/// emits their start (and end) again. The record opens at the first start and
/// closes at the first end after it; later starts and ends are replays.
fn pair_records(
    store: &Store,
    instance_id: &str,
    vocabulary: &EventVocabulary,
) -> Vec<PairedRecordSummary> {
    let of_subtype = |subtype: &str| -> Vec<&EventRecord> {
        store
            .events
            .iter()
            .filter(|e| e.instance_id == instance_id)
            .filter(|e| e.subtype.as_deref() == Some(subtype))
            .collect()
    };
    let ends = of_subtype(vocabulary.end_subtype());

    let mut records = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for start in of_subtype(vocabulary.start_subtype()) {
        let correlation_id = payload_str(start, vocabulary.correlation_key()).unwrap_or_default();
        let scope_id = payload_str(start, "scope_id");
        if !seen.insert((correlation_id.clone(), scope_id.clone())) {
            continue;
        }

        let end = ends.iter().find(|e| {
            e.id > start.id
                && payload_str(e, vocabulary.correlation_key()).unwrap_or_default()
                    == correlation_id
                && payload_str(e, "scope_id") == scope_id
        });

        let outputs = end
            .and_then(|e| payload_json(e).and_then(|j| j.get(vocabulary.outputs_key()).cloned()));
        let error = end.and_then(|e| {
            payload_json(e)
                .and_then(|j| j.get(vocabulary.error_key()).cloned())
                .filter(|v| !v.is_null())
        });
        // A producer may report failure by flagging its output rather than by
        // populating the error key.
        let output_failed = outputs
            .as_ref()
            .and_then(|o| o.get(vocabulary.error_flag_key()))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        let status = match end {
            None => PairedRecordStatus::Running,
            Some(_) if error.is_some() || output_failed => PairedRecordStatus::Failed,
            Some(_) => PairedRecordStatus::Completed,
        };

        let completed_at = end.map(|e| e.created_at);
        let epoch_ms =
            |e: &EventRecord, key: &str| -> Option<i64> { payload_json(e)?.get(key)?.as_i64() };

        records.push(PairedRecordSummary {
            correlation_id,
            label: payload_str(start, vocabulary.label_key()),
            kind: payload_str(start, vocabulary.kind_key()).unwrap_or_default(),
            status,
            started_at: start.created_at,
            completed_at,
            duration_ms: completed_at.map(|done| (done - start.created_at).num_milliseconds()),
            launched_at_ms: end.and_then(|e| epoch_ms(e, vocabulary.launched_at_key())),
            settled_at_ms: end.and_then(|e| epoch_ms(e, vocabulary.settled_at_key())),
            inputs: payload_json(start).and_then(|j| j.get(vocabulary.inputs_key()).cloned()),
            outputs,
            error,
            scope_id,
            parent_scope_id: payload_str(start, "parent_scope_id"),
        });
    }
    records
}

fn matches_filter(record: &PairedRecordSummary, filter: &ListPairedRecordsFilter) -> bool {
    filter.status.is_none_or(|s| s == record.status)
        && filter.kind.as_ref().is_none_or(|k| &record.kind == k)
        && filter
            .scope_id
            .as_deref()
            .is_none_or(|s| record.scope_id.as_deref() == Some(s))
        && filter
            .parent_scope_id
            .as_deref()
            .is_none_or(|s| record.parent_scope_id.as_deref() == Some(s))
        && (!filter.root_scopes_only || record.parent_scope_id.is_none())
        && filter
            .correlation_ids
            .as_ref()
            .is_none_or(|ids| ids.contains(&record.correlation_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    /// Instances sharing a `created_at` fall back to the id, compared bytewise.
    ///
    /// The tie is forced by stamping the store directly. Registrations *do*
    /// tie through the trait — `Utc::now()` resolves to a microsecond on
    /// macOS, and four back-to-back registrations land inside one tick
    /// roughly one run in five — but "roughly" is not a test. Reaching into
    /// `Store` makes it every run, which is the only way this pins anything.
    ///
    /// The ids are the ones the shared conformance sequence uses, and they
    /// order differently bytewise than under a text collation. That matters
    /// for the other backend rather than this one: `String::cmp` is bytewise
    /// and has no alternative, while a SQL backend has to ask for the byte
    /// order explicitly. Pinning the same expectation on both sides is what
    /// makes them comparable.
    #[tokio::test]
    async fn in_memory_instances_sharing_a_timestamp_break_the_tie_bytewise() {
        let backend = InMemoryPersistence::new();
        let tenant = "instance-tie";
        for suffix in ["Step-A", "step-a", "stepA", "step_a"] {
            backend.register_instance(suffix, tenant).await.unwrap();
        }
        // One timestamp for every row: the tie-break alone decides the order.
        let shared_at = Utc::now();
        {
            let mut store = backend.store.lock().unwrap();
            for instance in store.instances.values_mut() {
                instance.created_at = shared_at;
            }
        }

        let listed = backend
            .list_instances(Some(tenant), None, 50, 0)
            .await
            .unwrap();
        let order: Vec<&str> = listed.iter().map(|i| i.instance_id.as_str()).collect();
        assert_eq!(
            order,
            ["step_a", "stepA", "step-a", "Step-A"],
            "tied instances must break the tie on the id compared bytewise"
        );

        // The same order has to survive paging, which is the reason it is
        // pinned: an OFFSET over a partial order skips and repeats rows.
        let mut paged = Vec::new();
        for offset in 0..4 {
            let page = backend
                .list_instances(Some(tenant), None, 1, offset)
                .await
                .unwrap();
            paged.push(page[0].instance_id.clone());
        }
        assert_eq!(paged, order, "paging must tile the tie-broken order");
    }

    /// A collapse deletes exactly what its closure covers, keeps the recorded
    /// row, rows with no address and other instances' rows, and the deleted
    /// rows still count toward progress.
    #[tokio::test]
    async fn a_scope_collapse_deletes_only_covered_rows_and_keeps_progress() {
        let backend = InMemoryPersistence::new();
        for id in ["run", "other"] {
            backend.register_instance(id, "collapse").await.unwrap();
        }
        let split = "s".to_string();
        let inside: Vec<String> = (0..3)
            .map(|i| format!("s~{i}.x"))
            .chain(["s_a1".to_string(), "s.child_e2".to_string()])
            .collect();
        let outside = [
            "a".to_string(),
            "s-2~0.x".to_string(),
            "s~1.x_w".to_string(),
            "not a key".to_string(),
        ];
        for id in inside.iter().chain(&outside) {
            for instance in ["run", "other"] {
                backend.save_checkpoint(instance, id, b"x").await.unwrap();
            }
        }
        // Stored with the plain upsert, which never collapses: this exercises
        // the primitive on its own.
        backend
            .save_checkpoint("run", &split, b"all")
            .await
            .unwrap();
        let progress = backend.checkpoint_progress("run").await.unwrap();

        let closure = checkpoint_scope::closure(&split).unwrap();
        let removed = backend
            .store
            .lock()
            .unwrap()
            .collapse_scope("run", &split, &closure);

        assert_eq!(removed, inside.len());
        let left: std::collections::BTreeSet<String> = backend
            .list_checkpoints("run", None, 100, 0, None, None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.checkpoint_id)
            .collect();
        let expected: std::collections::BTreeSet<String> =
            outside.iter().cloned().chain([split.clone()]).collect();
        assert_eq!(left, expected);
        assert_eq!(
            backend
                .count_checkpoints("other", None, None, None)
                .await
                .unwrap(),
            (inside.len() + outside.len()) as i64,
            "another instance's rows are untouched"
        );
        assert_eq!(
            backend.checkpoint_progress("run").await.unwrap(),
            progress,
            "a collapse does not lower progress"
        );
        backend.save_checkpoint("run", "later", b"x").await.unwrap();
        assert_eq!(
            backend.checkpoint_progress("run").await.unwrap(),
            progress + 1
        );
    }

    /// Run the backend contract against the in-memory implementation.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_conformance_sequence() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::run_conformance_sequence(&backend).await;
        crate::persistence::conformance::run_lifecycle_command_sequence(&backend).await;
        crate::persistence::conformance::run_parked_cancellation_sequence(&backend).await;
        crate::persistence::conformance::run_parked_pause_sequence(&backend).await;
        crate::persistence::conformance::run_control_receipt_sequence(&backend).await;
        crate::persistence::conformance::run_parent_link_sequence(&backend).await;
        crate::persistence::conformance::run_external_outcome_sequence(&backend).await;
        crate::persistence::conformance::run_retention_pin_sequence(&backend).await;
        crate::persistence::conformance::run_prune_pinned_sequence(&backend).await;
        crate::persistence::conformance::run_lifecycle_policy_matrix(&backend).await;
        crate::persistence::conformance::run_wake_reason_sequence(&backend).await;
    }

    /// The paired-record rule, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_paired_record_rule() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::paired::run_all(&backend).await;
    }

    /// Durability lifecycle contract, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_durability_contract() {
        let backend = std::sync::Arc::new(InMemoryPersistence::new());
        crate::persistence::conformance::durability::run_all(backend.as_ref()).await;
        crate::persistence::conformance::durability::record_checkpoint_concurrent_writers_agree(
            backend,
        )
        .await;
    }

    /// Scope collapse contract, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_scope_collapse_contract() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::scope_collapse::run_all(&backend).await;
    }

    /// Agent continuations, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_agent_continuations_contract() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::continuations::run_all(&backend).await;
    }

    /// Run state, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_run_state_contract() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::run_state::run_all(&backend).await;
    }

    /// A retry over records kept under keys of the run's own, on the
    /// in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_retry_records_contract() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::retry_records::run_all(&backend).await;
    }

    /// Durable instance waits, on the in-memory backend.
    #[tokio::test]
    async fn in_memory_backend_satisfies_the_instance_wait_contract() {
        let backend = std::sync::Arc::new(InMemoryPersistence::new());
        crate::persistence::conformance::waits::run_all(backend.as_ref()).await;
        let hook = backend.clone();
        let lose_wake = move |waiter: String| {
            let backend = hook.clone();
            Box::pin(async move { backend.lose_wait_wake(&waiter) })
                as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        };
        crate::persistence::conformance::waits::reconciler_rotation(backend.as_ref(), &lose_wake)
            .await;
    }

    /// Publishing a never-launched child's outcome and launching it race to
    /// exactly one winner, and no id ends with both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn in_memory_launch_fence_race_has_one_winner() {
        use crate::persistence::{
            ExternalOutcome, ExternalOutcomeKind, ParentLink, PublishOutcome,
        };
        let backend = std::sync::Arc::new(InMemoryPersistence::new());
        backend.register_instance("parent", "tenant").await.unwrap();
        let admitted_at = Utc::now();
        for i in 0..500 {
            let child = format!("child-{i}");
            let publish = {
                let (backend, child) = (backend.clone(), child.clone());
                tokio::spawn(async move {
                    backend
                        .publish_external_outcome(&ExternalOutcome {
                            instance_id: child,
                            tenant_id: "tenant".into(),
                            parent_instance_id: "parent".into(),
                            outcome: ExternalOutcomeKind::NotStarted,
                            reason: None,
                            admitted_at,
                            workflow_id: None,
                            workflow_version: None,
                            run_label: None,
                        })
                        .await
                        .unwrap()
                })
            };
            let launch = {
                let (backend, child) = (backend.clone(), child.clone());
                tokio::spawn(async move {
                    backend
                        .try_register_child_instance(
                            &child,
                            "tenant",
                            None,
                            None,
                            &ParentLink {
                                parent_instance_id: "parent".into(),
                                parent_close_policy: "cancel".into(),
                                admitted_at,
                            },
                        )
                        .await
                })
            };
            match (publish.await.unwrap(), launch.await.unwrap()) {
                (PublishOutcome::Launched, Ok(true))
                | (PublishOutcome::Published, Err(CoreError::InvalidInstanceState { .. })) => {}
                other => panic!("iteration {i}: {other:?}"),
            }
            let store = backend.store.lock().unwrap();
            assert!(
                store.instances.contains_key(&child)
                    != store.external_outcomes.contains_key(&child)
            );
        }
    }

    /// Parallel wakers racing for one instance must produce a single winner.
    ///
    /// Multi-threaded on purpose: a current-thread runtime serializes the
    /// contenders and the race never happens.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn in_memory_backend_claims_a_sleeping_instance_atomically() {
        let backend = std::sync::Arc::new(InMemoryPersistence::new());
        crate::persistence::conformance::run_concurrent_claim_sequence(backend).await;
    }

    /// A claim scoped to a tenant takes only that tenant's due instances.
    #[tokio::test]
    async fn in_memory_claims_by_tenant() {
        let backend = InMemoryPersistence::new();
        crate::persistence::conformance::run_claim_by_tenant_sequence(&backend).await;
    }

    /// A batch claim must never expose a row without a wake deadline.
    ///
    /// Multi-threaded on purpose: the reader has to be schedulable while the
    /// claim is mid-flight, or it cannot see the window it is watching for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn in_memory_backend_leases_a_batch_without_stranding_it() {
        let backend = std::sync::Arc::new(InMemoryPersistence::new());
        crate::persistence::conformance::run_batch_claim_never_strands_sequence(backend).await;
    }

    fn foreign_vocabulary() -> EventVocabulary {
        // Shares nothing with the workflow DSL: if any name were baked into the
        // pairing, none of these records would pair.
        EventVocabulary::new(crate::persistence::EventVocabularySpec {
            start_subtype: "unit_open",
            end_subtype: "unit_close",
            correlation_key: "unit_id",
            kind_key: "flavour",
            label_key: "caption",
            inputs_key: "given",
            outputs_key: "produced",
            error_key: "trouble",
            error_flag_key: "_broke",
            launched_at_key: "began_ms",
            settled_at_key: "ended_ms",
        })
        .expect("a vocabulary of identifiers is valid")
    }

    async fn append(backend: &InMemoryPersistence, subtype: &str, payload: serde_json::Value) {
        backend
            .insert_event(&EventRecord {
                id: None,
                instance_id: "inst".to_string(),
                event_type: crate::domain::EventType::Custom,
                checkpoint_id: None,
                payload: Some(payload.to_string().into_bytes()),
                created_at: Utc::now(),
                subtype: Some(subtype.to_string()),
            })
            .await
            .expect("append");
    }

    #[tokio::test]
    async fn pairs_and_retires_events_with_non_identifier_names() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "tenant").await.unwrap();
        let vocabulary = EventVocabulary::new(crate::persistence::EventVocabularySpec {
            start_subtype: "unit-open",
            end_subtype: "unit-close",
            correlation_key: "unit.id",
            kind_key: "kind name",
            label_key: "étiquette",
            inputs_key: "in'put",
            outputs_key: "out.put",
            error_key: "failure detail",
            error_flag_key: "is-error",
            launched_at_key: "began.ms",
            settled_at_key: "settled.ms",
        })
        .unwrap();
        append(
            &backend,
            "unit-open",
            serde_json::json!({
                "unit.id": "u1", "kind name": "work", "étiquette": "label", "in'put": {"x": 1},
            }),
        )
        .await;
        append(
            &backend,
            "unit-close",
            serde_json::json!({
                "unit.id": "u1", "out.put": {"x": 2},
            }),
        )
        .await;
        let filter = ListPairedRecordsFilter::default();
        let records = backend
            .list_paired_records("inst", &vocabulary, &filter, 10, 0)
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, PairedRecordStatus::Completed);
        assert_eq!(records[0].label.as_deref(), Some("label"));
        assert_eq!(records[0].outputs, Some(serde_json::json!({"x": 2})));
        assert_eq!(
            backend
                .count_paired_records("inst", &vocabulary, &filter)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            backend
                .delete_paired_events_older_than(&vocabulary, Utc::now() + Duration::seconds(1), 10)
                .await
                .unwrap(),
            2
        );
    }

    /// Pairing must be driven entirely by the supplied names.
    #[tokio::test]
    async fn pairs_records_under_a_vocabulary_that_shares_nothing_with_the_dsl() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "t").await.unwrap();
        let vocabulary = foreign_vocabulary();

        append(
            &backend,
            "unit_open",
            serde_json::json!({"unit_id": "u1", "flavour": "Agent", "caption": "first",
                               "given": {"a": 1}, "scope_id": "s1"}),
        )
        .await;
        append(
            &backend,
            "unit_close",
            serde_json::json!({"unit_id": "u1", "produced": {"ok": true},
                               "scope_id": "s1", "began_ms": 10, "ended_ms": 20}),
        )
        .await;
        append(
            &backend,
            "unit_open",
            serde_json::json!({"unit_id": "u2", "flavour": "Split"}),
        )
        .await;

        let filter = ListPairedRecordsFilter::default();
        let records = backend
            .list_paired_records("inst", &vocabulary, &filter, 50, 0)
            .await
            .expect("list");
        assert_eq!(records.len(), 2);

        let closed = records
            .iter()
            .find(|r| r.correlation_id == "u1")
            .expect("u1 must pair");
        assert_eq!(closed.status, PairedRecordStatus::Completed);
        assert_eq!(closed.kind, "Agent");
        assert_eq!(closed.label.as_deref(), Some("first"));
        assert_eq!(closed.inputs, Some(serde_json::json!({"a": 1})));
        assert_eq!(closed.outputs, Some(serde_json::json!({"ok": true})));
        assert_eq!(closed.launched_at_ms, Some(10));
        assert_eq!(closed.settled_at_ms, Some(20));

        let open = records
            .iter()
            .find(|r| r.correlation_id == "u2")
            .expect("u2 must appear");
        assert_eq!(open.status, PairedRecordStatus::Running);
        assert_eq!(open.completed_at, None);

        assert_eq!(
            backend
                .count_paired_records("inst", &vocabulary, &filter)
                .await
                .unwrap(),
            2
        );
    }

    /// A producer that reports failure by flagging its output, rather than by
    /// populating the error key, still reads as failed.
    #[tokio::test]
    async fn output_flag_marks_a_record_failed() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "t").await.unwrap();
        let vocabulary = foreign_vocabulary();

        append(&backend, "unit_open", serde_json::json!({"unit_id": "u1"})).await;
        append(
            &backend,
            "unit_close",
            serde_json::json!({"unit_id": "u1", "produced": {"_broke": true}}),
        )
        .await;

        let records = backend
            .list_paired_records(
                "inst",
                &vocabulary,
                &ListPairedRecordsFilter::default(),
                50,
                0,
            )
            .await
            .unwrap();
        assert_eq!(records[0].status, PairedRecordStatus::Failed);
    }

    /// The same correlation id in two scopes is two records, not one.
    #[tokio::test]
    async fn scope_separates_records_sharing_a_correlation_id() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "t").await.unwrap();
        let vocabulary = foreign_vocabulary();

        for scope in ["iter-1", "iter-2"] {
            append(
                &backend,
                "unit_open",
                serde_json::json!({"unit_id": "same", "scope_id": scope}),
            )
            .await;
        }
        append(
            &backend,
            "unit_close",
            serde_json::json!({"unit_id": "same", "scope_id": "iter-1"}),
        )
        .await;

        let records = backend
            .list_paired_records(
                "inst",
                &vocabulary,
                &ListPairedRecordsFilter::default(),
                50,
                0,
            )
            .await
            .unwrap();
        assert_eq!(records.len(), 2, "one record per scope");
        let by_scope = |s: &str| {
            records
                .iter()
                .find(|r| r.scope_id.as_deref() == Some(s))
                .unwrap()
                .status
        };
        assert_eq!(by_scope("iter-1"), PairedRecordStatus::Completed);
        assert_eq!(
            by_scope("iter-2"),
            PairedRecordStatus::Running,
            "an unclosed iteration must not borrow the other's end event"
        );
    }

    /// Retention removes only what the vocabulary names.
    #[tokio::test]
    async fn the_sweep_spares_subtypes_the_vocabulary_does_not_name() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "t").await.unwrap();
        let vocabulary = foreign_vocabulary();

        append(&backend, "unit_open", serde_json::json!({"unit_id": "u1"})).await;
        append(&backend, "unit_close", serde_json::json!({"unit_id": "u1"})).await;
        append(&backend, "workflow_log", serde_json::json!({})).await;
        append(&backend, "step_debug_start", serde_json::json!({})).await;

        let deleted = backend
            .delete_paired_events_older_than(&vocabulary, Utc::now() + Duration::seconds(60), 100)
            .await
            .unwrap();
        assert_eq!(deleted, 2, "only the two subtypes this vocabulary names");

        let left = backend
            .list_events("inst", &ListEventsFilter::default(), 50, 0)
            .await
            .unwrap();
        let subtypes: Vec<_> = left.iter().filter_map(|e| e.subtype.as_deref()).collect();
        assert!(subtypes.contains(&"workflow_log"));
        assert!(
            subtypes.contains(&"step_debug_start"),
            "a foreign vocabulary must not sweep the DSL's own subtypes"
        );
    }

    #[tokio::test]
    async fn prepare_retry_from_step_truncates_from_step_and_archives_attempts() {
        use crate::persistence::RetryTruncationPlan;

        let backend = InMemoryPersistence::new();
        backend.register_instance("inst", "t").await.unwrap();
        let vocabulary = foreign_vocabulary();

        let cp1 = "step-1";
        let cp2 = "step-2";
        backend.save_checkpoint("inst", cp1, b"cp1").await.unwrap();
        backend.save_checkpoint("inst", cp2, b"cp2").await.unwrap();
        append(
            &backend,
            "unit_open",
            serde_json::json!({"unit_id": "step-1", "flavour": "step", "caption": "S1"}),
        )
        .await;
        append(
            &backend,
            "unit_close",
            serde_json::json!({"unit_id": "step-1", "produced": {"ok": true}}),
        )
        .await;
        append(
            &backend,
            "unit_open",
            serde_json::json!({"unit_id": "step-2", "flavour": "step", "caption": "S2"}),
        )
        .await;
        append(
            &backend,
            "unit_close",
            serde_json::json!({"unit_id": "step-2", "trouble": "boom", "_broke": true}),
        )
        .await;

        backend
            .update_instance_status("inst", CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        let err = backend
            .prepare_retry_from_step(
                "other-tenant",
                "inst",
                &RetryTruncationPlan {
                    from_step: 2,
                    target_step_ids: vec!["step-2".into()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::InstanceNotFound { .. }));

        let outcome = backend
            .prepare_retry_from_step(
                "t",
                "inst",
                &RetryTruncationPlan {
                    from_step: 2,
                    target_step_ids: vec!["step-2".into()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap();
        assert_eq!(outcome.checkpoint_id.as_deref(), Some(cp1));
        assert_eq!(outcome.archived_attempts, 1);

        // Non-failed instance must now be rejected.
        let non_failed = backend
            .prepare_retry_from_step(
                "t",
                "inst",
                &RetryTruncationPlan {
                    from_step: 2,
                    target_step_ids: vec!["step-2".into()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap_err();
        assert!(matches!(non_failed, CoreError::InvalidInstanceState { .. }));

        // Step 2 checkpoint removed, step 1 preserved.
        let cps = backend
            .list_checkpoints("inst", None, 10, 0, None, None)
            .await
            .unwrap();
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0].checkpoint_id, cp1);

        // Archived attempt recorded for step-2, and step-2 live paired record removed.
        let attempts = backend.list_step_attempts("t", "inst").await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].step_id, "step-2");
        assert_eq!(attempts[0].status, "failed");
        assert_eq!(attempts[0].error.as_deref(), Some("boom"));

        let paired = backend
            .list_paired_records(
                "inst",
                &vocabulary,
                &ListPairedRecordsFilter::default(),
                50,
                0,
            )
            .await
            .unwrap();
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].correlation_id, "step-1");

        let inst = backend.get_instance_meta("inst").await.unwrap().unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(inst.checkpoint_id.as_deref(), Some(cp1));
        assert_eq!(inst.retried_from_step, Some(2));
        assert!(inst.retried_at.is_some());
    }

    #[tokio::test]
    async fn prepare_retry_from_step_extracts_error_from_output_envelope() {
        use crate::domain::EventType;
        use crate::persistence::{EventRecord, RetryTruncationPlan};

        let backend = InMemoryPersistence::new();
        backend.register_instance("inst-err", "t").await.unwrap();
        backend
            .update_instance_status("inst-err", CoreInstanceStatus::Running, None)
            .await
            .unwrap();
        let vocabulary = foreign_vocabulary();
        backend
            .insert_event(&EventRecord {
                id: None,
                instance_id: "inst-err".to_string(),
                event_type: EventType::Custom,
                checkpoint_id: None,
                payload: Some(
                    serde_json::to_vec(&serde_json::json!({
                        "unit_id": "s1",
                        "flavour": "Agent",
                        "caption": "Step 1",
                    }))
                    .unwrap(),
                ),
                created_at: Utc::now(),
                subtype: Some("unit_open".to_string()),
            })
            .await
            .unwrap();
        backend
            .insert_event(&EventRecord {
                id: None,
                instance_id: "inst-err".to_string(),
                event_type: EventType::Custom,
                checkpoint_id: None,
                payload: Some(
                    serde_json::to_vec(&serde_json::json!({
                        "unit_id": "s1",
                        "produced": {
                            "_broke": true,
                            "trouble": { "message": "HTTP 502 upstream" }
                        }
                    }))
                    .unwrap(),
                ),
                created_at: Utc::now(),
                subtype: Some("unit_close".to_string()),
            })
            .await
            .unwrap();
        backend
            .update_instance_status("inst-err", CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        backend
            .prepare_retry_from_step(
                "t",
                "inst-err",
                &RetryTruncationPlan {
                    from_step: 1,
                    target_step_ids: vec!["s1".to_string()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap();

        let attempts = backend.list_step_attempts("t", "inst-err").await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, "failed");
        assert!(
            attempts[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("HTTP 502 upstream")),
            "expected extracted _error envelope message, got {:?}",
            attempts[0].error
        );
    }

    #[tokio::test]
    async fn prepare_retry_from_step_truncates_looped_state_checkpoints_and_preserves_carried_baseline()
     {
        use crate::persistence::RetryTruncationPlan;
        use crate::persistence::run_state::{RunState, StatePatch, StateWrite};

        let backend = InMemoryPersistence::new();
        backend.register_instance("inst-carry", "t").await.unwrap();
        backend
            .update_instance_status("inst-carry", CoreInstanceStatus::Running, None)
            .await
            .unwrap();

        // Seed carryStateForward baseline before any step runs.
        let baseline = serde_json::json!({"cursor": "abc", "count": 10})
            .as_object()
            .unwrap()
            .clone();
        backend
            .seed_carried_state("t", "inst-carry", baseline)
            .unwrap();

        // Step 2: looped SetState inside While loop writes via checkpoint key + apply_state.
        let loop_state_cp = "loop~0.loop-set_s".to_string();
        let loop_state_op = checkpoint_scope::state_operation_id_hash(&loop_state_cp);
        backend
            .save_checkpoint("inst-carry", &loop_state_cp, b"{}")
            .await
            .unwrap();
        let patch2 = StatePatch::from_object(
            serde_json::json!({"stage": "looped", "count": 99})
                .as_object()
                .unwrap(),
        );
        assert_eq!(
            backend
                .apply_state("t", "inst-carry", &loop_state_op, &patch2)
                .await
                .unwrap(),
            StateWrite::Applied
        );

        backend
            .update_instance_status("inst-carry", CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        let vocabulary = foreign_vocabulary();
        // Notice state_operation_ids is intentionally empty — truncation of the looped
        // state write is derived from the deleted `state` checkpoint belonging to `"loop"`.
        backend
            .prepare_retry_from_step(
                "t",
                "inst-carry",
                &RetryTruncationPlan {
                    from_step: 2,
                    target_step_ids: vec!["loop".to_string()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap();

        // Baseline keys must survive, while looped step 2 keys must be reverted!
        let st = backend
            .get_state("t", "inst-carry")
            .await
            .unwrap()
            .expect("baseline state must survive retry truncation");
        assert_eq!(st.state.get("cursor"), Some(&serde_json::json!("abc")));
        assert_eq!(st.state.get("count"), Some(&serde_json::json!(10)));
        assert!(!st.state.contains_key("stage"));

        // Re-running the looped SetState step after retry must apply cleanly (not Replayed).
        backend
            .update_instance_status("inst-carry", CoreInstanceStatus::Running, None)
            .await
            .unwrap();
        let patch2_retry = StatePatch::from_object(
            serde_json::json!({"stage": "retried-ok", "count": 42})
                .as_object()
                .unwrap(),
        );
        assert_eq!(
            backend
                .apply_state("t", "inst-carry", &loop_state_op, &patch2_retry)
                .await
                .unwrap(),
            StateWrite::Applied
        );
        let st2 = backend.get_state("t", "inst-carry").await.unwrap().unwrap();
        assert_eq!(st2.state.get("cursor"), Some(&serde_json::json!("abc")));
        assert_eq!(
            st2.state.get("stage"),
            Some(&serde_json::json!("retried-ok"))
        );
        assert_eq!(st2.state.get("count"), Some(&serde_json::json!(42)));
    }

    #[tokio::test]
    async fn prepare_retry_from_step_from_step_1_clears_unlisted_loop_state_writes_preserving_baseline()
     {
        use crate::persistence::RetryTruncationPlan;
        use crate::persistence::run_state::{RunState, StatePatch, StateWrite};

        let backend = InMemoryPersistence::new();
        backend
            .register_instance("inst-carry-s1", "t")
            .await
            .unwrap();
        backend
            .update_instance_status("inst-carry-s1", CoreInstanceStatus::Running, None)
            .await
            .unwrap();

        let baseline = serde_json::json!({"cursor": "c1", "keep": true})
            .as_object()
            .unwrap()
            .clone();
        backend
            .seed_carried_state("t", "inst-carry-s1", baseline)
            .unwrap();

        // Published looped SetState writes directly via apply_state with NO checkpoint row.
        let unlisted_loop_op = checkpoint_scope::state_operation_id_hash("loop~0.unlisted_s");
        let mutated_patch = StatePatch::from_object(
            serde_json::json!({"cursor": "mutated_by_loop", "extra": 99})
                .as_object()
                .unwrap(),
        );
        assert_eq!(
            backend
                .apply_state("t", "inst-carry-s1", &unlisted_loop_op, &mutated_patch)
                .await
                .unwrap(),
            StateWrite::Applied
        );

        backend
            .update_instance_status("inst-carry-s1", CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        let vocabulary = foreign_vocabulary();
        backend
            .prepare_retry_from_step(
                "t",
                "inst-carry-s1",
                &RetryTruncationPlan {
                    from_step: 1,
                    target_step_ids: vec!["loop".to_string()],
                    target_step_scopes: vec![],
                    state_operation_ids: vec![],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap();

        // Baseline must be restored and unlisted loop mutation cleared.
        let st = backend
            .get_state("t", "inst-carry-s1")
            .await
            .unwrap()
            .expect("baseline state must be restored on from_step=1");
        assert_eq!(st.state.get("cursor"), Some(&serde_json::json!("c1")));
        assert_eq!(st.state.get("keep"), Some(&serde_json::json!(true)));
        assert!(!st.state.contains_key("extra"));

        // Re-applying the same operation ID after retry must return Applied, NOT Replayed!
        backend
            .update_instance_status("inst-carry-s1", CoreInstanceStatus::Running, None)
            .await
            .unwrap();
        let retry_patch =
            StatePatch::from_object(serde_json::json!({"cursor": "c2"}).as_object().unwrap());
        assert_eq!(
            backend
                .apply_state("t", "inst-carry-s1", &unlisted_loop_op, &retry_patch)
                .await
                .unwrap(),
            StateWrite::Applied
        );
    }

    #[tokio::test]
    async fn prepare_retry_from_step_preserves_root_step_when_subgraph_reuses_step_id() {
        use crate::domain::EventType;
        use crate::persistence::run_state::{RunState, StatePatch, StateWrite};
        use crate::persistence::{EventRecord, RetryStepTarget, RetryTruncationPlan};

        let backend = InMemoryPersistence::new();
        backend.register_instance("inst-dup", "t").await.unwrap();
        backend
            .update_instance_status("inst-dup", CoreInstanceStatus::Running, None)
            .await
            .unwrap();

        let vocabulary = foreign_vocabulary();
        let start_sub = vocabulary.start_subtype().to_string();
        let end_sub = vocabulary.end_subtype().to_string();
        let corr = vocabulary.correlation_key().to_string();
        let err_flag = vocabulary.error_flag_key().to_string();
        let err_key = vocabulary.error_key().to_string();

        // Step 1 (root): SetState "dup"
        let root_cp = "dup_s";
        let root_op = checkpoint_scope::state_operation_id_hash(root_cp);
        backend
            .save_checkpoint("inst-dup", root_cp, b"{}")
            .await
            .unwrap();
        assert_eq!(
            backend
                .apply_state(
                    "t",
                    "inst-dup",
                    &root_op,
                    &StatePatch::from_object(
                        serde_json::json!({"root_val": "keep"}).as_object().unwrap()
                    ),
                )
                .await
                .unwrap(),
            StateWrite::Applied
        );
        for (sub, extra) in [
            (
                &start_sub,
                serde_json::json!({ &corr: "dup", "kind": "SetState" }),
            ),
            (
                &end_sub,
                serde_json::json!({ &corr: "dup", "kind": "SetState" }),
            ),
        ] {
            backend
                .insert_event(&EventRecord {
                    id: None,
                    instance_id: "inst-dup".into(),
                    event_type: EventType::Custom,
                    subtype: Some(sub.clone()),
                    checkpoint_id: None,
                    payload: Some(serde_json::to_vec(&extra).unwrap()),
                    created_at: Utc::now(),
                })
                .await
                .unwrap();
        }

        // Step 2 (root): Split "split-1"; Step 3 (inside split-1): SetState "dup" (failed)
        let split_cp = "split-1";
        let loop_cp = "split-1~0.dup_s";
        let loop_op = checkpoint_scope::state_operation_id_hash(loop_cp);
        backend
            .save_checkpoint("inst-dup", split_cp, b"{}")
            .await
            .unwrap();
        backend
            .save_checkpoint("inst-dup", loop_cp, b"{}")
            .await
            .unwrap();
        assert_eq!(
            backend
                .apply_state(
                    "t",
                    "inst-dup",
                    &loop_op,
                    &StatePatch::from_object(
                        serde_json::json!({"loop_val": "drop"}).as_object().unwrap()
                    ),
                )
                .await
                .unwrap(),
            StateWrite::Applied
        );
        for (sub, extra) in [
            (
                &start_sub,
                serde_json::json!({ &corr: "split-1", "kind": "Split" }),
            ),
            (
                &start_sub,
                serde_json::json!({ &corr: "dup", "scope_id": "split-1~0", "kind": "SetState" }),
            ),
            (
                &end_sub,
                serde_json::json!({
                    &corr: "dup",
                    "scope_id": "split-1~0",
                    "kind": "SetState",
                    "outcomes": { &err_flag: true, &err_key: "loop dup boom" }
                }),
            ),
        ] {
            backend
                .insert_event(&EventRecord {
                    id: None,
                    instance_id: "inst-dup".into(),
                    event_type: EventType::Custom,
                    subtype: Some(sub.clone()),
                    checkpoint_id: None,
                    payload: Some(serde_json::to_vec(&extra).unwrap()),
                    created_at: Utc::now(),
                })
                .await
                .unwrap();
        }

        backend
            .update_instance_status("inst-dup", CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        let outcome = backend
            .prepare_retry_from_step(
                "t",
                "inst-dup",
                &RetryTruncationPlan {
                    from_step: 2,
                    target_step_ids: vec!["dup".to_string(), "split-1".to_string()],
                    target_step_scopes: vec![
                        RetryStepTarget {
                            step_id: "split-1".to_string(),
                            loop_path: vec![],
                        },
                        RetryStepTarget {
                            step_id: "dup".to_string(),
                            loop_path: vec![("Split".to_string(), "split-1".to_string())],
                        },
                    ],
                    state_operation_ids: vec![loop_op],
                    record_targets: vec![],
                    retried_at: Utc::now(),
                },
                &vocabulary,
            )
            .await
            .unwrap();

        // Root step 1's checkpoint, state write, and events MUST remain intact.
        assert_eq!(outcome.checkpoint_id.as_deref(), Some(root_cp));
        let cps = backend
            .list_checkpoints("inst-dup", None, 10, 0, None, None)
            .await
            .unwrap();
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0].checkpoint_id, root_cp);

        let st = backend.get_state("t", "inst-dup").await.unwrap().unwrap();
        assert_eq!(st.state.get("root_val"), Some(&serde_json::json!("keep")));
        assert!(!st.state.contains_key("loop_val"));

        // Only split-1 and scoped dup should be archived; root dup remains active.
        let attempts = backend.list_step_attempts("t", "inst-dup").await.unwrap();
        assert_eq!(attempts.len(), 2);
        assert!(
            attempts
                .iter()
                .all(|a| !(a.step_id == "dup" && a.scope_id.is_none()))
        );
        assert!(
            attempts
                .iter()
                .any(|a| a.step_id == "dup" && a.scope_id.as_deref() == Some("split-1~0"))
        );

        let remaining_paired = backend
            .list_paired_records("inst-dup", &vocabulary, &Default::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(remaining_paired.len(), 1);
        assert_eq!(remaining_paired[0].correlation_id, "dup");
        assert_eq!(remaining_paired[0].scope_id, None);
    }

    #[tokio::test]
    async fn prepare_retry_from_step_preserves_prior_split_step_1_when_retrying_prefix_step() {
        use crate::domain::EventType;
        use crate::persistence::{EventRecord, RetryStepTarget, RetryTruncationPlan};

        for with_scope_enter in [false, true] {
            let backend = InMemoryPersistence::new();
            let inst_id = if with_scope_enter {
                "inst-prefix-ctx"
            } else {
                "inst-prefix-no-ctx"
            };
            backend.register_instance(inst_id, "t").await.unwrap();
            backend
                .update_instance_status(inst_id, CoreInstanceStatus::Running, None)
                .await
                .unwrap();

            let vocabulary = foreign_vocabulary();
            let start_sub = vocabulary.start_subtype().to_string();
            let end_sub = vocabulary.end_subtype().to_string();
            let corr = vocabulary.correlation_key().to_string();
            let err_flag = vocabulary.error_flag_key().to_string();
            let err_key = vocabulary.error_key().to_string();

            // Step 1: Split "step-1" with child "x" inside scope "step-1~0"
            if with_scope_enter {
                backend
                    .insert_event(&EventRecord {
                        id: None,
                        instance_id: inst_id.into(),
                        event_type: EventType::Custom,
                        subtype: Some("scope_enter".to_string()),
                        checkpoint_id: None,
                        payload: Some(
                            serde_json::to_vec(&serde_json::json!({
                                "scope_id": "step-1~0",
                                "parent_scope_id": null,
                                "step_id": "step-1",
                            }))
                            .unwrap(),
                        ),
                        created_at: Utc::now(),
                    })
                    .await
                    .unwrap();
            }

            let split_cp = "step-1";
            let child_cp = "step-1~0.x_s";
            backend
                .save_checkpoint(inst_id, child_cp, b"{}")
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            backend
                .save_checkpoint(inst_id, split_cp, b"{}")
                .await
                .unwrap();

            for (sub, extra) in [
                (
                    &start_sub,
                    serde_json::json!({ &corr: "step-1", "kind": "Split" }),
                ),
                (
                    &start_sub,
                    serde_json::json!({ &corr: "x", "scope_id": "step-1~0", "kind": "SetState" }),
                ),
                (
                    &end_sub,
                    serde_json::json!({ &corr: "x", "scope_id": "step-1~0", "kind": "SetState" }),
                ),
                (
                    &end_sub,
                    serde_json::json!({ &corr: "step-1", "kind": "Split" }),
                ),
                // Step 2: SetState "step" (failed)
                (
                    &start_sub,
                    serde_json::json!({ &corr: "step", "kind": "SetState" }),
                ),
                (
                    &end_sub,
                    serde_json::json!({
                        &corr: "step",
                        "kind": "SetState",
                        "outcomes": { &err_flag: true, &err_key: "step 2 failed" }
                    }),
                ),
            ] {
                backend
                    .insert_event(&EventRecord {
                        id: None,
                        instance_id: inst_id.into(),
                        event_type: EventType::Custom,
                        subtype: Some(sub.clone()),
                        checkpoint_id: None,
                        payload: Some(serde_json::to_vec(&extra).unwrap()),
                        created_at: Utc::now(),
                    })
                    .await
                    .unwrap();
            }

            backend
                .update_instance_status(inst_id, CoreInstanceStatus::Failed, None)
                .await
                .unwrap();

            let outcome = backend
                .prepare_retry_from_step(
                    "t",
                    inst_id,
                    &RetryTruncationPlan {
                        from_step: 2,
                        target_step_ids: vec!["step".to_string()],
                        target_step_scopes: vec![RetryStepTarget {
                            step_id: "step".to_string(),
                            loop_path: vec![],
                        }],
                        state_operation_ids: vec![],
                        record_targets: vec![],
                        retried_at: Utc::now(),
                    },
                    &vocabulary,
                )
                .await
                .unwrap();

            assert_eq!(outcome.archived_attempts, 1);
            assert_eq!(outcome.checkpoint_id.as_deref(), Some(split_cp));

            let attempts = backend.list_step_attempts("t", inst_id).await.unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].step_id, "step");
            assert_eq!(attempts[0].scope_id, None);

            let remaining_paired = backend
                .list_paired_records(inst_id, &vocabulary, &Default::default(), 10, 0)
                .await
                .unwrap();
            assert_eq!(remaining_paired.len(), 2);
            assert!(
                remaining_paired
                    .iter()
                    .any(|r| r.correlation_id == "step-1" && r.scope_id.is_none())
            );
            assert!(
                remaining_paired
                    .iter()
                    .any(|r| r.correlation_id == "x" && r.scope_id.as_deref() == Some("step-1~0"))
            );
        }
    }

    #[tokio::test]
    async fn save_checkpoint_back_to_back_preserves_write_order_and_manual_tie_breaks_bytewise() {
        let backend = InMemoryPersistence::new();
        backend.register_instance("inst-order", "t").await.unwrap();
        backend
            .save_checkpoint("inst-order", "z-first", b"1")
            .await
            .unwrap();
        backend
            .save_checkpoint("inst-order", "a-second", b"2")
            .await
            .unwrap();

        let cps = backend
            .list_checkpoints("inst-order", None, 10, 0, None, None)
            .await
            .unwrap();
        let ids: Vec<&str> = cps.iter().map(|c| c.checkpoint_id.as_str()).collect();
        assert_eq!(ids, ["a-second", "z-first"]);
        assert!(cps[0].created_at > cps[1].created_at);

        // When two checkpoints are explicitly forced to share the same
        // `created_at`, tie-breaking falls back deterministically to bytewise id.
        let shared = Utc::now();
        {
            let mut store = backend.store.lock().unwrap();
            for cp in &mut store.checkpoints {
                if cp.instance_id == "inst-order" {
                    cp.created_at = shared;
                }
            }
        }
        let tied = backend
            .list_checkpoints("inst-order", None, 10, 0, None, None)
            .await
            .unwrap();
        let tied_ids: Vec<&str> = tied.iter().map(|c| c.checkpoint_id.as_str()).collect();
        assert_eq!(tied_ids, ["z-first", "a-second"]);
    }
}
