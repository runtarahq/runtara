//! A retry from a step that clears records kept under keys of the run's own
//! ([`RetryRecordTarget`]): what a workflow compiled to a module records
//! under, shared by every backend that prepares a retry.
use chrono::Utc;
use serde_json::{Value, json};

use crate::domain::InstanceStatus;
use crate::persistence::checkpoint_scope::state_operation_id_hash;
use crate::persistence::inputs::{InputAuthority, InputRequestSpec};
use crate::persistence::run_state::StatePatch;
use crate::persistence::{
    EventVocabulary, EventVocabularySpec, Persistence, RETRY_RECORD_PASS, RetryRecordTarget,
    RetryTruncationPlan,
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

fn state_key(pass: &str) -> String {
    format!(r#"runtara:v2:["state","",[],[{pass}],[[],"note"]]"#)
}

fn signal_id(pass: &str) -> String {
    format!(r#"runtara:v2:["wait","",[],[{pass}],[[],"ask","run"]]"#)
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

/// The checkpoints under a target's prefix are cleared, pass by pass, with
/// the state write and the input request each pass made; a checkpoint whose
/// id only starts as a prefix does, and what an earlier step recorded, stay.
pub async fn clears_by_prefix_and_what_each_pass_recorded(p: &dyn Persistence) {
    let id = format!("retry-records-{}", uuid::Uuid::new_v4());
    p.register_instance(&id, TENANT).await.unwrap();
    p.update_instance_status(&id, InstanceStatus::Running, None)
        .await
        .unwrap();

    // An earlier step (group 0, site 0), a loop's step with two passes
    // (group 1, sites 1 and 2), and ids that only look like theirs.
    for checkpoint in [
        "g/0",
        "e/0",
        "g/1/0",
        "e/1/0",
        "g/1/1",
        "e/1/1",
        "lisp/wait/2/1",
        "g/10",
        "e/10/0",
        "e/1x",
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
            &state_operation_id_hash(r#"runtara:v2:["state","",[],[],[[],"first"]]"#),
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
    let kept = request(r#"runtara:v2:["wait","",[],[],[[],"before","run"]]"#.to_string());
    let asked = inputs.register_input(&owner, &asked).await.unwrap();
    let kept = inputs.register_input(&owner, &kept).await.unwrap();

    p.update_instance_status(&id, InstanceStatus::Failed, None)
        .await
        .unwrap();

    let plan = RetryTruncationPlan {
        from_step: 2,
        target_step_ids: Vec::new(),
        target_step_scopes: Vec::new(),
        state_operation_ids: Vec::new(),
        record_targets: vec![
            RetryRecordTarget {
                checkpoint_prefix: "g/1".into(),
                ..Default::default()
            },
            RetryRecordTarget {
                checkpoint_prefix: "e/1".into(),
                state_key: Some(state_key(RETRY_RECORD_PASS)),
                ..Default::default()
            },
            RetryRecordTarget {
                checkpoint_prefix: "lisp/wait/2".into(),
                signal_id: Some(signal_id(RETRY_RECORD_PASS)),
                ..Default::default()
            },
        ],
        retried_at: Utc::now(),
    };
    p.prepare_retry_from_step(TENANT, &id, &plan, &vocabulary())
        .await
        .unwrap();

    assert_eq!(
        checkpoints(p, &id).await,
        ["e/0", "e/10/0", "e/1x", "g/0", "g/10"]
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
