//! Managed input cases shared by real persistence backends.
use crate::domain::InstanceStatus;
use crate::persistence::{Persistence, inputs::*};
use chrono::{Duration, Utc};
use serde_json::json;

async fn fixture(p: &dyn Persistence) -> (String, InputAuthority, InputRequestSpec) {
    let id = uuid::Uuid::new_v4().to_string();
    p.register_instance(&id, "input-tenant").await.unwrap();
    p.update_instance_status(&id, InstanceStatus::Running, None)
        .await
        .unwrap();
    let owner = InputAuthority::Root {
        tenant_id: "input-tenant".into(),
        instance_id: id.clone(),
    };
    let spec = InputRequestSpec {
        signal_id: format!("{id}/wait/iteration/1"),
        response_schema: Some(json!({"answer": {"type": "string", "required": true}})),
        metadata: json!({"step_id": "ask", "action_key": "approve"}),
        deadline: None,
        on_timeout: Default::default(),
    };
    (id, owner, spec)
}

/// Replay retains the original receipt after terminal state and cannot overwrite.
pub async fn receipt_replay(p: &dyn Persistence) {
    let (id, owner, spec) = fixture(p).await;
    let inputs = p.input_requests().expect("managed inputs required");
    let registered = inputs.register_input(&owner, &spec).await.unwrap();
    assert_eq!(
        registered,
        inputs.register_input(&owner, &spec).await.unwrap()
    );
    let payload = json!({"answer": "yes", "extra": {"b": 2, "a": 1}});
    let response = ValidatedInputResponse::new(&spec, "operation-1", &payload).unwrap();
    let receipt = inputs
        .accept_input("input-tenant", &id, &response)
        .await
        .unwrap();
    assert_eq!(
        inputs
            .accept_input("input-tenant", &id, &response)
            .await
            .unwrap(),
        receipt
    );
    let answered = inputs.register_input(&owner, &spec).await.unwrap();
    assert!(matches!(answered.state, InputState::Accepted { .. }));
    assert_eq!(
        inputs
            .list_inputs("input-tenant", std::slice::from_ref(&id), 0, 20)
            .await
            .unwrap()
            .total_count,
        0
    );
    let conflicting =
        ValidatedInputResponse::new(&spec, "operation-1", &json!({"answer": "no"})).unwrap();
    assert_eq!(
        inputs.accept_input("input-tenant", &id, &conflicting).await,
        Err(InputError::OperationConflict)
    );
    let competing = ValidatedInputResponse::new(&spec, "operation-2", &payload).unwrap();
    assert_eq!(
        inputs.accept_input("input-tenant", &id, &competing).await,
        Err(InputError::AlreadyAnswered)
    );
    p.update_instance_status(&id, InstanceStatus::Cancelled, None)
        .await
        .unwrap();
    assert_eq!(
        inputs
            .replay_input(
                "input-tenant",
                &id,
                &spec.request_id(&id),
                "operation-1",
                response.replay_identity()
            )
            .await
            .unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(
        inputs
            .accept_input("input-tenant", &id, &response)
            .await
            .unwrap(),
        receipt
    );
    assert!(
        !inputs
            .get_input("input-tenant", &id, &spec.request_id(&id))
            .await
            .unwrap()
            .wake_pending
    );
    assert_eq!(
        inputs
            .replay_input(
                "foreign",
                &id,
                &spec.request_id(&id),
                "operation-1",
                response.replay_identity()
            )
            .await,
        Err(InputError::NotFound)
    );
    p.delete_instances_batch(std::slice::from_ref(&id))
        .await
        .unwrap();
    assert_eq!(
        inputs
            .replay_input(
                "input-tenant",
                &id,
                &spec.request_id(&id),
                "operation-1",
                response.replay_identity()
            )
            .await,
        Err(InputError::NotFound)
    );
}

/// Stored specs round-trip exactly: float representation and NUL escapes in
/// rendered metadata neither fail registration nor make replay conflict.
pub async fn spec_fidelity(p: &dyn Persistence) {
    let (id, owner, mut spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    spec.metadata = json!({"step_id": "ask", "context": {"big": 1e16, "text": "a\u{0}b"}});
    let registered = inputs.register_input(&owner, &spec).await.unwrap();
    assert_eq!(registered.spec, spec);
    assert_eq!(
        inputs.register_input(&owner, &spec).await.unwrap(),
        registered
    );
    let stored = inputs
        .get_input("input-tenant", &id, &spec.request_id(&id))
        .await
        .unwrap();
    assert_eq!(stored.spec, spec);
    let response =
        ValidatedInputResponse::new(&stored.spec, "fidelity", &json!({"answer": "yes"})).unwrap();
    inputs
        .accept_input("input-tenant", &id, &response)
        .await
        .unwrap();
}

/// Closed requests never reopen, and expiry applies without a completion event.
pub async fn closure_and_deadline(p: &dyn Persistence) {
    let (id, owner, mut spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    let initial = inputs.register_input(&owner, &spec).await.unwrap();
    let closed = inputs
        .close_input(&owner, &initial.request_id, InputClosure::Abandoned)
        .await
        .unwrap();
    assert!(matches!(
        closed.state,
        InputState::Closed {
            reason: InputClosure::Abandoned,
            ..
        }
    ));
    assert_eq!(inputs.register_input(&owner, &spec).await.unwrap(), closed);
    assert_eq!(
        inputs
            .accept_input(
                "input-tenant",
                &id,
                &ValidatedInputResponse::new(&spec, "late", &json!({"answer":"yes"})).unwrap()
            )
            .await,
        Err(InputError::Inactive)
    );
    spec.signal_id.push_str("/expired");
    spec.deadline = Some(Utc::now() - Duration::seconds(1));
    let expired = inputs.register_input(&owner, &spec).await.unwrap();
    assert!(matches!(
        expired.state,
        InputState::Closed {
            reason: InputClosure::Expired,
            ..
        }
    ));
    // Replay keeps the first registration: a later deadline or re-rendered
    // metadata can neither reopen nor extend it, nor fail the replaying wait.
    let original_deadline = spec.deadline;
    spec.deadline = Some(Utc::now() + Duration::hours(1));
    spec.metadata = json!({"signal_id": spec.signal_id, "rerendered": 1e16});
    let replayed = inputs.register_input(&owner, &spec).await.unwrap();
    assert_eq!(replayed, expired);
    assert_eq!(replayed.spec.deadline, original_deadline);
    spec.signal_id.push_str("/fresh");
    inputs.register_input(&owner, &spec).await.unwrap();
    let too_early = inputs
        .close_input(&owner, &spec.request_id(&id), InputClosure::Expired)
        .await
        .unwrap();
    assert_eq!(too_early.state, InputState::Open);
    p.update_instance_status(&id, InstanceStatus::Failed, None)
        .await
        .unwrap();
    let terminal = inputs
        .get_input("input-tenant", &id, &spec.request_id(&id))
        .await
        .unwrap();
    assert!(matches!(
        terminal.state,
        InputState::Closed {
            reason: InputClosure::InstanceTerminated,
            ..
        }
    ));
    assert_eq!(
        inputs
            .list_inputs("input-tenant", &[id], 0, 20)
            .await
            .unwrap()
            .total_count,
        0
    );
}

/// Neither raw-before-registration nor raw-after-acceptance can become input.
pub async fn raw_signal_boundary(p: &dyn Persistence) {
    let (id, owner, mut spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    p.put_custom_signal(&id, &spec.signal_id, b"unvalidated")
        .await
        .unwrap();
    assert_eq!(
        inputs.register_input(&owner, &spec).await,
        Err(InputError::RawSignalConflict)
    );
    spec.signal_id.push_str("/managed");
    inputs.register_input(&owner, &spec).await.unwrap();
    assert!(
        p.put_custom_signal(&id, &spec.signal_id, b"before")
            .await
            .is_err()
    );
    let receipt = inputs
        .accept_input(
            "input-tenant",
            &id,
            &ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap(),
        )
        .await
        .unwrap();
    assert!(
        p.put_custom_signal(&id, &spec.signal_id, b"after")
            .await
            .is_err()
    );
    assert_eq!(
        inputs
            .get_input("input-tenant", &id, &spec.request_id(&id))
            .await
            .unwrap()
            .state,
        InputState::Accepted { receipt }
    );
    p.put_custom_signal(&id, "unmanaged", b"first")
        .await
        .unwrap();
    p.put_custom_signal(&id, "unmanaged", b"replacement")
        .await
        .unwrap();
    assert_eq!(
        p.get_custom_signal(&id, "unmanaged")
            .await
            .unwrap()
            .unwrap()
            .payload
            .unwrap(),
        b"replacement"
    );
}

/// Concurrent replies and closure have exactly one durable winner.
pub async fn competing_operations(p: &dyn Persistence) {
    let (id, owner, spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    inputs.register_input(&owner, &spec).await.unwrap();
    let a = ValidatedInputResponse::new(&spec, "a", &json!({"answer":"a"})).unwrap();
    let b = ValidatedInputResponse::new(&spec, "b", &json!({"answer":"b"})).unwrap();
    let (a, b) = tokio::join!(
        inputs.accept_input("input-tenant", &id, &a),
        inputs.accept_input("input-tenant", &id, &b)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let receipt = a.or(b).unwrap();
    let closed = inputs
        .close_input(&owner, &spec.request_id(&id), InputClosure::Abandoned)
        .await
        .unwrap();
    assert_eq!(closed.state, InputState::Accepted { receipt });
    let mut next = spec.clone();
    next.signal_id.push_str("/next");
    inputs.register_input(&owner, &next).await.unwrap();
    let answer = ValidatedInputResponse::new(&next, "c", &json!({"answer":"c"})).unwrap();
    let request = next.request_id(&id);
    let (accepted, closed) = tokio::join!(
        inputs.accept_input("input-tenant", &id, &answer),
        inputs.close_input(&owner, &request, InputClosure::Abandoned)
    );
    let closed = closed.unwrap();
    match accepted {
        Ok(receipt) => assert_eq!(closed.state, InputState::Accepted { receipt }),
        Err(error) => {
            assert_eq!(error, InputError::Inactive);
            assert!(matches!(closed.state, InputState::Closed { .. }));
        }
    }
}

/// Request pagination is independent of event history and includes suspended roots.
pub async fn discovery(p: &dyn Persistence) {
    let (id, owner, mut spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    for index in 0..105 {
        spec.signal_id = format!("wait/{index}");
        inputs.register_input(&owner, &spec).await.unwrap();
    }
    p.update_instance_status(&id, InstanceStatus::Suspended, None)
        .await
        .unwrap();
    let page = inputs
        .list_inputs("input-tenant", std::slice::from_ref(&id), 100, 10)
        .await
        .unwrap();
    assert_eq!(page.total_count, 105);
    assert_eq!(page.requests.len(), 5);
    assert_eq!(
        inputs
            .list_inputs("input-tenant", &[], 0, 10)
            .await
            .unwrap()
            .total_count,
        0
    );
    assert!(matches!(
        inputs
            .list_inputs("foreign", std::slice::from_ref(&id), 0, 10)
            .await,
        Err(InputError::NotFound)
    ));
    let accepted = inputs
        .accept_input(
            "input-tenant",
            &id,
            &ValidatedInputResponse::new(&spec, "paused-response", &json!({"answer":"yes"}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(accepted.request_id, spec.request_id(&id));
    let instance = p.get_instance(&id).await.unwrap().unwrap();
    assert_eq!(instance.status, InstanceStatus::Suspended);
    assert!(instance.sleep_until.is_none());
}

/// Batched flags agree with discovery across lifecycle states and authorization.
pub async fn batched_discovery(p: &dyn Persistence) {
    let inputs = p.input_requests().unwrap();
    let mut ids = Vec::new();
    let mut expected = std::collections::BTreeSet::new();
    for scenario in [
        "running",
        "suspended",
        "paused",
        "accepted",
        "closed",
        "expired",
        "terminal",
        "empty",
    ] {
        let (id, owner, mut spec) = fixture(p).await;
        if scenario == "expired" {
            spec.deadline = Some(Utc::now() - Duration::seconds(1));
        }
        if scenario != "empty" {
            inputs.register_input(&owner, &spec).await.unwrap();
        }
        match scenario {
            "running" => {
                expected.insert(id.clone());
            }
            "suspended" => {
                p.update_instance_status(&id, InstanceStatus::Suspended, None)
                    .await
                    .unwrap();
                expected.insert(id.clone());
            }
            "paused" => {
                pause(p, &id).await;
                expected.insert(id.clone());
            }
            "accepted" => {
                submit_input(
                    inputs,
                    "input-tenant",
                    &id,
                    &spec.request_id(&id),
                    "batch-reply",
                    &json!({"answer":"yes"}),
                )
                .await
                .unwrap();
            }
            "closed" => {
                inputs
                    .close_input(&owner, &spec.request_id(&id), InputClosure::Abandoned)
                    .await
                    .unwrap();
            }
            "terminal" => {
                p.update_instance_status(&id, InstanceStatus::Completed, None)
                    .await
                    .unwrap();
            }
            _ => {}
        }
        ids.push(id);
    }
    // Duplicate IDs are valid, and input ordering cannot affect eligibility.
    ids.push(ids[0].clone());
    ids.reverse();
    assert_eq!(
        inputs
            .instances_with_open_inputs("input-tenant", &ids)
            .await
            .unwrap(),
        expected
    );
    let listed: std::collections::BTreeSet<_> = inputs
        .list_inputs("input-tenant", &ids, 0, 100)
        .await
        .unwrap()
        .requests
        .into_iter()
        .map(|r| r.instance_id)
        .collect();
    assert_eq!(listed, expected);
    assert!(
        inputs
            .instances_with_open_inputs("input-tenant", &[])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        inputs.instances_with_open_inputs("foreign", &ids).await,
        Err(InputError::NotFound)
    );
    ids.push(uuid::Uuid::new_v4().to_string());
    assert_eq!(
        inputs
            .instances_with_open_inputs("input-tenant", &ids)
            .await,
        Err(InputError::NotFound)
    );
}

/// Both serializations of response arrival and durable parking must make the
/// same response runnable, including a later replay after a claimed wake.
pub async fn park_and_accept(p: &dyn Persistence) {
    use crate::domain::WakeReason;
    use crate::lifecycle::{Decision, ParkReason, ParkRequest};
    for accept_first in [true, false] {
        let (id, owner, spec) = fixture(p).await;
        let inputs = p.input_requests().unwrap();
        inputs.register_input(&owner, &spec).await.unwrap();
        let response =
            ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap();
        let park = ParkRequest {
            reason: ParkReason::Signal,
            deadline: None,
        };
        if accept_first {
            inputs
                .accept_input("input-tenant", &id, &response)
                .await
                .unwrap();
            assert!(
                p.get_instance(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .sleep_until
                    .is_none()
            );
            assert!(
                inputs
                    .get_input("input-tenant", &id, &spec.request_id(&id))
                    .await
                    .unwrap()
                    .wake_pending
            );
        }
        assert!(matches!(
            p.park_instance_on_signals(&id, park, std::slice::from_ref(&spec.signal_id))
                .await
                .unwrap(),
            Decision::Applied(_)
        ));
        if !accept_first {
            assert!(
                p.get_instance(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .sleep_until
                    .is_none()
            );
            inputs
                .accept_input("input-tenant", &id, &response)
                .await
                .unwrap();
        }
        let root = p.get_instance(&id).await.unwrap().unwrap();
        assert_eq!(root.status, InstanceStatus::Suspended);
        assert!(
            root.sleep_until
                .is_some_and(|deadline| deadline <= Utc::now())
        );
        assert_eq!(root.wake_reason, Some(WakeReason::CustomSignal));
        assert!(
            !inputs
                .get_input("input-tenant", &id, &spec.request_id(&id))
                .await
                .unwrap()
                .wake_pending
        );
        assert_eq!(inputs.reconcile_input_wakes(10).await.unwrap(), 0);
        assert!(p.claim_sleeping_instance(&id).await.unwrap());
        // A receipt retry cannot restore the just-claimed wake.
        inputs
            .accept_input("input-tenant", &id, &response)
            .await
            .unwrap();
        assert!(
            p.get_instance(&id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_none()
        );
        p.update_instance_status(&id, InstanceStatus::Running, None)
            .await
            .unwrap();
        // Crash before the workflow checkpointed consumption: a new park must
        // inspect retained payloads, not only the already cleared wake intent.
        p.park_instance_on_signals(&id, park, std::slice::from_ref(&spec.signal_id))
            .await
            .unwrap();
        assert!(
            p.get_instance(&id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_some_and(|deadline| deadline <= Utc::now())
        );
        p.update_instance_status(&id, InstanceStatus::Completed, None)
            .await
            .unwrap();
        let root = p.get_instance(&id).await.unwrap().unwrap();
        assert!(root.sleep_until.is_none());
        assert!(root.wake_reason.is_none());
    }
}

async fn pause(p: &dyn Persistence, id: &str) {
    use crate::domain::SignalType;
    p.insert_signal(id, SignalType::Pause, b"").await.unwrap();
    let command = p.get_pending_signal(id).await.unwrap().unwrap();
    assert!(
        p.acknowledge_signal(id, &command.command_id, SignalType::Pause)
            .await
            .unwrap()
    );
}

/// An explicit pause accepts an open response, but it never implicitly resumes.
pub async fn paused_acceptance(p: &dyn Persistence) {
    use crate::lifecycle::{ParkReason, ParkRequest};
    for pause_first in [true, false] {
        let (id, owner, spec) = fixture(p).await;
        let inputs = p.input_requests().unwrap();
        inputs.register_input(&owner, &spec).await.unwrap();
        let park = ParkRequest {
            reason: ParkReason::Signal,
            deadline: None,
        };
        p.park_instance_on_signals(&id, park, std::slice::from_ref(&spec.signal_id))
            .await
            .unwrap();
        if pause_first {
            pause(p, &id).await;
        }
        let response =
            ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap();
        let receipt = inputs
            .accept_input("input-tenant", &id, &response)
            .await
            .unwrap();
        if !pause_first {
            pause(p, &id).await;
        }
        assert_eq!(inputs.reconcile_input_wakes(10).await.unwrap(), 0);
        let root = p.get_instance(&id).await.unwrap().unwrap();
        assert!(root.sleep_until.is_none());
        assert!(root.termination_reason.is_none());
        assert!(!p.claim_sleeping_instance(&id).await.unwrap());
        assert!(
            !p.schedule_signal_wake(&id).await.unwrap(),
            "a late raw-signal waker cannot bypass pause"
        );
        assert_eq!(
            inputs
                .accept_input("input-tenant", &id, &response)
                .await
                .unwrap(),
            receipt
        );
        assert!(
            p.get_instance(&id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_none()
        );
        // Only an explicit resume moves the root back into execution.
        p.update_instance_status(&id, InstanceStatus::Running, None)
            .await
            .unwrap();
        p.park_instance_on_signals(&id, park, std::slice::from_ref(&spec.signal_id))
            .await
            .unwrap();
        assert!(p.claim_sleeping_instance(&id).await.unwrap());
    }
}

/// A response cannot wake a different wait or overwrite an outstanding timer
/// claim's lease. Both conditions are checked in the acceptance transaction.
pub async fn wake_identity_and_claim(p: &dyn Persistence) {
    use crate::lifecycle::{ParkReason, ParkRequest};
    let (id, owner, spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    inputs.register_input(&owner, &spec).await.unwrap();
    let unrelated = format!("{}/another-wait", spec.signal_id);
    p.park_instance_on_signals(
        &id,
        ParkRequest {
            reason: ParkReason::Signal,
            deadline: None,
        },
        &[unrelated],
    )
    .await
    .unwrap();
    let response = ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap();
    inputs
        .accept_input("input-tenant", &id, &response)
        .await
        .unwrap();
    assert_eq!(inputs.reconcile_input_wakes(10).await.unwrap(), 0);
    assert!(
        p.get_instance(&id)
            .await
            .unwrap()
            .unwrap()
            .sleep_until
            .is_none()
    );
    assert!(
        inputs
            .get_input("input-tenant", &id, &spec.request_id(&id))
            .await
            .unwrap()
            .wake_pending
    );
    p.update_instance_status(&id, InstanceStatus::Cancelled, None)
        .await
        .unwrap();
    assert!(
        !inputs
            .get_input("input-tenant", &id, &spec.request_id(&id))
            .await
            .unwrap()
            .wake_pending
    );

    let (id, owner, spec) = fixture(p).await;
    inputs.register_input(&owner, &spec).await.unwrap();
    p.park_instance_on_signals(
        &id,
        ParkRequest {
            reason: ParkReason::Signal,
            deadline: Some(Utc::now() - Duration::seconds(1)),
        },
        std::slice::from_ref(&spec.signal_id),
    )
    .await
    .unwrap();
    let lease = Utc::now() + Duration::minutes(5);
    let claimed = p.claim_sleeping_instances_due(1000, lease).await.unwrap();
    assert!(claimed.iter().any(|root| root.instance_id == id));
    let response = ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap();
    inputs
        .accept_input("input-tenant", &id, &response)
        .await
        .unwrap();
    let root = p.get_instance(&id).await.unwrap().unwrap();
    // PostgreSQL stores timestamps at microsecond precision.
    assert_eq!(
        root.sleep_until.unwrap().timestamp_micros(),
        lease.timestamp_micros()
    );
    assert!(!p.claim_sleeping_instance(&id).await.unwrap());
    assert!(
        !p.schedule_signal_wake(&id).await.unwrap(),
        "raw-signal wake must not shorten an outstanding claim"
    );
    assert_eq!(inputs.reconcile_input_wakes(10).await.unwrap(), 0);
    assert!(
        !inputs
            .get_input("input-tenant", &id, &spec.request_id(&id))
            .await
            .unwrap()
            .wake_pending
    );
}

/// Scheduler retry compares the actual claim, so neither a newer claimant nor
/// an explicit pause can be overwritten by a stale worker.
pub async fn conditional_wake_retry(p: &dyn Persistence) {
    use crate::domain::WakeReason;
    use crate::lifecycle::{ParkReason, ParkRequest};
    let (id, owner, spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    inputs.register_input(&owner, &spec).await.unwrap();
    p.park_instance_on_signals(
        &id,
        ParkRequest {
            reason: ParkReason::Signal,
            deadline: None,
        },
        std::slice::from_ref(&spec.signal_id),
    )
    .await
    .unwrap();
    let response = ValidatedInputResponse::new(&spec, "answer", &json!({"answer":"yes"})).unwrap();
    inputs
        .accept_input("input-tenant", &id, &response)
        .await
        .unwrap();
    let claimed = p
        .claim_sleeping_instances_due(1000, Utc::now() + Duration::minutes(5))
        .await
        .unwrap();
    let lease = claimed
        .iter()
        .find(|root| root.instance_id == id)
        .unwrap()
        .sleep_until
        .unwrap();
    assert!(
        !p.reschedule_claimed_wake(
            &id,
            lease - Duration::seconds(1),
            Utc::now(),
            WakeReason::CustomSignal
        )
        .await
        .unwrap()
    );
    assert!(
        p.reschedule_claimed_wake(
            &id,
            lease,
            Utc::now() + Duration::seconds(1),
            WakeReason::CustomSignal
        )
        .await
        .unwrap()
    );
    assert!(
        !p.reschedule_claimed_wake(&id, lease, Utc::now(), WakeReason::CustomSignal)
            .await
            .unwrap()
    );
    let current = p
        .get_instance(&id)
        .await
        .unwrap()
        .unwrap()
        .sleep_until
        .unwrap();
    pause(p, &id).await;
    assert!(
        !p.reschedule_claimed_wake(&id, current, Utc::now(), WakeReason::CustomSignal)
            .await
            .unwrap()
    );
    assert!(
        p.get_instance(&id)
            .await
            .unwrap()
            .unwrap()
            .sleep_until
            .is_none()
    );
}

/// Enriching adapters freeze the first effective response while comparing the
/// original caller intent, and cannot replay across a principal/source boundary.
pub async fn contextual_receipt_replay(p: &dyn Persistence) {
    let (id, owner, spec) = fixture(p).await;
    let inputs = p.input_requests().unwrap();
    inputs.register_input(&owner, &spec).await.unwrap();
    let caller = json!({"answer":"yes", "data":{"b":2,"a":1}});
    let scope = json!({"report_id":"report", "block_id":"approve"});
    let context = InputAcceptanceContext::new("report_action", "viewer", &scope, &caller).unwrap();
    let payload = json!({"answer":"yes", "default":"first"});
    let first = ValidatedInputResponse::new(&spec, "context-op", &payload)
        .unwrap()
        .with_context(&context);
    let receipt = inputs
        .accept_input("input-tenant", &id, &first)
        .await
        .unwrap();
    assert_eq!(
        receipt.acceptance_context.as_deref(),
        Some(context.as_bytes())
    );
    assert_eq!(receipt.payload, canonical_payload(&payload));

    // This is the check repeated under the acceptance lock after two callers
    // have independently prepared different effective defaults.
    let changed_default = ValidatedInputResponse::new(
        &spec,
        "context-op",
        &json!({"answer":"yes", "default":"second"}),
    )
    .unwrap()
    .with_context(&context);
    assert_eq!(
        inputs
            .accept_input("input-tenant", &id, &changed_default)
            .await
            .unwrap(),
        receipt
    );
    p.update_instance_status(&id, InstanceStatus::Completed, None)
        .await
        .unwrap();
    let reordered = InputAcceptanceContext::new(
        "report_action",
        "viewer",
        &json!({"block_id":"approve", "report_id":"report"}),
        &json!({"data":{"a":1,"b":2}, "answer":"yes"}),
    )
    .unwrap();
    // Invalid new defaults cannot defeat a previously committed receipt.
    assert_eq!(
        submit_input_with_context(
            inputs,
            "input-tenant",
            &id,
            &spec.request_id(&id),
            "context-op",
            &json!({"answer":false}),
            Some(&reordered)
        )
        .await
        .unwrap(),
        receipt
    );
    for conflict in [
        InputAcceptanceContext::new("report_action", "other", &scope, &caller).unwrap(),
        InputAcceptanceContext::new("another_source", "viewer", &scope, &caller).unwrap(),
        InputAcceptanceContext::new(
            "report_action",
            "viewer",
            &json!({"report_id":"other"}),
            &caller,
        )
        .unwrap(),
        InputAcceptanceContext::new("report_action", "viewer", &scope, &json!({"answer":"no"}))
            .unwrap(),
    ] {
        assert_eq!(
            inputs
                .replay_input(
                    "input-tenant",
                    &id,
                    &spec.request_id(&id),
                    "context-op",
                    InputReplayIdentity::Context(conflict.as_bytes())
                )
                .await,
            Err(InputError::OperationConflict)
        );
    }
    assert_eq!(
        submit_input(
            inputs,
            "input-tenant",
            &id,
            &spec.request_id(&id),
            "context-op",
            &payload
        )
        .await,
        Err(InputError::OperationConflict)
    );
    assert_eq!(
        inputs
            .replay_input(
                "foreign",
                &id,
                &spec.request_id(&id),
                "context-op",
                first.replay_identity()
            )
            .await,
        Err(InputError::NotFound)
    );
    assert_eq!(
        inputs
            .replay_input(
                "input-tenant",
                &id,
                "another-request",
                "context-op",
                first.replay_identity()
            )
            .await,
        Err(InputError::OperationConflict)
    );

    // Only one principal may own a new operation, even with identical effective
    // payloads. Both backends must decide this under their acceptance lock.
    let (racing_id, racing_owner, racing_spec) = fixture(p).await;
    inputs
        .register_input(&racing_owner, &racing_spec)
        .await
        .unwrap();
    let other = InputAcceptanceContext::new("report_action", "other", &scope, &caller).unwrap();
    let one = ValidatedInputResponse::new(&racing_spec, "race-op", &payload)
        .unwrap()
        .with_context(&context);
    let two = ValidatedInputResponse::new(&racing_spec, "race-op", &payload)
        .unwrap()
        .with_context(&other);
    let (one, two) = tokio::join!(
        inputs.accept_input("input-tenant", &racing_id, &one),
        inputs.accept_input("input-tenant", &racing_id, &two)
    );
    assert!(matches!(
        (&one, &two),
        (Ok(_), Err(InputError::OperationConflict)) | (Err(InputError::OperationConflict), Ok(_))
    ));
    p.delete_instances_batch(&[id.clone(), racing_id])
        .await
        .unwrap();
    assert_eq!(
        inputs
            .replay_input(
                "input-tenant",
                &id,
                &spec.request_id(&id),
                "context-op",
                first.replay_identity()
            )
            .await,
        Err(InputError::NotFound)
    );
}

/// Two concurrent runs reaching the same signal_id get distinct request_ids,
/// both appear in queue discovery, and can be queried/answered independently.
pub async fn distinct_request_ids_across_runs(p: &dyn Persistence) {
    let inputs = p.input_requests().expect("managed inputs required");
    let shared_signal = "accept-web-order_w".to_owned();
    let mut instances = Vec::new();
    let mut specs = Vec::new();
    for _ in 0..2 {
        let (id, owner, mut spec) = fixture(p).await;
        spec.signal_id = shared_signal.clone();
        let registered = inputs.register_input(&owner, &spec).await.unwrap();
        assert_eq!(registered.request_id, spec.request_id(&id));
        instances.push((id, owner, registered));
        specs.push(spec);
    }
    assert_ne!(instances[0].2.request_id, instances[1].2.request_id);

    let ids: Vec<String> = instances.iter().map(|(id, _, _)| id.clone()).collect();
    let page = inputs
        .list_inputs("input-tenant", &ids, 0, 10)
        .await
        .unwrap();
    assert_eq!(page.total_count, 2);
    assert_eq!(page.requests.len(), 2);

    // Each request_id resolves uniquely via cross-instance lookup.
    for (id, _, req) in &instances {
        let found = inputs
            .get_input_by_request_id("input-tenant", &req.request_id)
            .await
            .unwrap();
        assert_eq!(found.instance_id, *id);
        assert_eq!(found.request_id, req.request_id);
    }

    // Closing the older run's wait leaves the newer run's wait open.
    let closed = inputs
        .close_input(
            &instances[0].1,
            &instances[0].2.request_id,
            InputClosure::Abandoned,
        )
        .await
        .unwrap();
    assert!(matches!(
        closed.state,
        InputState::Closed {
            reason: InputClosure::Abandoned,
            ..
        }
    ));
    let older_lookup = inputs
        .get_input_by_request_id("input-tenant", &instances[0].2.request_id)
        .await
        .unwrap();
    assert!(matches!(older_lookup.state, InputState::Closed { .. }));
    let newer_lookup = inputs
        .get_input_by_request_id("input-tenant", &instances[1].2.request_id)
        .await
        .unwrap();
    assert_eq!(newer_lookup.state, InputState::Open);

    p.delete_instances_batch(&ids).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::memory::InMemoryPersistence;

    #[tokio::test]
    async fn memory_distinct_request_ids_across_runs() {
        distinct_request_ids_across_runs(&InMemoryPersistence::new()).await;
    }

    #[tokio::test]
    async fn memory_contextual_receipt_replay() {
        contextual_receipt_replay(&InMemoryPersistence::new()).await;
    }

    #[tokio::test]
    async fn memory_batched_discovery() {
        batched_discovery(&InMemoryPersistence::new()).await;
    }

    #[tokio::test]
    async fn memory_conditional_wake_retry() {
        conditional_wake_retry(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_park_and_accept() {
        park_and_accept(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_paused_acceptance() {
        paused_acceptance(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_wake_identity_and_claim() {
        wake_identity_and_claim(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_receipt_replay() {
        receipt_replay(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_spec_fidelity() {
        spec_fidelity(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_closure_and_deadline() {
        closure_and_deadline(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_raw_signal_boundary() {
        raw_signal_boundary(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_competing_operations() {
        competing_operations(&InMemoryPersistence::new()).await;
    }
    #[tokio::test]
    async fn memory_discovery() {
        discovery(&InMemoryPersistence::new()).await;
    }
}
