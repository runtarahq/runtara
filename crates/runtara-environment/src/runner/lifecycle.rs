// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The durable lifecycle of a launch around its guest, shared by every
//! runner: the start gate, the run's root lease, parking a suspension and
//! recording how the run ended.

use runtara_core::domain::InstanceStatus as CoreInstanceStatus;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, error, info, warn};

use runtara_core::persistence::{CompleteInstanceParams, Persistence};

use super::traits::{CancelToken, RunExitReport, StartGate, StartGateOutcome};

mod root_lease;
pub use root_lease::RootLease;
mod run_state;
pub use run_state::PersistenceRunState;

/// Mark a run `running`, clearing what a previous stop left behind.
///
/// Supplying a `started_at` is what makes the persistence layer also clear
/// `finished_at` and `termination_reason` — the remnants a drain stamps on a row
/// it force-stopped. Without it a relaunched instance executes as `running`
/// while still advertising the moment it stopped, so every duration derived from
/// that pair is wrong, and turns negative once anything moves `started_at` past
/// the stale finish.
///
/// The existing `started_at` is re-used rather than restamped, so a run that
/// suspends and wakes still reports when it first began.
async fn mark_running(persistence: &dyn Persistence, instance_id: &str) {
    // One statement: the COALESCE inside `mark_instance_running` carries the
    // original `started_at` forward, which this used to read the row to do.
    if let Err(e) = persistence
        .mark_instance_running(instance_id, chrono::Utc::now())
        .await
    {
        warn!(instance_id, error = %e, "Failed to mark invoke instance running");
    }
}

/// `termination_reason` stamped on an on-signal park — the discriminator the
/// custom-signal waker requires before relaunching a suspended row. A suspend
/// from a pause/breakpoint ack carries no marker and is never signal-woken.
#[cfg(all(test, feature = "db-integration-tests"))]
pub(crate) const WAITING_SIGNAL_TERMINATION: &str = "waiting_signal";

/// The earliest timed wake deadline (ms since epoch) across a suspend's wake
/// set, or `None` when every wake is deadline-less (`on-resume`, or a signal
/// wait with no timeout). `suspended` is re-invoke-on-ANY, so the earliest
/// deadline is when the scheduler must relaunch.
fn earliest_wake_deadline_ms(
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Option<u64> {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes
        .iter()
        .filter_map(|wake| match wake {
            WorkflowWake::At(ms) => Some(*ms),
            WorkflowWake::OnSignal(wait) => wait.deadline_ms,
            WorkflowWake::OnResume | WorkflowWake::Instances(_) => None,
        })
        .min()
}

/// Replace each timed `on-signal` deadline with its managed request's stored
/// deadline. Expiry is decided on the persistence clock, which the guest's
/// `now-ms` reading may be skewed from: an early wake would find the wait still
/// open and re-park on an already-past deadline in a relaunch loop. Waits with
/// no managed record, or a failed lookup, keep the guest's deadline.
async fn with_persistence_input_deadlines(
    persistence: &dyn Persistence,
    instance_id: &str,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Vec<runtara_component_host::lifecycle::WorkflowWake> {
    use runtara_component_host::lifecycle::WorkflowWake;
    let mut wakes = wakes.to_vec();
    let timed = |wake: &WorkflowWake| matches!(wake, WorkflowWake::OnSignal(wait) if wait.deadline_ms.is_some());
    if !wakes.iter().any(timed) {
        return wakes;
    }
    let Some(inputs) = persistence.input_requests() else {
        return wakes;
    };
    let tenant = match persistence.get_instance_meta(instance_id).await {
        Ok(Some(meta)) => meta.tenant_id,
        _ => return wakes,
    };
    for wake in &mut wakes {
        let WorkflowWake::OnSignal(wait) = wake else {
            continue;
        };
        if wait.deadline_ms.is_none() {
            continue;
        }
        let request =
            runtara_core::persistence::inputs::request_id(instance_id, &wait.checkpoint_id);
        if let Ok(record) = inputs.get_input(&tenant, instance_id, &request).await
            && record.spec.signal_id == wait.checkpoint_id
            && let Some(deadline) = record.spec.deadline
        {
            if record.spec.on_timeout == runtara_dsl::ActionTimeoutBehavior::Remind
                && (record.reminded_at.is_some() || deadline <= chrono::Utc::now())
            {
                // Remind-only waits stay open past their deadline without
                // re-arming timer wakes, avoiding a wake spin-loop.
                wait.deadline_ms = None;
            } else {
                wait.deadline_ms = u64::try_from(deadline.timestamp_millis()).ok();
            }
        }
    }
    wakes
}

/// True when any wake is an `on-signal` — the instance is parked waiting for an
/// externally-delivered custom signal (the store-freeing Wait path).
fn has_on_signal_wake(wakes: &[runtara_component_host::lifecycle::WorkflowWake]) -> bool {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes.iter().any(|w| matches!(w, WorkflowWake::OnSignal(_)))
}

/// The checkpoint (signal) ids this park is waiting on, in wake order.
fn on_signal_checkpoint_ids(
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Vec<&str> {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes
        .iter()
        .filter_map(|wake| match wake {
            WorkflowWake::OnSignal(wait) => Some(wait.checkpoint_id.as_str()),
            _ => None,
        })
        .collect()
}

/// Close the window between the guest's last signal poll and the `suspended`
/// write above.
///
/// A signal delivered in that window is otherwise lost: `handle_send_custom_signal`
/// inserts the row and calls `wake_suspended_on_signal`, which no-ops unless the
/// instance is ALREADY `suspended` + `waiting_signal` — and at that moment it is
/// still `running`. The park then completes, and for a wait with no timeout
/// `sleep_until` stays NULL with no other wake path, so the instance is stranded
/// forever with its signal sitting in the table.
///
/// Re-reading here, after the row is visible to the waker, closes it: if the
/// signal is already present we self-wake by stamping `sleep_until = now`, which
/// is exactly what the waker would have done. The read is non-destructive
/// (`get_custom_signal` retains the row), so the
/// replayed guest still observes the signal.
///
/// Returns true when it woke the instance.
async fn wake_if_signal_already_arrived(
    persistence: &dyn Persistence,
    instance_id: &str,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> bool {
    for checkpoint_id in on_signal_checkpoint_ids(wakes) {
        match persistence
            .get_custom_signal(instance_id, checkpoint_id)
            .await
        {
            Ok(Some(_)) => match persistence.schedule_signal_wake(instance_id).await {
                Ok(true) => {
                    info!(
                        instance_id,
                        checkpoint_id, "Signal arrived while parking; scheduled wake"
                    );
                    return true;
                }
                Ok(false) => return false,
                Err(error) => {
                    warn!(instance_id, %error, "Failed to self-wake after a signal raced the park");
                    return false;
                }
            },
            Ok(None) => {}
            Err(e) => {
                warn!(instance_id, error = %e, "Could not re-check for a signal that raced the park")
            }
        }
    }
    false
}

/// What a launch's durable lifecycle needs besides its guest: the run it
/// executes, its gate and cancel flag, and where it reports how it ended.
pub struct LaunchLifecycle {
    /// The durable store the run writes to.
    pub persistence: Arc<dyn Persistence>,
    /// The run's instance.
    pub instance_id: String,
    /// The instance's tenant.
    pub tenant_id: String,
    /// This launch of the instance.
    pub launch_id: String,
    /// This execution's runner identity; it owns a root lease it claims.
    pub invocation_owner: String,
    /// The durable dispatcher's gate; without one the runner promotes the run.
    pub start_gate: Option<StartGate>,
    /// Raised by a stop. One that wins before the guest starts leaves it unrun.
    pub cancel: CancelToken,
    /// Whether this execution owns its root even under a durable supervisor.
    pub requires_root_lease: bool,
    /// Where an exit the durable state cannot show is filed, by owner.
    pub exit_reports: Arc<Mutex<HashMap<String, RunExitReport>>>,
}

/// The durable lifecycle of one launch around its guest, shared by every
/// runner: wait for the gate, refuse a stop that won before the guest starts,
/// own and bind the root lease, run `execute`, then park a suspension, record
/// a trap, cleanup abort or late cancel, and release the lease. `execute`
/// runs the guest wherever it runs and publishes its terminal (see
/// [`publish_terminal`]); it is given the root lease. `None` when the guest
/// never ran.
pub async fn run_launch_lifecycle<F, Fut>(
    lifecycle: LaunchLifecycle,
    runtime_host: Arc<crate::runtime_host::PersistenceRuntimeHost>,
    execute: F,
) -> Option<runtara_component_host::InvokeRunResult>
where
    F: FnOnce(Option<Arc<root_lease::RootLease>>) -> Fut,
    Fut: std::future::Future<Output = runtara_component_host::InvokeRunResult>,
{
    let LaunchLifecycle {
        persistence,
        instance_id,
        tenant_id,
        launch_id,
        invocation_owner,
        start_gate,
        cancel,
        requires_root_lease,
        exit_reports,
    } = lifecycle;
    let supervisor_owns_lifecycle = start_gate.is_some();
    if let Some(gate) = start_gate.as_ref() {
        // The durable dispatcher may open the in-memory gate once it
        // owns the running generation. Do not clear the durable
        // marker here: Store/WASI setup below can still pause or
        // crash. Component host confirms exactly before
        // `instantiate_async`, the first guest-controlled boundary.
        match gate.wait().await {
            StartGateOutcome::Opened => {}
            StartGateOutcome::Cancelled
            | StartGateOutcome::TimedOut
            | StartGateOutcome::ConfirmationFailed => {
                info!(
                    instance_id = %instance_id,
                    launch_id = %launch_id,
                    "Detached launch gate did not permit guest execution"
                );
                return None;
            }
        }
    }
    // A stop can win in the small interval after the dispatcher has
    // durably promoted this generation but before it opens the gate.
    // `Runner::stop` cannot hold the supervisor's in-memory gate, so
    // re-check the task-local cancellation fence here. This keeps a
    // cancelled handoff from loading (let alone invoking) guest code
    // if the supervisor subsequently opens its gate.
    if cancel.load(Ordering::SeqCst) {
        info!(
            instance_id = %instance_id,
            launch_id = %launch_id,
            "Detached launch was cancelled before guest execution"
        );
        return None;
    }
    // The verified component and persisted input were both prepared
    // before the run permit. Only guest invocation remains after
    // the durable gate confirmation.
    if !supervisor_owns_lifecycle {
        mark_running(persistence.as_ref(), &instance_id).await;
    }
    // Own the root execution lease for the whole run. Whoever promotes
    // the run claims it: the durable supervisor in its promotion
    // transaction, otherwise this task, which promoted the run just
    // above. A scoped root always owns one. Every durable write
    // presents it, and a run that cannot own its root must not
    // execute as a stale writer.
    let claims_lease = !supervisor_owns_lifecycle || requires_root_lease;
    let root_lease = match start_gate.as_ref().and_then(|gate| gate.root_lease()) {
        Some(token) => Some(Arc::new(root_lease::RootLease::adopt(
            persistence.clone(),
            token,
        ))),
        None if claims_lease && persistence.invocation_fences().is_some() => {
            match root_lease::RootLease::claim(
                persistence.clone(),
                &tenant_id,
                &instance_id,
                &invocation_owner,
                root_lease::ROOT_LEASE_CONTROL_TIMEOUT,
            )
            .await
            {
                Ok(lease) => Some(Arc::new(lease)),
                Err(error) => {
                    error!(
                        instance_id = %instance_id,
                        launch_id = %launch_id,
                        error = %error,
                        "Run could not own its root; not executing"
                    );
                    return None;
                }
            }
        }
        None => None,
    };
    if requires_root_lease && root_lease.is_none() {
        error!(instance_id = %instance_id, "Scoped root requires a root lease; not executing");
        return None;
    }
    if let Some(lease) = &root_lease
        && let Err(error) = runtime_host.bind_root_lease(lease.token.clone())
    {
        error!(instance_id = %instance_id, %error, "Run could not bind its root lease; not executing");
        return None;
    }
    let run = execute(root_lease.clone()).await;
    use runtara_component_host::InvokeExit;
    match &run.exit {
        InvokeExit::Completed(_) => {
            info!(instance_id = %instance_id, "Embedded workflow run completed");
        }
        InvokeExit::Suspended(wakes) => {
            info!(instance_id = %instance_id, ?wakes, "Embedded workflow run suspended");
            // Store-freeing durable sleep: the guest exited with a
            // timed wake instead of blocking; park it so the wake
            // scheduler relaunches at the deadline.
            if let Err(error) = park_with_retry(
                persistence.as_ref(),
                &instance_id,
                root_lease.as_ref().map(|lease| &lease.token),
                wakes,
                &run.instance_waits,
            )
            .await
            {
                // Execution stopped but the suspension is not
                // committed: the row is still `running`. Tell the
                // monitor, which hands it to recovery instead of
                // recording a crash.
                error!(instance_id, %error, "Park did not commit after retries; handing the run to recovery");
                exit_reports
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(
                        invocation_owner.clone(),
                        RunExitReport::SuspendNotParked {
                            error: error.to_string(),
                        },
                    );
            }
        }
        InvokeExit::Failed(_) => {
            warn!(instance_id = %instance_id, "Embedded workflow run returned error");
        }
        InvokeExit::Trapped { reason } => {
            error!(instance_id = %instance_id, reason = %reason, "Embedded workflow run failed");
            // A durable launch has no stderr file to carry the reason.
            exit_reports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(
                    invocation_owner.clone(),
                    RunExitReport::Trapped {
                        reason: reason.clone(),
                    },
                );
        }
        InvokeExit::Timeout => {
            warn!(instance_id = %instance_id, "Embedded workflow run timed out");
        }
        InvokeExit::Cancelled => {
            warn!(instance_id = %instance_id, "Embedded workflow run cancelled");
        }
        InvokeExit::CleanupAborted => {
            record_cleanup_aborted_exit(
                &persistence,
                &instance_id,
                root_lease.as_ref().map(|lease| &lease.token),
            )
            .await;
        }
    }
    if matches!(&run.exit, InvokeExit::Suspended(_)) {
        // A cancel may arrive after the guest's last poll but before
        // it parks. Resolve it now; the scheduler recovers this if
        // the process stops before reaching this point.
        if let Err(error) = persistence
            .cancel_suspended_instances(Some(&instance_id), 1)
            .await
        {
            warn!(instance_id, %error, "Parked cancellation deferred to scheduler recovery");
        }
        // So may a pause: it pauses the parked run now (decision D4), not
        // at the scheduler's next recovery pass.
        if let Err(error) = persistence
            .pause_suspended_instances(Some(&instance_id), 1)
            .await
        {
            warn!(instance_id, %error, "Parked pause deferred to scheduler recovery");
        }
    } else {
        record_unacknowledged_cancel_exit(
            &persistence,
            &instance_id,
            root_lease.as_ref().map(|lease| &lease.token),
        )
        .await;
    }
    // Nothing of this execution writes after this point. Leaving
    // `running` already revoked the lease; this covers an exit that
    // left the row running for the monitor to settle.
    if let Some(lease) = &root_lease
        && let Err(error) = lease.release().await
    {
        warn!(instance_id = %instance_id, error = %error, "Root lease release deferred to the status transition");
    }
    Some(run)
}

/// Persist a run's terminal once, from its exit, as its only terminal
/// channel. A scoped root publishes after its own cleanup instead.
pub async fn publish_terminal(
    runtime_host: &crate::runtime_host::PersistenceRuntimeHost,
    instance_id: &str,
    run: &runtara_component_host::InvokeRunResult,
) {
    if let Some(terminal) = runtara_component_host::runtime_host::RunTerminal::from_exit(&run.exit)
        && let Err(error) =
            runtara_component_host::runtime_host::RuntimeHost::terminal(runtime_host, terminal)
                .await
    {
        error!(instance_id = %instance_id, %error, "Terminal write failed");
    }
}

/// Record an unacknowledged cancellation after the guest has exited. Preserve
/// accepted terminal outcomes. The host cannot provide a guest cleanup receipt:
/// leave the command pending and mark an unclean exit only if still running.
/// With the run's root lease the write is owned: a superseded run cannot
/// stamp its replacement.
async fn record_unacknowledged_cancel_exit(
    persistence: &Arc<dyn Persistence>,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) {
    match persistence.get_pending_signal(instance_id).await {
        Ok(Some(signal))
            if signal.signal_type == runtara_core::domain::SignalType::Cancel
                && signal.acknowledged_at.is_none() =>
        {
            let params = CompleteInstanceParams::new(instance_id, CoreInstanceStatus::Cancelled)
                .if_running()
                .with_termination("aborted", None);
            let result = complete_run(persistence.as_ref(), params, lease).await;
            match result {
                Ok(true) => warn!(
                    instance_id,
                    "Run exited without a cancellation receipt; recording an unclean cancellation"
                ),
                Ok(false) => debug!(
                    instance_id,
                    "Preserving the already accepted outcome after an unacknowledged cancellation"
                ),
                Err(error) => {
                    error!(instance_id, %error, "Failed to record unacknowledged cancellation exit")
                }
            }
        }
        Ok(_) => {}
        Err(error) => {
            warn!(instance_id, %error, "Could not check pending cancellation after the run")
        }
    }
}

/// Finish a run from its run task: owned by the run's root lease when it has
/// one, so a superseded run cannot stamp its replacement. `true` when the run
/// is in the requested state through this run's write (a retry included).
async fn complete_run(
    persistence: &dyn Persistence,
    params: CompleteInstanceParams<'_>,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) -> std::result::Result<bool, runtara_core::error::CoreError> {
    use runtara_core::lifecycle::TransitionOutcome;
    match lease {
        Some(lease) => Ok(
            match persistence.complete_execution(lease, params, None).await? {
                TransitionOutcome::Applied | TransitionOutcome::AlreadyApplied => true,
                TransitionOutcome::Superseded => false,
            },
        ),
        None => persistence.complete_instance(params).await,
    }
}

/// A cleanup alarm ends the whole Store without acknowledging any command.
/// Preserve accepted terminal state and distinguish this from a normal timeout.
async fn record_cleanup_aborted_exit(
    persistence: &Arc<dyn Persistence>,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) {
    let status = match persistence.get_pending_signal(instance_id).await {
        Ok(Some(signal)) if signal.signal_type == runtara_core::domain::SignalType::Cancel => {
            CoreInstanceStatus::Cancelled
        }
        Ok(_) => CoreInstanceStatus::Failed,
        Err(error) => {
            warn!(instance_id, %error, "Could not classify cleanup abort against pending cancellation");
            return;
        }
    };
    let params = CompleteInstanceParams::new(instance_id, status)
        .if_running()
        .with_error("Cooperative cleanup grace expired; whole execution aborted")
        .with_termination("aborted", None);
    if let Err(error) = complete_run(persistence.as_ref(), params, lease).await {
        warn!(instance_id, %error, "Could not record cleanup abort after Store disposal");
    }
}

/// Attempts at an owned park before the run is handed to recovery.
const PARK_ATTEMPTS: u32 = 5;

/// [`park_invoke_suspend`], retrying storage failures with backoff. A retry
/// is safe because the park is owned: one whose earlier attempt committed but
/// lost its acknowledgement comes back as `AlreadyParked`. The last error is
/// returned once the attempts run out.
async fn park_with_retry(
    persistence: &dyn Persistence,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
    instance_waits: &[String],
) -> std::result::Result<runtara_core::lifecycle::TransitionOutcome, runtara_core::error::CoreError>
{
    let mut delay = Duration::from_millis(100);
    let mut attempt = 1;
    loop {
        match park_invoke_suspend(persistence, instance_id, lease, wakes, instance_waits).await {
            Ok(outcome) => return Ok(outcome),
            Err(error) if attempt < PARK_ATTEMPTS => {
                warn!(instance_id, attempt, %error, "Park failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(2));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Park an invoke-shaped instance that returned `outcome::suspended` (the
/// store-freeing durable-sleep / wait-for-signal paths). Stamps
/// `status='suspended'`, plus `sleep_until=deadline` when there is a TIMED wake
/// (`at`, or `on-signal` with a timeout). The guest already persisted its resume
/// checkpoint before exiting, so there is no output/checkpoint work here.
///
/// - `at(deadline)` / `on-signal{deadline}` → suspended + `sleep_until=deadline`
///   (the wake scheduler relaunches at the deadline).
/// - `on-signal` with NO deadline → suspended, `sleep_until` left NULL; the
///   custom-signal waker stamps it when the signal arrives (the only wake path).
/// - `instance_waits` (the durable instance waits the run's suspensions
///   registered) → parked `waiting_instances` on them, in the same
///   transaction that evaluates them: a wait that already resolved wakes the
///   run at once, and a target finishing later wakes it then.
/// - only `on-resume` (breakpoint/drain pause) → left untouched: those recorded
///   `status=suspended` inline via their ack, and stamping `sleep_until` would
///   wrongly schedule an immediate wake.
///
/// The park is `if_running`-guarded (a run already terminal must not be
/// resurrected as suspended — the same race guard
/// `handle_instance_event`'s suspend path uses), and stamps a
/// `termination_reason` marker naming the wake shape: `waiting_instances` for
/// parks on instance waits, `waiting_signal` for on-signal parks (the ONLY
/// rows the custom-signal waker may relaunch — a pause/breakpoint suspend has
/// no marker and must never be signal-woken) or `sleeping` for pure timed
/// parks. Relaunch clears the marker with the running transition.
///
/// With the run's root lease the park is owned: the store applies it only
/// while that lease is active and recognises a retry of a committed park
/// ([`TransitionOutcome::AlreadyApplied`]). Without one (a host outside a launched
/// run) it is the unowned, running-guarded park. A storage failure is an
/// error, never a silent no-op: the caller must retry or hand the run to
/// recovery.
async fn park_invoke_suspend(
    persistence: &dyn Persistence,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
    instance_waits: &[String],
) -> std::result::Result<runtara_core::lifecycle::TransitionOutcome, runtara_core::error::CoreError>
{
    let wakes = &with_persistence_input_deadlines(persistence, instance_id, wakes).await;
    // Instance waits arrive both from the run's own WaitForInstances steps and
    // as `instances` wakes returned through a suspension.
    let mut instance_waits = instance_waits.to_vec();
    for wake in wakes {
        if let runtara_component_host::lifecycle::WorkflowWake::Instances(id) = wake
            && !instance_waits.contains(id)
        {
            instance_waits.push(id.clone());
        }
    }
    let instance_waits = instance_waits.as_slice();
    let deadline_ms = earliest_wake_deadline_ms(wakes);
    use runtara_core::lifecycle::{Decision, ParkReason, ParkRequest, TransitionOutcome};
    if deadline_ms.is_none() && !has_on_signal_wake(wakes) && instance_waits.is_empty() {
        // Pure on-resume: already handled by the ack path.
        return Ok(TransitionOutcome::AlreadyApplied);
    }
    let deadline = deadline_ms
        .and_then(|ms| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms as i64));
    if deadline_ms.is_some() && deadline.is_none() {
        warn!(
            instance_id,
            ?deadline_ms,
            "Suspend deadline out of range; leaving sleep_until unset"
        );
    }
    let request = ParkRequest {
        reason: if !instance_waits.is_empty() {
            ParkReason::Instances
        } else if has_on_signal_wake(wakes) {
            ParkReason::Signal
        } else {
            ParkReason::Timer
        },
        deadline,
    };
    let signals: Vec<_> = on_signal_checkpoint_ids(wakes)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let targets = runtara_core::persistence::ParkTargets {
        signal_ids: &signals,
        wait_ids: instance_waits,
    };
    let outcome = match lease {
        Some(lease) => persistence.park_execution(lease, request, targets).await?,
        None => match persistence
            .park_instance_on_targets(instance_id, request, targets)
            .await?
        {
            Decision::Applied(_) => TransitionOutcome::Applied,
            Decision::AlreadyApplied => TransitionOutcome::AlreadyApplied,
            Decision::Rejected => TransitionOutcome::Superseded,
        },
    };
    match outcome {
        TransitionOutcome::Superseded => {
            warn!(
                instance_id,
                "Invoke suspend not applied: the run no longer owns its root"
            );
        }
        // Close the arrival-before-park race, including on a retry whose
        // first attempt committed but lost its acknowledgement. Later
        // arrivals observe suspended state and schedule their own immediate
        // wake. Never overwrite it with the timer.
        TransitionOutcome::Applied | TransitionOutcome::AlreadyApplied => {
            if request.reason == ParkReason::Signal {
                wake_if_signal_already_arrived(persistence, instance_id, wakes).await;
            }
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "db-integration-tests")]
    use crate::test_support;
    use runtara_component_host::lifecycle::{SignalWait, WorkflowWake};

    #[test]
    fn earliest_wake_deadline_is_the_min_timed_wake() {
        // Re-invoke-on-ANY: the scheduler must relaunch at the EARLIEST wake.
        let wakes = vec![
            WorkflowWake::At(300),
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "sig".into(),
                deadline_ms: Some(120),
            }),
            WorkflowWake::OnResume,
        ];
        assert_eq!(earliest_wake_deadline_ms(&wakes), Some(120));
    }

    #[test]
    fn earliest_wake_deadline_is_none_when_all_deadline_less() {
        let wakes = vec![
            WorkflowWake::OnResume,
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "sig".into(),
                deadline_ms: None,
            }),
        ];
        assert_eq!(earliest_wake_deadline_ms(&wakes), None);
    }

    /// A timed signal wait parks until its stored persistence deadline, not the
    /// guest's skewed clock; waits without a managed record keep theirs.
    #[tokio::test]
    async fn timed_signal_parks_use_the_stored_persistence_deadline() {
        use runtara_core::domain::InstanceStatus;
        use runtara_core::persistence::{
            inputs::{InputAuthority, InputRequestSpec},
            memory::InMemoryPersistence,
        };
        let persistence = InMemoryPersistence::new();
        persistence
            .register_instance("park", "tenant")
            .await
            .unwrap();
        persistence
            .update_instance_status("park", InstanceStatus::Running, None)
            .await
            .unwrap();
        let stored = chrono::DateTime::from_timestamp_millis(1_900_000_000_000).unwrap();
        persistence
            .input_requests()
            .unwrap()
            .register_input(
                &InputAuthority::Root {
                    tenant_id: "tenant".into(),
                    instance_id: "park".into(),
                },
                &InputRequestSpec {
                    signal_id: "managed".into(),
                    response_schema: None,
                    metadata: serde_json::json!({}),
                    deadline: Some(stored),
                    on_timeout: Default::default(),
                },
            )
            .await
            .unwrap();
        let wakes = vec![
            // The guest's clock ran 3s behind persistence.
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "managed".into(),
                deadline_ms: Some(1_899_999_997_000),
            }),
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "raw".into(),
                deadline_ms: Some(1_950_000_000_000),
            }),
            WorkflowWake::At(1_960_000_000_000),
        ];
        let rebased = with_persistence_input_deadlines(&persistence, "park", &wakes).await;
        let deadlines: Vec<_> = rebased
            .iter()
            .map(|wake| match wake {
                WorkflowWake::OnSignal(wait) => wait.deadline_ms,
                WorkflowWake::At(ms) => Some(*ms),
                WorkflowWake::OnResume | WorkflowWake::Instances(_) => None,
            })
            .collect();
        assert_eq!(
            deadlines,
            [
                Some(1_900_000_000_000),
                Some(1_950_000_000_000),
                Some(1_960_000_000_000)
            ]
        );
    }

    #[cfg(feature = "db-integration-tests")]
    async fn running_instance() -> (Arc<dyn Persistence>, String) {
        test_support::running_instance("park").await
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_stamps_suspended_and_sleep_until_for_a_timed_wake() {
        let (persistence, instance_id) = running_instance().await;
        let deadline_ms = 1_900_000_000_000u64; // a fixed absolute epoch-ms
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::Timer)
        );
        assert_eq!(
            inst.sleep_until.map(|dt| dt.timestamp_millis() as u64),
            Some(deadline_ms),
            "sleep_until must be the wake deadline so the wake scan selects it"
        );
        assert_eq!(
            inst.termination_reason.as_deref(),
            Some("sleeping"),
            "a pure timed park is scheduler-woken, never signal-woken"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_leaves_a_deadline_less_suspend_untouched() {
        // on-resume (breakpoint/drain pause) already recorded suspended via its
        // ack; park must NOT stamp a premature sleep_until that would wake it.
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnResume],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Running,
            "no timed wake => no status change"
        );
        assert!(
            inst.sleep_until.is_none(),
            "no timed wake => no sleep_until stamp"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_marks_deadline_less_on_signal_suspended_without_sleep() {
        // A no-timeout wait: parked suspended so the custom-signal waker can
        // find it, but with NO sleep_until (the waker stamps it on arrival).
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "wait-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Suspended,
            "on-signal parks as suspended"
        );
        assert!(
            inst.sleep_until.is_none(),
            "a deadline-less on-signal wait relies on the waker, not sleep_until"
        );
        assert_eq!(
            inst.termination_reason.as_deref(),
            Some(WAITING_SIGNAL_TERMINATION),
            "the waker must be able to distinguish this park from a pause suspend"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_self_wakes_when_the_signal_beat_the_suspend_write() {
        // The lost-wakeup window: `handle_send_custom_signal` inserts the row and
        // calls `wake_suspended_on_signal`, which no-ops while the instance is
        // still `running` — which it is, right up until the write inside
        // `park_invoke_suspend`. For a wait with NO timeout there is no other
        // wake path, so without the re-check the instance would sit suspended
        // forever with its signal already in the table.
        let (persistence, instance_id) = running_instance().await;
        persistence
            .put_custom_signal(&instance_id, "raced-sig", b"{}")
            .await
            .expect("insert signal");

        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "raced-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::CustomSignal)
        );
        assert!(
            inst.sleep_until.is_some(),
            "a signal already present at park time must self-wake the instance, \
             not strand it waiting for a waker that already ran"
        );
        // Non-destructive: the replayed guest still observes the signal.
        assert!(
            persistence
                .get_custom_signal(&instance_id, "raced-sig")
                .await
                .expect("read signal")
                .is_some(),
            "the self-wake must not consume the signal the replay needs"
        );
    }

    /// The park committed but its acknowledgement was lost, so the
    /// arrival-before-park re-check never ran. The owned retry is recognised
    /// as already parked and still runs the re-check: the run wakes.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn an_owned_park_retry_after_a_lost_ack_still_wakes_on_an_early_signal() {
        use runtara_core::lifecycle::{ParkReason, ParkRequest, TransitionOutcome};
        let (persistence, instance_id) = running_instance().await;
        let tenant = persistence
            .get_instance_meta(&instance_id)
            .await
            .unwrap()
            .unwrap()
            .tenant_id;
        let lease = persistence
            .invocation_fences()
            .unwrap()
            .claim_invocation_lease(&tenant, &instance_id, "runner-a", None)
            .await
            .unwrap();
        persistence
            .put_custom_signal(&instance_id, "early-sig", b"{}")
            .await
            .unwrap();
        // First attempt: committed, acknowledgement lost before the re-check.
        let signals = ["early-sig".to_string()];
        assert_eq!(
            persistence
                .park_execution(
                    &lease,
                    ParkRequest {
                        reason: ParkReason::Signal,
                        deadline: None,
                    },
                    runtara_core::persistence::ParkTargets {
                        signal_ids: &signals,
                        wait_ids: &[],
                    },
                )
                .await
                .unwrap(),
            TransitionOutcome::Applied
        );
        assert!(
            persistence
                .get_instance(&instance_id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_none(),
            "without the re-check the run would wait for a waker that already ran"
        );

        let retried = park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            Some(&lease),
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "early-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();
        assert_eq!(retried, TransitionOutcome::AlreadyApplied);
        let inst = persistence
            .get_instance(&instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::CustomSignal)
        );
        assert!(
            inst.sleep_until.is_some(),
            "the retry must self-wake the run"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_leaves_sleep_unset_when_no_signal_has_arrived_yet() {
        // The ordinary case must be untouched by the re-check above.
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "quiet-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert!(
            inst.sleep_until.is_none(),
            "with no signal present the waker remains the sole wake path"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_never_overwrites_a_terminal_status() {
        // A malformed guest that reported terminal complete and THEN returned
        // outcome::suspended must not be resurrected (and must not be
        // scheduled for a wake) — the same if_running guard the event path's
        // suspend uses.
        let (persistence, instance_id) = running_instance().await;
        persistence
            .complete_instance(
                runtara_core::persistence::CompleteInstanceParams::new(
                    &instance_id,
                    CoreInstanceStatus::Completed,
                )
                .if_running(),
            )
            .await
            .expect("complete");

        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::At(1_900_000_000_000u64)],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Completed,
            "a terminal status must survive a late suspend return"
        );
        assert!(
            inst.sleep_until.is_none(),
            "a rejected park must not schedule a wake for a completed instance"
        );
    }

    /// The run's registered instance waits park it `waiting_instances` on
    /// its timed wake (the wait's deadline): the timer stays the fallback,
    /// and the target finishing wakes the run at once, in its own commit.
    /// A wait that already resolved wakes the run from the park itself.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_attaches_instance_waits_and_a_finish_wakes_the_run() {
        use runtara_core::persistence::waits::{WaitMode, WaitSpec};
        let (persistence, waiter) = running_instance().await;
        let tenant = persistence
            .get_instance(&waiter)
            .await
            .unwrap()
            .unwrap()
            .tenant_id;
        let register_child = |name: &str| format!("{waiter}-{name}");
        let children = [register_child("a"), register_child("b")];
        for child in &children {
            persistence
                .try_register_child_instance(
                    child,
                    &tenant,
                    None,
                    None,
                    &runtara_core::persistence::ParentLink {
                        parent_instance_id: waiter.clone(),
                        parent_close_policy: "cancel".into(),
                        admitted_at: chrono::Utc::now(),
                    },
                )
                .await
                .unwrap();
            persistence
                .update_instance_status(child, CoreInstanceStatus::Running, None)
                .await
                .unwrap();
        }
        let waits = persistence.instance_waits().expect("instance waits");
        waits
            .register_or_evaluate(
                &tenant,
                &waiter,
                "op-wait",
                &WaitSpec::new(children.iter().cloned(), WaitMode::Any, None),
            )
            .await
            .unwrap();
        let deadline_ms = 1_960_000_000_000u64;
        park_invoke_suspend(
            persistence.as_ref(),
            &waiter,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &["op-wait".to_string()],
        )
        .await
        .unwrap();
        let parked = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(parked.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            parked.termination_reason.as_deref(),
            Some("waiting_instances")
        );
        assert_eq!(
            parked.sleep_until.map(|at| at.timestamp_millis() as u64),
            Some(deadline_ms),
            "the wait's deadline is the timed fallback"
        );
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                &children[1],
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();
        let woken = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(
            woken.wake_reason,
            Some(runtara_core::domain::WakeReason::InstancesTerminal)
        );
        assert!(woken.sleep_until.is_some_and(|at| at <= chrono::Utc::now()));

        // Relaunched and parked again on the now-resolved wait: the park
        // wakes it by itself.
        persistence
            .update_instance_status(
                &waiter,
                CoreInstanceStatus::Running,
                Some(chrono::Utc::now()),
            )
            .await
            .unwrap();
        park_invoke_suspend(
            persistence.as_ref(),
            &waiter,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &["op-wait".to_string()],
        )
        .await
        .unwrap();
        let again = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(again.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            again.wake_reason,
            Some(runtara_core::domain::WakeReason::InstancesTerminal)
        );
        assert!(again.sleep_until.is_some_and(|at| at <= chrono::Utc::now()));
        let mut ids = children.to_vec();
        ids.push(waiter);
        persistence.delete_instances_batch(&ids).await.unwrap();
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_stamps_on_signal_timeout_deadline_as_the_fallback() {
        let (persistence, instance_id) = running_instance().await;
        let deadline_ms = 1_950_000_000_000u64;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "wait-sig".into(),
                deadline_ms: Some(deadline_ms),
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.sleep_until.map(|dt| dt.timestamp_millis() as u64),
            Some(deadline_ms),
            "an on-signal timeout is the fallback wake if the signal never arrives"
        );
    }

    /// A running instance on the real database.
    #[cfg(feature = "db-integration-tests")]
    async fn backstop_fixture() -> (Arc<dyn Persistence>, String) {
        test_support::running_instance("backstop").await
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn cleanup_abort_records_unclean_failure_or_cancel_without_acknowledgement() {
        for requested_cancel in [false, true] {
            let (persistence, id) = backstop_fixture().await;
            if requested_cancel {
                persistence
                    .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
                    .await
                    .unwrap();
            }
            record_cleanup_aborted_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(
                after.status,
                if requested_cancel {
                    CoreInstanceStatus::Cancelled
                } else {
                    CoreInstanceStatus::Failed
                }
            );
            assert_eq!(after.termination_reason.as_deref(), Some("aborted"));
            assert!(
                after
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("cleanup grace expired")
            );
            assert!(after.finished_at.is_some());
            let pending = persistence.get_pending_signal(&id).await.unwrap();
            if requested_cancel {
                assert!(pending.unwrap().acknowledged_at.is_none());
            } else {
                assert!(pending.is_none());
            }
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn cleanup_abort_preserves_accepted_terminal_outcomes() {
        for status in [
            CoreInstanceStatus::Completed,
            CoreInstanceStatus::Failed,
            CoreInstanceStatus::Cancelled,
        ] {
            let (persistence, id) = backstop_fixture().await;
            persistence
                .complete_instance(
                    CompleteInstanceParams::new(&id, status)
                        .with_output(b"accepted output")
                        .with_error("accepted error")
                        .with_termination("crashed", Some(9)),
                )
                .await
                .unwrap();
            let before = persistence.get_instance(&id).await.unwrap().unwrap();
            record_cleanup_aborted_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(after.status, before.status);
            assert_eq!(after.output, before.output);
            assert_eq!(after.error, before.error);
            assert_eq!(after.finished_at, before.finished_at);
            assert_eq!(after.termination_reason, before.termination_reason);
            assert_eq!(after.exit_code, before.exit_code);
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn unacknowledged_cancel_preserves_accepted_terminal_outcomes() {
        for status in [
            CoreInstanceStatus::Completed,
            CoreInstanceStatus::Failed,
            CoreInstanceStatus::Cancelled,
        ] {
            let (persistence, id) = backstop_fixture().await;
            persistence
                .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
                .await
                .unwrap();
            persistence
                .complete_instance(
                    CompleteInstanceParams::new(&id, status)
                        .with_output(b"result")
                        .with_error("error")
                        .with_termination("crashed", Some(9)),
                )
                .await
                .unwrap();
            let before = persistence.get_instance(&id).await.unwrap().unwrap();
            record_unacknowledged_cancel_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(after.status, status);
            assert_eq!(after.output, before.output);
            assert_eq!(after.error, before.error);
            assert_eq!(after.finished_at, before.finished_at);
            assert_eq!(after.termination_reason, before.termination_reason);
            assert_eq!(after.exit_code, before.exit_code);
            assert!(
                persistence
                    .get_pending_signal(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .acknowledged_at
                    .is_none()
            );
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn unacknowledged_cancel_exit_does_not_fabricate_a_guest_receipt() {
        let (persistence, id) = backstop_fixture().await;
        persistence
            .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
            .await
            .unwrap();
        let command = persistence.get_pending_signal(&id).await.unwrap().unwrap();
        record_unacknowledged_cancel_exit(&persistence, &id, None).await;
        let after = persistence.get_instance(&id).await.unwrap().unwrap();
        assert_eq!(after.status, CoreInstanceStatus::Cancelled);
        assert_eq!(after.termination_reason.as_deref(), Some("aborted"));
        assert!(after.finished_at.is_some());
        let pending = persistence.get_pending_signal(&id).await.unwrap().unwrap();
        assert_eq!(pending.command_id, command.command_id);
        assert!(pending.acknowledged_at.is_none());
        record_unacknowledged_cancel_exit(&persistence, &id, None).await;
        assert_eq!(
            persistence
                .get_instance(&id)
                .await
                .unwrap()
                .unwrap()
                .finished_at,
            after.finished_at
        );
    }

    /// A backstop keyed on the row's mere presence would re-cancel a run whose
    /// guest handled the signal correctly and then finished. Pins both halves of
    /// the defence: the query filters acknowledged rows, and the caller checks
    /// `acknowledged_at` anyway.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn an_acknowledged_cancel_does_not_re_cancel_a_finished_run() {
        let (persistence, instance_id) = backstop_fixture().await;
        persistence
            .insert_signal(
                instance_id.as_str(),
                runtara_core::domain::SignalType::Cancel,
                b"",
            )
            .await
            .unwrap();
        persistence
            .acknowledge_signal(
                instance_id.as_str(),
                &persistence
                    .get_pending_signal(instance_id.as_str())
                    .await
                    .unwrap()
                    .unwrap()
                    .command_id,
                runtara_core::domain::SignalType::Cancel,
            )
            .await
            .unwrap();
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                instance_id.as_str(),
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();

        record_unacknowledged_cancel_exit(&persistence, instance_id.as_str(), None).await;

        assert_eq!(
            persistence
                .get_instance(instance_id.as_str())
                .await
                .unwrap()
                .unwrap()
                .status,
            CoreInstanceStatus::Completed,
            "an already-acknowledged cancel must not touch a finished run"
        );
    }

    /// A run nobody stopped is left entirely alone.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn a_run_with_no_cancel_is_untouched() {
        let (persistence, instance_id) = backstop_fixture().await;
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                instance_id.as_str(),
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();

        record_unacknowledged_cancel_exit(&persistence, instance_id.as_str(), None).await;

        assert_eq!(
            persistence
                .get_instance(instance_id.as_str())
                .await
                .unwrap()
                .unwrap()
                .status,
            CoreInstanceStatus::Completed
        );
    }
}
