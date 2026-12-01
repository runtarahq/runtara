// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Instance event handlers: generic event ingestion and retry-attempt logging.

use crate::domain::InstanceStatus as CoreInstanceStatus;

use anyhow::Result;
use chrono::{DateTime, Utc};
use tracing::{debug, info, instrument, warn};

use super::state::InstanceHandlerState;
use super::types::{InstanceEvent, InstanceEventResponse, InstanceEventType, RetryAttemptEvent};
use crate::error::CoreError;
use crate::lifecycle::TransitionOutcome;
use crate::persistence::{CompleteInstanceParams, EventRecord};

/// Handle instance event.
///
/// Processes events from instances:
/// - **Heartbeat**: Update activity timestamp
/// - **Completed**: Mark instance as completed, store output
/// - **Failed**: Mark instance as failed, store error
/// - **Suspended**: Mark instance as suspended
/// - **Custom**: Store custom event for telemetry (debug events, etc.)
///
/// All events return `InstanceEventResponse` to acknowledge persistence.
/// This ensures no events are lost due to race conditions when the process exits.
#[instrument(skip(state, event), fields(
    instance_id = %event.instance_id,
    checkpoint_id = ?event.checkpoint_id,
    event_type = ?event.event_type(),
))]
pub async fn handle_instance_event(
    state: &InstanceHandlerState,
    event: InstanceEvent,
) -> Result<InstanceEventResponse> {
    debug!(
        event_type = ?event.event_type,
        checkpoint_id = ?event.checkpoint_id,
        payload_size = event.payload.len(),
        timestamp_ms = event.timestamp_ms,
        "Received instance event"
    );

    // 1. Convert the incoming event to a timeline event.
    let event_type = crate::domain::EventType::from(event.event_type());

    // 2. Validate instance_id is not empty
    if event.instance_id.is_empty() {
        return Err(CoreError::ValidationError {
            field: "instance_id".to_string(),
            message: "instance_id is required".to_string(),
        }
        .into());
    }

    // 3. Determine timestamp
    let created_at = DateTime::from_timestamp_millis(event.timestamp_ms).unwrap_or_else(Utc::now);

    // 4. The event record, and the status transition a terminal event asks
    // for. Each transition is `if_running()`-guarded so a queued event cannot
    // overwrite an outcome the monitor already recorded (e.g. a crash).
    let event_record = EventRecord {
        id: None,
        instance_id: event.instance_id.clone(),
        event_type,
        checkpoint_id: event.checkpoint_id.clone(),
        payload: if event.payload.is_empty() {
            None
        } else {
            Some(event.payload.clone())
        },
        created_at,
        subtype: event.subtype.clone(),
    };
    let failure = std::str::from_utf8(&event.payload)
        .ok()
        .filter(|error| !error.is_empty())
        .unwrap_or(if event.payload.is_empty() {
            "Unknown error"
        } else {
            "Unknown error (binary payload)"
        });
    let transition = match event.event_type() {
        InstanceEventType::EventCompleted => {
            let mut params =
                CompleteInstanceParams::new(&event.instance_id, CoreInstanceStatus::Completed)
                    .if_running();
            if !event.payload.is_empty() {
                params = params.with_output(&event.payload);
            }
            Some(params)
        }
        InstanceEventType::EventFailed => Some(
            CompleteInstanceParams::new(&event.instance_id, CoreInstanceStatus::Failed)
                .if_running()
                .with_error(failure),
        ),
        InstanceEventType::EventSuspended => {
            // A suspend event carries no payload. Warn if one turns up so a
            // stale out-of-tree client is loud rather than silently parking
            // with no wake armed: durable sleep has its own endpoint.
            if !event.payload.is_empty() {
                warn!(
                    payload_len = event.payload.len(),
                    checkpoint_id = ?event.checkpoint_id,
                    "Suspend event carried a payload; ignoring it, no wake armed"
                );
            }
            Some(
                CompleteInstanceParams::new(&event.instance_id, CoreInstanceStatus::Suspended)
                    .if_running(),
            )
        }
        InstanceEventType::EventHeartbeat | InstanceEventType::EventCustom => None,
    };

    let terminal_status = transition.as_ref().map(|p| p.status);
    // 5. Persist. An execution's terminal event and its transition commit
    // together, fenced by its lease: a retry after a lost acknowledgement is
    // recognised and writes nothing, and a superseded execution writes
    // nothing at all. Anything else appends the event, then transitions.
    let persisted = match (&event.owner, transition) {
        (Some(lease), Some(params)) => {
            let status = params.status;
            match state
                .persistence
                .complete_execution(lease, params, Some(&event_record))
                .await?
            {
                TransitionOutcome::Applied => {
                    log_transition(status, true, failure);
                    true
                }
                TransitionOutcome::AlreadyApplied => {
                    debug!(?status, "Terminal event already applied by this execution");
                    false
                }
                TransitionOutcome::Superseded => {
                    return Err(CoreError::Superseded {
                        instance_id: event.instance_id.clone(),
                    }
                    .into());
                }
            }
        }
        (owner, transition) => {
            state
                .persistence
                .append_execution_event(&event_record, owner.as_ref())
                .await?;
            match transition {
                Some(params) => {
                    let status = params.status;
                    let applied = state.persistence.complete_instance(params).await?;
                    log_transition(status, applied, failure);
                }
                None => debug!(subtype = ?event.subtype, "Event recorded"),
            }
            true
        }
    };

    // Report the event where every event is already passing. Doing it here
    // rather than at a call site means a new event kind cannot be added
    // without being reported — the alternative drifts silently, and a counter
    // that undercounts reads as a stall. Which subtypes are worth counting is
    // the observer's decision, not this crate's. A retried terminal event that
    // wrote nothing is not reported again.
    if persisted && let Some(observer) = &state.event_observer {
        observer.on_event_persisted(event.subtype.as_deref());
        observer.on_instance_event(&super::state::PersistedInstanceEvent {
            instance_id: &event.instance_id,
            event_type,
            subtype: event.subtype.as_deref(),
            payload: (!event.payload.is_empty()).then_some(event.payload.as_slice()),
            terminal_status,
        });
    }

    Ok(InstanceEventResponse {
        success: true,
        error: None,
    })
}

fn log_transition(status: CoreInstanceStatus, applied: bool, error: &str) {
    match (status, applied) {
        (CoreInstanceStatus::Completed, true) => info!("Instance completed successfully"),
        (CoreInstanceStatus::Failed, true) => warn!(error = %error, "Instance failed"),
        (CoreInstanceStatus::Suspended, true) => info!("Instance suspended"),
        (status, true) => info!(?status, "Instance transitioned"),
        (status, false) => {
            warn!(?status, "Instance transition skipped (not running)")
        }
    }
}

/// Handle retry attempt event (fire-and-forget).
///
/// Records a retry attempt through [`Persistence::save_retry_attempt`](crate::persistence::Persistence::save_retry_attempt).
///
/// This is sent by the SDK when a durable function fails and is about
/// to be retried (before the backoff delay).
#[instrument(skip(state, event), fields(
    instance_id = %event.instance_id,
    checkpoint_id = %event.checkpoint_id,
    attempt = event.attempt_number,
    error_message = ?event.error_message,
))]
pub async fn handle_retry_attempt(
    state: &InstanceHandlerState,
    event: RetryAttemptEvent,
) -> Result<()> {
    debug!(timestamp_ms = event.timestamp_ms, "Recording retry attempt");

    // Save retry attempt record for audit trail
    state
        .persistence
        .record_retry_attempt(
            &event.instance_id,
            &event.checkpoint_id,
            event.attempt_number as i32,
            event.error_message.as_deref(),
            event.owner.as_ref(),
        )
        .await?;

    if let Some(ref meta) = event.error_metadata {
        info!(
            error_category = ?meta.category(),
            error_severity = ?meta.severity(),
            retry_hint = ?meta.retry_hint(),
            error_code = ?meta.error_code,
            retry_after_ms = ?meta.retry_after_ms,
            "Retry attempt with error metadata"
        );
    }

    debug!("Retry attempt recorded");

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::instance_handlers::mock_persistence::{MockPersistence, make_instance};
    use crate::persistence::Persistence;

    #[tokio::test]
    async fn test_handle_event_heartbeat() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventHeartbeat as i32,
            checkpoint_id: None,
            payload: Vec::new(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: None,
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Verify event was inserted
        let events = persistence.get_events();
        assert!(!events.is_empty());
        assert_eq!(events[0].event_type, crate::domain::EventType::Heartbeat);
    }

    #[tokio::test]
    async fn test_handle_event_completed() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventCompleted as i32,
            checkpoint_id: None,
            payload: b"result".to_vec(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: None,
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Verify instance was completed
        let inst = persistence.get_instance("inst-1").await.unwrap().unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Completed);
    }

    #[tokio::test]
    async fn test_handle_event_failed() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventFailed as i32,
            checkpoint_id: None,
            payload: b"error message".to_vec(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: None,
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Verify instance was failed
        let inst = persistence.get_instance("inst-1").await.unwrap().unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Failed);
    }

    #[tokio::test]
    async fn test_handle_event_suspended() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventSuspended as i32,
            checkpoint_id: None,
            payload: Vec::new(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: None,
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Verify instance was suspended
        let inst = persistence.get_instance("inst-1").await.unwrap().unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
    }

    /// Every persisted event must reach an observer that is watching, with its
    /// subtype passed through verbatim.
    ///
    /// This is the seam that lets a host count what it cares about without
    /// core knowing what any subtype means. Nothing else proves the wiring: an
    /// observer that is never called passes every test written against the
    /// observer itself, which is exactly how the counter behind it shipped
    /// reporting "not measured" forever.
    #[tokio::test]
    async fn every_persisted_event_reaches_the_observer_with_its_subtype() {
        use std::sync::Mutex;

        struct Recording(Mutex<Vec<Option<String>>>);
        impl super::super::InstanceEventObserver for Recording {
            fn on_event_persisted(&self, subtype: Option<&str>) {
                self.0.lock().unwrap().push(subtype.map(str::to_string));
            }
        }

        let observer = Arc::new(Recording(Mutex::new(Vec::new())));
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state =
            InstanceHandlerState::new(persistence.clone()).with_event_observer(observer.clone());

        let custom_event = |subtype: Option<&str>| InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventCustom as i32,
            checkpoint_id: None,
            payload: b"{}".to_vec(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: subtype.map(str::to_string),
            owner: None,
        };

        for subtype in [Some("step_debug_start"), Some("workflow_log"), None] {
            handle_instance_event(&state, custom_event(subtype))
                .await
                .unwrap();
        }

        // Core forwards all three unfiltered and untranslated. Deciding which
        // of them counts needs the producer's vocabulary and belongs to the
        // observer — core selecting for it is the coupling this seam removes.
        assert_eq!(
            *observer.0.lock().unwrap(),
            vec![
                Some("step_debug_start".to_string()),
                Some("workflow_log".to_string()),
                None
            ]
        );
    }

    /// Everything must still work with no observer attached.
    ///
    /// Most callers have no aggregator — tests, the SDK's embedded backend —
    /// and none of them should be forced to supply one.
    #[tokio::test]
    async fn events_are_handled_normally_without_an_observer() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let result = handle_instance_event(
            &state,
            InstanceEvent {
                instance_id: "inst-1".to_string(),
                event_type: InstanceEventType::EventCustom as i32,
                checkpoint_id: None,
                payload: b"{}".to_vec(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                subtype: Some("step_debug_start".to_string()),
                owner: None,
            },
        )
        .await
        .unwrap();

        assert!(result.success);
        assert_eq!(
            persistence.get_events().len(),
            1,
            "the event is still stored"
        );
    }

    #[tokio::test]
    async fn test_handle_event_custom() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventCustom as i32,
            checkpoint_id: None,
            payload: b"custom data".to_vec(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: Some("my_custom_type".to_string()),
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Verify event was inserted with subtype
        let events = persistence.get_events();
        assert!(!events.is_empty());
        assert_eq!(events[0].event_type, crate::domain::EventType::Custom);
        assert_eq!(events[0].subtype.as_deref(), Some("my_custom_type"));
    }

    #[tokio::test]
    async fn test_handle_event_suspended_with_payload_arms_no_sleep() {
        let persistence = Arc::new(MockPersistence::new().with_instance(make_instance(
            "inst-1",
            "tenant-1",
            CoreInstanceStatus::Running,
        )));
        let state = InstanceHandlerState::new(persistence.clone());

        // The shape a stale out-of-tree client would still send. Nothing in the
        // repo produces it, and nothing consumes it any more.
        let payload = serde_json::json!({
            "wake_at_ms": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp_millis(),
            "state": "dGVzdCBjaGVja3BvaW50IHN0YXRl",
        });

        let event = InstanceEvent {
            instance_id: "inst-1".to_string(),
            event_type: InstanceEventType::EventSuspended as i32,
            checkpoint_id: Some("sleep-cp-1".to_string()),
            payload: payload.to_string().into_bytes(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            subtype: None,
            owner: None,
        };

        let result = handle_instance_event(&state, event).await.unwrap();
        assert!(result.success);

        // Plain suspend: no wake armed, no "sleeping" termination, no
        // checkpoint written out of the payload.
        let inst = persistence.get_instance("inst-1").await.unwrap().unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert!(inst.sleep_until.is_none());
        assert_ne!(inst.termination_reason.as_deref(), Some("sleeping"));
        assert!(
            persistence
                .load_checkpoint("inst-1", "sleep-cp-1")
                .await
                .unwrap()
                .is_none()
        );
    }
}
