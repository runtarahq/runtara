//! A retry from a step that clears a step's records by their durability
//! keys ([`RetryRecordTarget`]), with what the records name elsewhere: shared
//! by every backend that prepares a retry.
use chrono::Utc;
use serde_json::{Value, json};

use crate::domain::InstanceStatus;
use crate::persistence::checkpoint_scope::state_operation_id_hash;
use crate::persistence::inputs::{InputAuthority, InputRequestSpec};
use crate::persistence::run_state::StatePatch;
use crate::persistence::{
    EventVocabulary, EventVocabularySpec, Persistence, RetryRecordTarget, RetryTruncationPlan,
};

const TENANT: &str = "retry-records";

fn vocabulary() -> EventVocabulary {
    EventVocabulary::new(EventVocabularySpec {
        start_subtype: "step_debug_start",
        end_subtype: "step_debug_end",
        correlation_key: "step_id",
        kind_key: "step_type",
        label_key: "step_name",
        inputs_key: "inputs",
        outputs_key: "outputs",
        error_key: "error",
        error_flag_key: "_error",
        launched_at_key: "launched_at_ms",
        settled_at_key: "settled_at_ms",
    })
    .expect("a vocabulary")
}

/// The state write of step `note` on pass `pass` of loop `rows`.
fn state_key(pass: &str) -> String {
    format!("rows~{pass}.note_s")
}

/// The wait of step `ask` on pass `pass` of loop `rows`: its record, and the
/// signal id of its input request.
fn signal_id(pass: &str) -> String {
    format!("rows~{pass}.ask_w")
}

async fn checkpoints(p: &dyn Persistence, id: &str) -> Vec<String> {
    let mut ids: Vec<String> = p
        .list_checkpoints(id, None, 100, 0, None, None)
        .await
        .unwrap()
        .into_iter()
        .map(|checkpoint| checkpoint.checkpoint_id)
        .collect();
    ids.sort();
    ids
}

/// The step's result and every record under its frame path are cleared,
/// with the state write and the input request each pass made; a key that
/// only starts as the frame path does, and what an earlier step recorded,
/// stay.
pub async fn clears_by_prefix_and_what_each_pass_recorded(p: &dyn Persistence) {
    let id = format!("retry-records-{}", uuid::Uuid::new_v4());
    p.register_instance(&id, TENANT).await.unwrap();
    p.update_instance_status(&id, InstanceStatus::Running, None)
        .await
        .unwrap();

    // An earlier step, a loop with two passes, and keys that only look like
    // the loop's. The state writes and the wait are written last: a step's
    // result deletes its other records, and these are kept.
    for checkpoint in [
        "first",
        "first_e0",
        "rows~0.note",
        "rows~0.note_e1",
        "rows~1.note",
        "rows~1.note_e1",
        "rows~1.ask_w",
        "rows_d",
        "rows-2",
        "rows-2~0.note_e1",
        "rowsy_e3",
        "_e4",
        "first_s",
        "rows~0.note_s",
        "rows~1.note_s",
    ] {
        p.save_checkpoint(&id, checkpoint, b"v1").await.unwrap();
    }

    let state = p.run_state().expect("a durable backend provides run state");
    let patch = |value: Value| StatePatch::from_object(value.as_object().unwrap());
    // The earlier step's write, and one for each pass of the loop's.
    state
        .apply_state(
            TENANT,
            &id,
            &state_operation_id_hash("first_s"),
            &patch(json!({"first": true})),
        )
        .await
        .unwrap();
    for pass in ["0", "1"] {
        state
            .apply_state(
                TENANT,
                &id,
                &state_operation_id_hash(&state_key(pass)),
                &patch(json!({ format!("pass{pass}"): true })),
            )
            .await
            .unwrap();
    }

    let inputs = p.input_requests().expect("managed inputs required");
    let owner = InputAuthority::Root {
        tenant_id: TENANT.into(),
        instance_id: id.clone(),
    };
    let request = |signal_id: String| InputRequestSpec {
        signal_id,
        response_schema: None,
        metadata: json!({"step_id": "ask"}),
        deadline: None,
        on_timeout: Default::default(),
    };
    // The loop's wait on its second pass, and a wait of the earlier step.
    let asked = request(signal_id("1"));
    let kept = request("first_w".to_string());
    let asked = inputs.register_input(&owner, &asked).await.unwrap();
    let kept = inputs.register_input(&owner, &kept).await.unwrap();

    p.update_instance_status(&id, InstanceStatus::Failed, None)
        .await
        .unwrap();

    // Even if capture pairs (`_c`, `outer_c`) exist at retry time, retrying
    // any step must clear every capture pair so the retried run cannot jump
    // past the retried step.
    for capture in ["_c", "outer_c", "rows~0_c"] {
        p.save_checkpoint(&id, capture, b"stale-pair")
            .await
            .unwrap();
    }

    let plan = RetryTruncationPlan {
        from_step: 2,
        target_step_ids: Vec::new(),
        target_step_scopes: Vec::new(),
        state_operation_ids: Vec::new(),
        record_targets: vec![RetryRecordTarget::new("rows")],
        retried_at: Utc::now(),
    };
    p.prepare_retry_from_step(TENANT, &id, &plan, &vocabulary())
        .await
        .unwrap();

    assert_eq!(
        checkpoints(p, &id).await,
        [
            "_e4",
            "first",
            "first_e0",
            "first_s",
            "rows-2",
            "rows-2~0.note_e1",
            "rowsy_e3"
        ]
    );
    // The loop's two writes are gone, and the state is what is left.
    let record = state.get_state(TENANT, &id).await.unwrap().unwrap();
    assert_eq!(Value::Object(record.state), json!({"first": true}));
    // The loop's request is gone: asked again, it is a new one. The earlier
    // step's is as it was.
    assert!(
        inputs
            .get_input(TENANT, &id, &asked.request_id)
            .await
            .is_err()
    );
    assert_eq!(
        inputs
            .get_input(TENANT, &id, &kept.request_id)
            .await
            .unwrap()
            .spec
            .signal_id,
        kept.spec.signal_id
    );
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// Every case.
pub async fn run_all(p: &dyn Persistence) {
    clears_by_prefix_and_what_each_pass_recorded(p).await;
}
