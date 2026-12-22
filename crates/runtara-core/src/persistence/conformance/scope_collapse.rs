//! Scope collapse cases shared by every durable backend: recording a step's
//! result deletes the rows its closure names, in the same transaction. A row's
//! scope is its durability key's frame path; a step's result deletes its own
//! records (`X_…`) and everything inside it (`X.…`, `X~…`), and nothing that
//! only starts as it does (`checkpoint_scope`).
use crate::domain::InstanceStatus;
use crate::persistence::checkpoint_scope::SharedChildSteps;
use crate::persistence::{CheckpointWrite, Persistence};
use std::collections::BTreeSet;

const TENANT: &str = "scope-collapse";

/// A running instance whose steps share no child namespace.
async fn running(p: &dyn Persistence, name: &str) -> String {
    running_with(p, name, Some(SharedChildSteps::known::<&str>([]))).await
}

/// A running instance that records `shared`, or nothing (unknown) for `None`.
async fn running_with(p: &dyn Persistence, name: &str, shared: Option<SharedChildSteps>) -> String {
    let id = format!("scope-collapse-{name}-{}", uuid::Uuid::new_v4());
    p.register_instance(&id, TENANT).await.unwrap();
    p.update_instance_status(&id, InstanceStatus::Running, None)
        .await
        .unwrap();
    if let Some(shared) = shared {
        p.set_shared_child_steps(&id, &shared).await.unwrap();
    }
    id
}

/// A durability key that has a scope. A fixture the grammar does not read
/// would have none and make every case pass vacuously, so it fails here.
fn key(text: &str) -> String {
    assert!(
        crate::persistence::checkpoint_scope::scope(text).is_some(),
        "fixture key has no scope: {text}"
    );
    text.to_string()
}

fn keys(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| key(text)).collect()
}

async fn save_all(p: &dyn Persistence, id: &str, keys: &[String]) {
    for key in keys {
        p.save_checkpoint(id, key, b"x").await.unwrap();
    }
}

async fn stored(p: &dyn Persistence, id: &str) -> BTreeSet<String> {
    p.list_checkpoints(id, None, 1000, 0, None, None)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.checkpoint_id)
        .collect()
}

fn set<'a>(keys: impl IntoIterator<Item = &'a String>) -> BTreeSet<String> {
    keys.into_iter().cloned().collect()
}

/// Recording a loop's result deletes every pass, the steps and effects inside
/// them, a child run in place inside one, and the loop's own records (an
/// attempt, a retry sleep, a retry record, a deadline row, an effect of its
/// own). Everything else stays: the result itself, the rows around the loop,
/// a sibling whose ID starts as the loop's does, a step of the loop's ID
/// inside another loop, records kept when their step is done (a wait, a
/// state write), a record outside every step, a text that is no key, and
/// another instance's rows. Progress keeps rising.
pub async fn recording_a_loop_result_collapses_its_passes(p: &dyn Persistence) {
    let id = running(p, "loop").await;
    let other = running(p, "loop-other").await;
    let result = key("items");
    let inside: Vec<String> = (0..12)
        .map(|i| key(&format!("items~{i}.each")))
        .chain(keys(&[
            "items~3.each_e4",
            "items~3_e1",
            "items~0_c",
            "items_c",
            "items~4.embed",
            "items~4.embed.embed-c1",
            "items~4.embed.embed-c1_e2",
            "items_a1",
            "items_z2",
            "items_r1",
            "items_d",
            "items_e0",
        ]))
        .collect();
    let mut outside = keys(&[
        "before",
        "items-2",
        "items-2~0.each",
        "items-2_d",
        "itemsx~0.each",
        "other~0.items",
        "other~0.items~1.each",
    ]);
    outside.extend(
        [
            "items_w",
            "items~1.each_w",
            "items~1.each_s",
            "_e3",
            "_c",
            "not a key",
        ]
        .map(String::from),
    );
    save_all(p, &id, &inside).await;
    save_all(p, &id, &outside).await;
    save_all(p, &other, &inside).await;
    let progress = p.checkpoint_progress(&id).await.unwrap();

    assert_eq!(
        p.record_checkpoint(&id, &result, b"all", None)
            .await
            .unwrap(),
        CheckpointWrite::Recorded
    );

    let mut expected = set(&outside);
    expected.insert(result.clone());
    assert_eq!(stored(p, &id).await, expected);
    assert_eq!(
        stored(p, &other).await,
        set(&inside),
        "another instance's rows are untouched"
    );
    assert!(
        p.checkpoint_progress(&id).await.unwrap() > progress,
        "recording the result raises progress although rows were deleted"
    );
    p.delete_instances_batch(&[id, other]).await.unwrap();
}

/// A step's record (a failed attempt, an effect, a deadline row) closes
/// nothing: recording it keeps the rows a retry will reuse.
pub async fn a_record_of_a_step_collapses_nothing(p: &dyn Persistence) {
    let id = running(p, "attempt").await;
    let items = keys(&["items~0.each", "items~1.each", "items_e2"]);
    save_all(p, &id, &items).await;

    for record in ["items_a1", "items_d", "items_e3"] {
        p.record_checkpoint(&id, record, b"error", None)
            .await
            .unwrap();
    }

    let mut expected = set(&items);
    expected.extend(["items_a1", "items_d", "items_e3"].map(String::from));
    assert_eq!(stored(p, &id).await, expected);
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// A loop inside another loop's pass collapses into its own result first,
/// and only that pass's; the outer result then takes the rest, the inner
/// result included.
pub async fn nested_loops_collapse_level_by_level(p: &dyn Persistence) {
    let id = running(p, "nested").await;
    let outer_items = keys(&["outer~0.x", "outer~1.x", "outer~2.x"]);
    let inner_items: Vec<String> = (0..4)
        .map(|j| key(&format!("outer~1.inner~{j}.y")))
        .collect();
    let other_pass = keys(&["outer~2.inner~0.y", "outer~2.inner_d"]);
    let inner_result = key("outer~1.inner");
    let outer_result = key("outer");
    save_all(p, &id, &outer_items).await;
    save_all(p, &id, &inner_items).await;
    save_all(p, &id, &other_pass).await;
    save_all(p, &id, &keys(&["outer~1.inner_d"])).await;

    p.record_checkpoint(&id, &inner_result, b"inner", None)
        .await
        .unwrap();
    let mut expected = set(&outer_items);
    expected.extend(other_pass.iter().cloned());
    expected.insert(inner_result);
    assert_eq!(
        stored(p, &id).await,
        expected,
        "only the inner loop's passes in that pass of the outer are gone"
    );

    p.record_checkpoint(&id, &outer_result, b"outer", None)
        .await
        .unwrap();
    assert_eq!(stored(p, &id).await, set([&outer_result]));
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// Only the call that stores the result collapses: one that finds it stored
/// writes nothing and deletes nothing.
pub async fn a_result_found_stored_collapses_nothing(p: &dyn Persistence) {
    let id = running(p, "existing").await;
    let result = key("items");
    p.record_checkpoint(&id, &result, b"first", None)
        .await
        .unwrap();
    let late = key("items~0.each");
    p.save_checkpoint(&id, &late, b"x").await.unwrap();

    assert_eq!(
        p.record_checkpoint(&id, &result, b"second", None)
            .await
            .unwrap(),
        CheckpointWrite::Existing(b"first".to_vec())
    );
    assert_eq!(stored(p, &id).await, set([&result, &late]));
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// Recording the result of a step that runs a child workflow in place
/// deletes the child's rows (its steps are frames inside the step's), a
/// nested child's and a loop's inside it included, and the step's own
/// records. The rows around it, a sibling's child, and the same step inside
/// a loop's pass stay.
pub async fn recording_a_child_run_s_result_collapses_its_child(p: &dyn Persistence) {
    let id = running(p, "embed").await;
    let other = running(p, "embed-other").await;
    let result = key("embed");
    let inside = keys(&[
        "embed.embed-c1",
        "embed.embed-c1_e0",
        "embed.embed-items",
        "embed.embed-items~2.embed-each",
        "embed.embed-inner.embed-inner-deep",
        "embed_a1",
        "embed_r1",
        "embed_d",
    ]);
    let outside = keys(&[
        "before",
        "embed-2.embed-2-c1",
        "s~0.embed",
        "s~0.embed.embed-c1",
        "embed-2_d",
    ]);
    save_all(p, &id, &inside).await;
    save_all(p, &id, &outside).await;
    save_all(p, &other, &inside).await;

    assert_eq!(
        p.record_checkpoint(&id, &result, b"child output", None)
            .await
            .unwrap(),
        CheckpointWrite::Recorded
    );

    let mut expected = set(&outside);
    expected.insert(result);
    assert_eq!(stored(p, &id).await, expected);
    assert_eq!(
        stored(p, &other).await,
        set(&inside),
        "another instance's rows are untouched"
    );
    p.delete_instances_batch(&[id, other]).await.unwrap();
}

/// A retried call keeps each attempt on a pass of its step: the step's
/// result deletes every attempt's effects and delays.
pub async fn a_retried_call_s_result_collapses_its_attempts(p: &dyn Persistence) {
    let id = running(p, "retried").await;
    let result = key("fetch");
    let inside = keys(&[
        "fetch~0_e1",
        "fetch~0_e2",
        "fetch~0_l",
        "fetch~1_e1",
        "fetch~0_d",
    ]);
    let outside = keys(&["fetch-2~0_e1", "next"]);
    save_all(p, &id, &inside).await;
    save_all(p, &id, &outside).await;

    p.record_checkpoint(&id, &result, b"{}", None)
        .await
        .unwrap();

    let mut expected = set(&outside);
    expected.insert(result);
    assert_eq!(stored(p, &id).await, expected);
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// A run that does not know which steps share a child namespace collapses
/// all the same: a durability key names each step by an ID no other step of
/// the run has, so no closure names a shared namespace.
pub async fn an_unknown_run_collapses_all_the_same(p: &dyn Persistence) {
    let id = running_with(p, "unknown", None).await;
    let result = key("e");
    let inside = keys(&["e.e-c1", "e_a1"]);
    save_all(p, &id, &inside).await;

    p.record_checkpoint(&id, &result, b"done", None)
        .await
        .unwrap();

    assert_eq!(stored(p, &id).await, set([&result]));
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// The records a retry from a step finds the run's other records by are kept
/// when every step around them is done: a wait's and a state write's, at any
/// depth.
pub async fn kept_records_outlive_every_step_around_them(p: &dyn Persistence) {
    let id = running(p, "kept").await;
    let kept: Vec<String> = [
        "rows~0.ask_w",
        "rows~0.while-1~3.note_s",
        "rows~1.priced~0_s",
        "rows_w",
    ]
    .map(String::from)
    .to_vec();
    save_all(p, &id, &kept).await;
    save_all(p, &id, &keys(&["rows~0.ask", "rows~0.while-1"])).await;

    for result in ["rows~0.while-1", "rows"] {
        p.record_checkpoint(&id, result, b"done", None)
            .await
            .unwrap();
    }

    let mut expected = set(&kept);
    expected.insert("rows".to_string());
    assert_eq!(stored(p, &id).await, expected);
    p.delete_instances_batch(&[id]).await.unwrap();
}

/// Every case in this module.
pub async fn run_all(p: &dyn Persistence) {
    recording_a_loop_result_collapses_its_passes(p).await;
    a_record_of_a_step_collapses_nothing(p).await;
    nested_loops_collapse_level_by_level(p).await;
    a_result_found_stored_collapses_nothing(p).await;
    recording_a_child_run_s_result_collapses_its_child(p).await;
    a_retried_call_s_result_collapses_its_attempts(p).await;
    an_unknown_run_collapses_all_the_same(p).await;
    kept_records_outlive_every_step_around_them(p).await;
}
