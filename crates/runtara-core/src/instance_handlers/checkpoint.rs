// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checkpoint-related handlers: save/resume, read-only lookup, and durable
//! sleep.

use crate::domain::InstanceStatus as CoreInstanceStatus;
#[cfg(test)]
use crate::domain::SignalType as CoreSignalType;

use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use tokio::time::Instant;
use tracing::{debug, instrument};

use super::state::InstanceHandlerState;
use super::types::{
    CheckpointRequest, CheckpointResponse, CustomSignal, GetCheckpointRequest,
    GetCheckpointResponse, Signal, SignalType, SleepRequest, SleepResponse,
};
use crate::error::CoreError;
use crate::persistence::{CheckpointWrite, EventRecord, Persistence};

/// The external `checkpoint(id, state)` call, as the guest protocol and the
/// instance API define it: empty `state` is a read-only probe (kept for
/// compatibility; new callers use `get-checkpoint`), anything else a
/// first-wins write. Transports call this; internally the two meanings are
/// separate handlers, [`handle_checkpoint_lookup`] and [`handle_checkpoint`].
pub async fn handle_checkpoint_call(
    state: &InstanceHandlerState,
    request: CheckpointRequest,
) -> Result<CheckpointResponse> {
    if request.state.is_empty() {
        return handle_checkpoint_lookup(
            state,
            GetCheckpointRequest {
                instance_id: request.instance_id,
                checkpoint_id: request.checkpoint_id,
            },
        )
        .await;
    }
    handle_checkpoint(state, request).await
}

/// Read-only checkpoint lookup that also reports signals, like a write does:
/// the stored bytes on a hit, with the pending lifecycle signal and the
/// custom signal addressed to this checkpoint; on a miss, only the pending
/// lifecycle signal. Writes nothing.
#[instrument(skip(state, request), fields(instance_id = %request.instance_id, checkpoint_id = %request.checkpoint_id))]
pub async fn handle_checkpoint_lookup(
    state: &InstanceHandlerState,
    request: GetCheckpointRequest,
) -> Result<CheckpointResponse> {
    // The instance must be running; its status and the checkpoint are read
    // together.
    let existing = match state
        .persistence
        .load_checkpoint_with_status(&request.instance_id, &request.checkpoint_id)
        .await?
    {
        Some((CoreInstanceStatus::Running, existing)) => existing,
        Some((status, _)) => {
            return Err(CoreError::InvalidInstanceState {
                instance_id: request.instance_id.clone(),
                expected: "running".to_string(),
                actual: format!("{status:?}"),
            }
            .into());
        }
        None => {
            return Err(CoreError::InstanceNotFound {
                instance_id: request.instance_id.clone(),
            }
            .into());
        }
    };
    if let Some(existing) = existing {
        return found_response(
            state,
            &request.instance_id,
            &request.checkpoint_id,
            existing.state,
        )
        .await;
    }
    Ok(CheckpointResponse {
        found: false,
        state: vec![],
        pending_signal: get_pending_signal(state.persistence.as_ref(), &request.instance_id)
            .await?,
        custom_signal: None,
    })
}

/// Record a result checkpoint; the first committed bytes win.
///
/// - If checkpoint with this ID exists, returns the existing state (for resume)
/// - If checkpoint doesn't exist, saves the state and returns empty (fresh execution)
///
/// Also serves as heartbeat - updates instance's last activity timestamp.
/// Includes pending signal information so instance can react to cancel/pause.
///
/// This is a write only. Empty `state` is refused rather than read as a
/// probe: storing it would make an empty checkpoint every later write
/// adopts, and a lookup is [`handle_checkpoint_lookup`].
#[instrument(skip(state, request), fields(instance_id = %request.instance_id, checkpoint_id = %request.checkpoint_id))]
pub async fn handle_checkpoint(
    state: &InstanceHandlerState,
    request: CheckpointRequest,
) -> Result<CheckpointResponse> {
    debug!(
        state_size = request.state.len(),
        "Processing checkpoint request"
    );
    if request.state.is_empty() {
        return Err(CoreError::ValidationError {
            field: "state".to_string(),
            message: "an empty checkpoint is a lookup, not a write".to_string(),
        }
        .into());
    }

    // 1. Validate instance exists and is running. An owned write is fenced by
    // the store atomically with the write, which also requires `running`;
    // only a writer without a lease needs this separate read.
    if request.owner.is_none() {
        ensure_instance_running(state.persistence.as_ref(), &request.instance_id).await?;
    }

    // 2. Check if checkpoint already exists. Capture pairs (`_c`, `x_c`,
    // `each~i_c`) are mutable (latest-write-wins), so they bypass this
    // first-write-wins check and flow straight to `record_checkpoint`.
    if !crate::persistence::checkpoint_scope::is_capture_checkpoint(&request.checkpoint_id)
        && let Some(existing) = state
            .persistence
            .load_checkpoint(&request.instance_id, &request.checkpoint_id)
            .await?
    {
        debug!(
            checkpoint_id = %request.checkpoint_id,
            state_size = existing.state.len(),
            "Found existing checkpoint - returning for resume"
        );
        return found_response(
            state,
            &request.instance_id,
            &request.checkpoint_id,
            existing.state,
        )
        .await;
    }

    // 4. Record it. The first committed bytes win: a writer that raced past
    // the read above gets the winner's bytes back and resumes from them, as
    // if its read had hit. The instance's checkpoint pointer moves with the
    // insert, in the same transaction.
    match state
        .persistence
        .record_checkpoint(
            &request.instance_id,
            &request.checkpoint_id,
            &request.state,
            request.owner.as_ref(),
        )
        .await?
    {
        CheckpointWrite::Existing(winner) => {
            debug!(
                checkpoint_id = %request.checkpoint_id,
                "Checkpoint committed concurrently - adopting the first write"
            );
            return found_response(state, &request.instance_id, &request.checkpoint_id, winner)
                .await;
        }
        CheckpointWrite::Recorded => {}
    }

    // 5. Check for pending signals to include in response
    let (pending_signal, custom_signal) =
        signals(state, &request.instance_id, &request.checkpoint_id).await?;

    if pending_signal.is_some() || custom_signal.is_some() {
        debug!(
            ?pending_signal,
            has_custom = custom_signal.is_some(),
            "Checkpoint saved with pending signal"
        );
    } else {
        debug!("New checkpoint saved successfully");
    }

    Ok(CheckpointResponse {
        found: false,
        state: Vec::new(),
        pending_signal,
        custom_signal,
    })
}

/// A hit: hand back the stored bytes with any pending lifecycle signal and
/// the custom signal addressed to this checkpoint.
async fn found_response(
    state: &InstanceHandlerState,
    instance_id: &str,
    checkpoint_id: &str,
    stored: Vec<u8>,
) -> Result<CheckpointResponse> {
    let (pending_signal, custom_signal) = signals(state, instance_id, checkpoint_id).await?;
    Ok(CheckpointResponse {
        found: true,
        state: stored,
        pending_signal,
        custom_signal,
    })
}

/// The pending lifecycle signal and `checkpoint_id`'s custom signal, which a
/// checkpoint call answers with, read together.
async fn signals(
    state: &InstanceHandlerState,
    instance_id: &str,
    checkpoint_id: &str,
) -> std::result::Result<(Option<Signal>, Option<CustomSignal>), CoreError> {
    let (pending, custom) = state
        .persistence
        .get_signals(instance_id, checkpoint_id)
        .await?;
    Ok((
        pending.map(|signal| Signal {
            command_id: signal.command_id,
            instance_id: instance_id.to_string(),
            signal_type: SignalType::from(signal.signal_type).into(),
            payload: signal.payload.unwrap_or_default(),
        }),
        custom.map(|sig| CustomSignal {
            signal_id: sig.signal_id,
            checkpoint_id: checkpoint_id.to_string(),
            payload: sig.payload.unwrap_or_default(),
        }),
    ))
}

/// Validate that an instance exists and is still running.
///
/// Validate before writing so a missing or terminal instance is reported as a
/// caller error rather than an implementation-specific storage failure.
async fn ensure_instance_running(
    persistence: &dyn Persistence,
    instance_id: &str,
) -> std::result::Result<(), CoreError> {
    match persistence.get_instance_meta(instance_id).await? {
        Some(inst) if inst.status == CoreInstanceStatus::Running => Ok(()),
        Some(inst) => Err(CoreError::InvalidInstanceState {
            instance_id: instance_id.to_string(),
            expected: "running".to_string(),
            actual: format!("{:?}", inst.status),
        }),
        None => Err(CoreError::InstanceNotFound {
            instance_id: instance_id.to_string(),
        }),
    }
}

/// Helper to get the pending instance-wide signal for an instance.
async fn get_pending_signal(
    persistence: &dyn Persistence,
    instance_id: &str,
) -> std::result::Result<Option<Signal>, CoreError> {
    Ok(persistence
        .get_pending_signal(instance_id)
        .await?
        .map(|signal| Signal {
            command_id: signal.command_id,
            instance_id: instance_id.to_string(),
            signal_type: SignalType::from(signal.signal_type).into(),
            payload: signal.payload.unwrap_or_default(),
        }))
}

/// Get checkpoint handler - read-only lookup without saving.
///
/// Returns the checkpoint state if found, or empty if not found.
#[instrument(skip(state, request), fields(instance_id = %request.instance_id, checkpoint_id = %request.checkpoint_id))]
pub async fn handle_get_checkpoint(
    state: &InstanceHandlerState,
    request: GetCheckpointRequest,
) -> Result<GetCheckpointResponse> {
    debug!("Looking up checkpoint (read-only)");

    // 1. Validate instance exists and 2. look up the checkpoint, together.
    let Some((_, checkpoint)) = state
        .persistence
        .load_checkpoint_with_status(&request.instance_id, &request.checkpoint_id)
        .await?
    else {
        return Err(CoreError::InstanceNotFound {
            instance_id: request.instance_id.clone(),
        }
        .into());
    };
    if let Some(checkpoint) = checkpoint {
        debug!(
            checkpoint_id = %request.checkpoint_id,
            state_size = checkpoint.state.len(),
            "Checkpoint found"
        );
        return Ok(GetCheckpointResponse {
            found: true,
            state: checkpoint.state,
        });
    }

    debug!(checkpoint_id = %request.checkpoint_id, "Checkpoint not found");
    Ok(GetCheckpointResponse {
        found: false,
        state: Vec::new(),
    })
}

/// How long a single sleep tick lasts before the sleep looks up again.
///
/// Mirrors the runtime host's signal-poll interval: one persistence read per
/// second is what a Wait poll loop already costs, and a delay shorter than one
/// tick still performs exactly one uninterrupted sleep.
pub const SLEEP_POLL_INTERVAL: Duration = Duration::from_millis(1000);

/// Handle durable sleep request.
///
/// Saves the checkpoint state before sleeping, then sleeps in-process.
/// This ensures the state is durable and can be restored if the process
/// is killed during the sleep.
///
/// The sleep is a poll loop rather than one long await, for two reasons a
/// single `tokio::time::sleep` cannot serve:
///
/// - A cancel that arrives mid-sleep must be seen. The signal is reported back
///   in `pending_signal` and deliberately *not* acknowledged here, so the guest
///   observes it on its own `check-signals` and drives the ack path that writes
///   status `cancelled`.
/// - A sleeping instance must not look like a hung one. Each tick records a
///   heartbeat event, which is the proof of life the staleness reaper judges on;
///   without it any sleep longer than the heartbeat window is reaped as failed.
#[instrument(skip(state, request), fields(instance_id = %request.instance_id, checkpoint_id = %request.checkpoint_id))]
pub async fn handle_sleep(
    state: &InstanceHandlerState,
    request: SleepRequest,
) -> Result<SleepResponse> {
    debug!(
        duration_ms = request.duration_ms,
        state_size = request.state.len(),
        "Processing sleep request"
    );

    // 1. Validate instance exists and is running, exactly as the checkpoint
    // path does. The save below writes a row keyed on the instance, so an
    // unknown instance would otherwise be reported as a checkpoint-save
    // failure — a retryable-looking error for a caller mistake. The check is
    // unconditional: sleeping out the clock on behalf of an instance that
    // isn't running is just as wrong when there is no checkpoint to save.
    if request.owner.is_none() {
        ensure_instance_running(state.persistence.as_ref(), &request.instance_id).await?;
    }

    // 2. Save checkpoint before sleeping (for durability), and point the
    // instance at it, in one fenced write.
    if !request.checkpoint_id.is_empty() {
        state
            .persistence
            .save_sleep_checkpoint(
                &request.instance_id,
                &request.checkpoint_id,
                &request.state,
                request.owner.as_ref(),
            )
            .await?;

        debug!(checkpoint_id = %request.checkpoint_id, "Sleep checkpoint saved");
    }

    // 3. Sleep in-process; environment may hibernate managed instances separately.
    let deadline = Instant::now() + Duration::from_millis(request.duration_ms);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(SleepResponse {
                pending_signal: None,
            });
        }

        tokio::time::sleep(remaining.min(SLEEP_POLL_INTERVAL)).await;

        // A delay that fits inside one tick is done here, and has cost nothing
        // beyond the sleep itself — no heartbeat, no signal read.
        if Instant::now() >= deadline {
            return Ok(SleepResponse {
                pending_signal: None,
            });
        }

        // Proof of life for the staleness reaper, which judges liveness from
        // `instance_events` and counts any event.
        record_sleep_heartbeat(state, &request.instance_id, request.owner.as_ref()).await?;

        if let Some(signal) = get_pending_signal(state.persistence.as_ref(), &request.instance_id)
            .await?
            .filter(interrupts_sleep)
        {
            debug!(
                signal_type = signal.signal_type,
                "Pending signal observed during sleep - waking early"
            );
            return Ok(SleepResponse {
                pending_signal: Some(signal),
            });
        }
    }
}

/// Signals that end a sleep early. Cancel and shutdown both terminate the run,
/// so burning the rest of the clock serves nobody; pause is handled
/// at the guest's own poll sites and leave the sleep alone.
fn interrupts_sleep(signal: &Signal) -> bool {
    SignalType::try_from_i32(signal.signal_type)
        .is_some_and(|kind| crate::lifecycle::interrupts_sleep(kind.into()))
}

/// Record a heartbeat for a sleeping instance.
///
/// Best-effort: a heartbeat that fails to persist must not fail the sleep, since
/// the sleep itself is still perfectly valid. The worst case is the instance
/// looking stale, which is exactly the pre-existing behaviour.
///
/// The one failure that does end the sleep is losing the root: a superseded
/// execution must stop, not sleep out its clock on a run it no longer owns.
async fn record_sleep_heartbeat(
    state: &InstanceHandlerState,
    instance_id: &str,
    owner: crate::persistence::ExecutionWriter<'_>,
) -> std::result::Result<(), CoreError> {
    let event = EventRecord {
        id: None,
        instance_id: instance_id.to_string(),
        event_type: crate::domain::EventType::Heartbeat,
        checkpoint_id: None,
        payload: None,
        created_at: Utc::now(),
        subtype: None,
    };
    match state
        .persistence
        .append_execution_event(&event, owner)
        .await
    {
        Err(error @ CoreError::Superseded { .. }) => Err(error),
        Err(error) => {
            debug!(%error, "Failed to record sleep heartbeat");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;

    use super::*;
    use crate::instance_handlers::mock_persistence::{
        MockPersistence, make_checkpoint, make_instance, make_signal,
    };
    use crate::persistence::CustomSignalRecord;

    #[tokio::test]
    async fn test_checkpoint_instance_not_found() {
        let persistence = Arc::new(MockPersistence::new());
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "nonexistent".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"test state".to_vec(),
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_checkpoint_instance_not_running() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Completed,
        )));
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"test state".to_vec(),
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_checkpoint_new_saves_state() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"test state".to_vec(),
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await.unwrap();
        assert!(!result.found); // New checkpoint, not found
    }

    /// The write handler is a write only: empty state is refused and
    /// nothing is stored, so no empty checkpoint can become the first write.
    #[tokio::test]
    async fn checkpoint_write_refuses_empty_state() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());
        let Err(error) = handle_checkpoint(
            &state,
            CheckpointRequest {
                instance_id: "inst-1".to_string(),
                checkpoint_id: "cp-1".to_string(),
                state: Vec::new(),
                owner: None,
            },
        )
        .await
        else {
            panic!("an empty write must be refused");
        };
        assert!(matches!(
            error.downcast_ref::<CoreError>(),
            Some(CoreError::ValidationError { .. })
        ));
        assert!(
            persistence
                .load_checkpoint("inst-1", "cp-1")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// The external call keeps its contract: empty state reads (and never
    /// writes), anything else records first-wins.
    #[tokio::test]
    async fn checkpoint_call_reads_on_empty_state_and_records_otherwise() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());
        let call = |bytes: &[u8]| CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: bytes.to_vec(),
            owner: None,
        };
        let miss = handle_checkpoint_call(&state, call(b"")).await.unwrap();
        assert!(!miss.found);
        assert!(
            persistence
                .load_checkpoint("inst-1", "cp-1")
                .await
                .unwrap()
                .is_none(),
            "a probe must not write"
        );
        let first = handle_checkpoint_call(&state, call(b"first"))
            .await
            .unwrap();
        assert!(!first.found);
        let hit = handle_checkpoint_call(&state, call(b"")).await.unwrap();
        assert!(hit.found);
        assert_eq!(hit.state, b"first");
        let lookup = handle_checkpoint_lookup(
            &state,
            GetCheckpointRequest {
                instance_id: "inst-1".to_string(),
                checkpoint_id: "cp-1".to_string(),
            },
        )
        .await
        .unwrap();
        assert!(lookup.found);
        assert_eq!(lookup.state, b"first");
    }

    #[tokio::test]
    async fn test_checkpoint_existing_returns_state() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_checkpoint(make_checkpoint("inst-1", "cp-1", b"existing state")),
        );
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"new state".to_vec(), // This should be ignored
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await.unwrap();
        assert!(result.found);
        assert_eq!(result.state, b"existing state");
    }

    #[tokio::test]
    async fn test_checkpoint_returns_pending_signal() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Cancel)),
        );
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"test state".to_vec(),
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await.unwrap();
        assert!(result.pending_signal.is_some());
        let signal = result.pending_signal.unwrap();
        assert_eq!(signal.signal_type, SignalType::SignalCancel as i32);
    }

    #[tokio::test]
    async fn test_checkpoint_returns_custom_signal() {
        let custom_signal = CustomSignalRecord {
            signal_id: "test-signal-value".into(),
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            payload: Some(b"custom payload".to_vec()),
            created_at: Utc::now(),
        };
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_custom_signal(custom_signal),
        );
        let state = InstanceHandlerState::new(persistence);

        let request = CheckpointRequest {
            instance_id: "inst-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
            state: b"test state".to_vec(),
            owner: None,
        };

        let result = handle_checkpoint(&state, request).await.unwrap();
        assert!(result.custom_signal.is_some());
        let cs = result.custom_signal.unwrap();
        assert_eq!(cs.checkpoint_id, "cp-1");
        assert_eq!(cs.payload, b"custom payload");
    }

    /// A missing instance must be rejected before checkpoint persistence,
    /// regardless of whether the backend itself checks instance existence.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_instance_not_found() {
        let persistence = Arc::new(MockPersistence::new());
        let state = InstanceHandlerState::new(persistence.clone());

        let request = SleepRequest {
            instance_id: "does-not-exist".to_string(),
            duration_ms: 30_000,
            checkpoint_id: "delay-1".to_string(),
            state: b"sleep state".to_vec(),
            owner: None,
        };
        let Err(error) = handle_sleep(&state, request).await else {
            panic!("an unknown instance must be rejected, not slept on");
        };

        assert!(
            matches!(
                error.downcast_ref::<CoreError>(),
                Some(CoreError::InstanceNotFound { instance_id }) if instance_id == "does-not-exist"
            ),
            "expected InstanceNotFound, got: {error:?}"
        );
        assert!(
            persistence
                .load_checkpoint("does-not-exist", "delay-1")
                .await
                .unwrap()
                .is_none(),
            "nothing may be written for an instance that does not exist"
        );
    }

    /// The validation is unconditional: an empty `checkpoint_id` skips the save,
    /// but sleeping out the clock for an instance that does not exist is just as
    /// wrong, and returning `Ok` after it would be worse.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_without_checkpoint_still_validates_instance() {
        let persistence = Arc::new(MockPersistence::new());
        let state = InstanceHandlerState::new(persistence);

        let Err(error) = handle_sleep(&state, sleep_request(30_000)).await else {
            panic!("an unknown instance must be rejected even with no checkpoint to save");
        };

        assert!(
            matches!(
                error.downcast_ref::<CoreError>(),
                Some(CoreError::InstanceNotFound { .. })
            ),
            "expected InstanceNotFound, got: {error:?}"
        );
    }

    /// A finished instance is the other caller error the checkpoint path already
    /// reports: the sleep would park on a run nobody is waiting for.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_instance_not_running() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Cancelled,
        )));
        let state = InstanceHandlerState::new(persistence);

        let Err(error) = handle_sleep(&state, sleep_request(30_000)).await else {
            panic!("a terminal instance must be rejected");
        };

        assert!(
            matches!(
                error.downcast_ref::<CoreError>(),
                Some(CoreError::InvalidInstanceState { actual, .. }) if actual == "Cancelled"
            ),
            "expected InvalidInstanceState, got: {error:?}"
        );
    }

    /// A sleep request for `duration_ms` against the shared test instance.
    fn sleep_request(duration_ms: u64) -> SleepRequest {
        SleepRequest {
            instance_id: "inst-1".to_string(),
            duration_ms,
            checkpoint_id: String::new(),
            state: Vec::new(),
            owner: None,
        }
    }

    fn heartbeat_count(persistence: &MockPersistence) -> usize {
        persistence
            .get_events()
            .iter()
            .filter(|event| event.event_type == crate::domain::EventType::Heartbeat)
            .count()
    }

    /// The SYN-606 regression. A cancel written while the instance is parked in
    /// a durable Delay used to be ignored for the sleep's whole duration: the
    /// handler burned the full clock, reported nothing, and the run carried on
    /// to its natural end. It must now wake early and report the signal.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_wakes_early_on_pending_cancel() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Cancel)),
        );
        let state = InstanceHandlerState::new(persistence);

        let started = Instant::now();
        let response = handle_sleep(&state, sleep_request(30_000)).await.unwrap();
        let elapsed = started.elapsed();

        let signal = response
            .pending_signal
            .expect("a pending cancel must be reported back");
        assert_eq!(signal.signal_type, SignalType::SignalCancel as i32);
        assert!(
            elapsed < Duration::from_millis(30_000),
            "the sleep must be cut short, not run its full duration (took {elapsed:?})"
        );
    }

    /// Shutdown is the drain-time sibling of cancel — it also ends the run, so
    /// sleeping out the clock serves nobody.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_wakes_early_on_pending_shutdown() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Shutdown)),
        );
        let state = InstanceHandlerState::new(persistence);

        let response = handle_sleep(&state, sleep_request(30_000)).await.unwrap();
        let signal = response
            .pending_signal
            .expect("a pending shutdown must be reported back");
        assert_eq!(signal.signal_type, SignalType::SignalShutdown as i32);
    }

    /// A pause is handled at the guest's own poll sites and must not truncate
    /// the delay — otherwise the step would silently finish early.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_ignores_pending_pause() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Pause)),
        );
        let state = InstanceHandlerState::new(persistence);

        let started = Instant::now();
        let response = handle_sleep(&state, sleep_request(5_000)).await.unwrap();

        assert!(response.pending_signal.is_none());
        assert_eq!(
            started.elapsed(),
            Duration::from_millis(5_000),
            "a pause must leave the sleep's duration alone"
        );
    }

    /// The no-signal path is the common one and must be untouched: the full
    /// requested duration, no early exit.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_without_signal_runs_full_duration() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence);

        let started = Instant::now();
        let response = handle_sleep(&state, sleep_request(5_000)).await.unwrap();

        assert!(response.pending_signal.is_none());
        assert_eq!(started.elapsed(), Duration::from_millis(5_000));
    }

    /// A sleeping instance must not look like a hung one. The staleness reaper
    /// judges liveness from `instance_events`, and a durable Delay used to emit
    /// none at all — which is why any Delay past the heartbeat window was
    /// reaped as `failed`.
    #[tokio::test(start_paused = true)]
    async fn test_long_sleep_emits_heartbeats() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        handle_sleep(&state, sleep_request(5_000)).await.unwrap();

        // One per elapsed poll tick; the final tick lands on the deadline and
        // returns instead of beating.
        assert_eq!(heartbeat_count(&persistence), 4);
    }

    /// A delay shorter than one poll tick is the overwhelmingly common case
    /// (fixtures use single-digit milliseconds). It must cost exactly one sleep
    /// and no persistence traffic at all.
    #[tokio::test(start_paused = true)]
    async fn test_short_sleep_does_not_poll_or_heartbeat() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Cancel)),
        );
        let state = InstanceHandlerState::new(persistence.clone());

        let started = Instant::now();
        let response = handle_sleep(&state, sleep_request(25)).await.unwrap();

        assert_eq!(started.elapsed(), Duration::from_millis(25));
        assert!(
            response.pending_signal.is_none(),
            "a sub-tick sleep finishes before it would ever look"
        );
        assert_eq!(heartbeat_count(&persistence), 0);
    }

    /// The sleep checkpoint is still saved before any of the polling happens —
    /// durability must not regress just because the sleep can now end early.
    #[tokio::test(start_paused = true)]
    async fn test_sleep_saves_checkpoint_before_waking_early() {
        let persistence = Arc::new(
            MockPersistence::new()
                .with_instance(make_instance(
                    "inst-1",
                    "tenant-1",
                    CoreInstanceStatus::Running,
                ))
                .with_signal(make_signal("inst-1", CoreSignalType::Cancel)),
        );
        let state = InstanceHandlerState::new(persistence.clone());

        let request = SleepRequest {
            instance_id: "inst-1".to_string(),
            duration_ms: 30_000,
            checkpoint_id: "delay-1".to_string(),
            state: b"sleep state".to_vec(),
            owner: None,
        };
        let response = handle_sleep(&state, request).await.unwrap();

        assert!(response.pending_signal.is_some());
        let saved = persistence
            .load_checkpoint("inst-1", "delay-1")
            .await
            .unwrap()
            .expect("the sleep checkpoint must be persisted");
        assert_eq!(saved.state, b"sleep state");
    }

    #[tokio::test]
    async fn test_capture_checkpoint_overwrites_on_subsequent_write() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let first = handle_checkpoint(
            &state,
            CheckpointRequest {
                instance_id: "inst-1".to_string(),
                checkpoint_id: "_c".to_string(),
                state: b"pair-1".to_vec(),
                owner: None,
            },
        )
        .await
        .unwrap();
        assert!(!first.found);

        let second = handle_checkpoint(
            &state,
            CheckpointRequest {
                instance_id: "inst-1".to_string(),
                checkpoint_id: "_c".to_string(),
                state: b"pair-2".to_vec(),
                owner: None,
            },
        )
        .await
        .unwrap();
        assert!(!second.found);
        assert!(second.state.is_empty());

        let stored = persistence
            .load_checkpoint("inst-1", "_c")
            .await
            .unwrap()
            .expect("capture checkpoint stored");
        assert_eq!(stored.state, b"pair-2");
    }
}
