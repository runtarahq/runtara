// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Result checkpoints: the first committed bytes for a key win.
use crate::ops_common::error::wrap_checkpoint_save;
use runtara_core::error::CoreError;
use runtara_core::persistence::CheckpointWrite;
use runtara_core::persistence::checkpoint_scope;
#[cfg(all(test, feature = "db-integration-tests"))]
use runtara_core::persistence::checkpoint_scope::ScopeClosure;
use sqlx::PgConnection;
use std::sync::LazyLock;

/// Record a checkpoint inside the caller's transaction.
///
/// - For branch capture pairs (`Kind::Capture`: `_c`, `x_c`, `each~i_c`),
///   latest-write-wins: upserts `state`, `scope`, and `created_at` in place
///   without overwriting `instances.checkpoint_id`.
/// - For all other checkpoints, first-write-wins: inserts unless the key
///   exists, and points the instance at it. A losing writer, including one
///   that raced past its own read, gets the winner's bytes and writes nothing.
///   When this call stores a composite step's result, the rows inside the step
///   are deleted in the same transaction (see [`point_and_collapse`]).
pub(crate) async fn record(
    db: &mut PgConnection,
    instance_id: &str,
    checkpoint_id: &str,
    state: &[u8],
) -> Result<CheckpointWrite, CoreError> {
    if checkpoint_scope::is_capture_checkpoint(checkpoint_id) {
        let upserted = sqlx::query(
            "INSERT INTO checkpoints (instance_id, checkpoint_id, state, scope, created_at) \
             SELECT $1, $2, $3, $4, NOW() FROM instances WHERE instance_id = $1 \
             ON CONFLICT (instance_id, checkpoint_id) DO UPDATE \
             SET state = EXCLUDED.state, scope = EXCLUDED.scope, created_at = NOW()",
        )
        .bind(instance_id)
        .bind(checkpoint_id)
        .bind(state)
        .bind(checkpoint_scope::scope(checkpoint_id))
        .execute(&mut *db)
        .await
        .map_err(|e| wrap_checkpoint_save(e, instance_id))?
        .rows_affected();
        if upserted == 0 {
            return Err(CoreError::InstanceNotFound {
                instance_id: instance_id.to_string(),
            });
        }
        return Ok(CheckpointWrite::Recorded);
    }
    let inserted = sqlx::query(
        "INSERT INTO checkpoints (instance_id, checkpoint_id, state, scope, created_at) \
         VALUES ($1, $2, $3, $4, NOW()) ON CONFLICT (instance_id, checkpoint_id) DO NOTHING",
    )
    .bind(instance_id)
    .bind(checkpoint_id)
    .bind(state)
    .bind(checkpoint_scope::scope(checkpoint_id))
    .execute(&mut *db)
    .await
    .map_err(|e| wrap_checkpoint_save(e, instance_id))?
    .rows_affected();
    if inserted == 0 {
        let existing: Vec<u8> = sqlx::query_scalar(
            "SELECT state FROM checkpoints WHERE instance_id = $1 AND checkpoint_id = $2",
        )
        .bind(instance_id)
        .bind(checkpoint_id)
        .fetch_one(&mut *db)
        .await
        .map_err(|e| wrap_checkpoint_save(e, instance_id))?;
        return Ok(CheckpointWrite::Existing(existing));
    }
    let moved = point_and_collapse(db, instance_id, checkpoint_id)
        .await
        .map_err(|e| wrap_checkpoint_save(e, instance_id))?;
    if moved == 0 {
        return Err(CoreError::InstanceNotFound {
            instance_id: instance_id.to_string(),
        });
    }
    Ok(CheckpointWrite::Recorded)
}

/// The deletes of a closure, as `WITH` items over instance `$1`, keeping the
/// recorded result `$2`: the step's own rows by exact scope (`$3`, its frame
/// path), and the rows inside it as two byte ranges of scope, every frame
/// inside (`$4` to `$5`, `X.`) and every pass (`$6` to `$7`, `X~`). Rows with
/// no scope never match.
///
/// When the inner rows are the child namespace of step `$8`, they go only if
/// the run knows its shared child steps and `$8` is not one of them (see
/// [`checkpoint_scope::SharedChildSteps`]). That test reads one instance row
/// and no checkpoint column, so it is checked once, not per row.
///
/// One delete for each range, not one with an `OR`: each is then an
/// `(instance_id, scope)` range on the `scope` index whatever the planner
/// knows. Under an `OR`, a generic plan can bound the index by `instance_id`
/// alone and filter every row of the instance, as it did on a table without
/// statistics; that cost would repeat on every step's result.
const COLLAPSE: &str = "owned AS (DELETE FROM checkpoints \
     WHERE instance_id = $1 AND checkpoint_id <> $2 AND scope = $3 RETURNING 1), \
     frames AS (DELETE FROM checkpoints \
     WHERE instance_id = $1 AND checkpoint_id <> $2 AND scope >= $4 AND scope < $5 \
       AND ($8::text IS NULL OR EXISTS (SELECT 1 FROM instances \
         WHERE instance_id = $1 AND shared_child_steps IS NOT NULL \
           AND NOT ($8 = ANY (shared_child_steps)))) \
     RETURNING 1), \
     passes AS (DELETE FROM checkpoints \
     WHERE instance_id = $1 AND checkpoint_id <> $2 AND scope >= $6 AND scope < $7 \
       AND ($8::text IS NULL OR EXISTS (SELECT 1 FROM instances \
         WHERE instance_id = $1 AND shared_child_steps IS NOT NULL \
           AND NOT ($8 = ANY (shared_child_steps)))) \
     RETURNING 1)";

/// Point the instance at the result just stored, inside the caller's
/// transaction. When the key is a step's result, which has a closure (see
/// [`checkpoint_scope::closure`]), the same statement deletes the rows that
/// recording it makes obsolete, so the result and the deletion commit
/// together in one round trip: every step's result has a closure, and most
/// delete nothing. Returns how many instance rows moved.
pub(crate) async fn point_and_collapse(
    db: &mut PgConnection,
    instance_id: &str,
    checkpoint_id: &str,
) -> Result<u64, sqlx::Error> {
    static COLLAPSE_AND_POINT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "WITH {COLLAPSE} \
             UPDATE instances SET checkpoint_id = $2 WHERE instance_id = $1"
        )
    });
    let Some(closure) = checkpoint_scope::closure(checkpoint_id) else {
        let moved = sqlx::query("UPDATE instances SET checkpoint_id = $2 WHERE instance_id = $1")
            .bind(instance_id)
            .bind(checkpoint_id)
            .execute(&mut *db)
            .await?
            .rows_affected();
        return Ok(moved);
    };
    let [(frames, frames_end), (passes, passes_end)] = closure.inner_bounds();
    let moved = sqlx::query(&COLLAPSE_AND_POINT)
        .bind(instance_id)
        .bind(checkpoint_id)
        .bind(&closure.owned)
        .bind(frames)
        .bind(&frames_end)
        .bind(passes)
        .bind(&passes_end)
        .bind(&closure.child_step)
        .execute(&mut *db)
        .await?
        .rows_affected();
    Ok(moved)
}

/// SQL `LIKE` filter matching every `Kind::Capture` durability key (`_c`,
/// `x_c`, `each~i_c`). Step IDs never contain `_`, and `Kind::Capture` is the
/// only record kind whose suffix is `_c` with no digits.
pub(crate) const CAPTURE_LIKE_PATTERN: &str = "%!_c";
pub(crate) const CAPTURE_LIKE_ESCAPE: &str = "!";

/// Delete all `Kind::Capture` checkpoints for `instance_ids` inside the
/// caller's transaction (used when instances reach a terminal status).
pub(crate) async fn delete_captures(
    db: &mut PgConnection,
    instance_ids: &[String],
) -> Result<(), sqlx::Error> {
    if instance_ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM checkpoints \
         WHERE instance_id = ANY($1) \
           AND checkpoint_id LIKE $2 ESCAPE $3",
    )
    .bind(instance_ids)
    .bind(CAPTURE_LIKE_PATTERN)
    .bind(CAPTURE_LIKE_ESCAPE)
    .execute(&mut *db)
    .await?;
    Ok(())
}

/// Delete the instance's rows that `closure` covers, keeping `checkpoint_id`
/// itself and any child namespace the run may share: the collapse
/// [`point_and_collapse`] runs, on its own. Returns how many rows it deleted.
#[cfg(all(test, feature = "db-integration-tests"))]
pub(crate) async fn collapse(
    db: &mut PgConnection,
    instance_id: &str,
    checkpoint_id: &str,
    closure: &ScopeClosure,
) -> Result<u64, sqlx::Error> {
    let [(frames, frames_end), (passes, passes_end)] = closure.inner_bounds();
    let deleted: i64 = sqlx::query_scalar(&format!(
        "WITH {COLLAPSE} SELECT (SELECT count(*) FROM owned) + (SELECT count(*) FROM frames) \
         + (SELECT count(*) FROM passes)"
    ))
    .bind(instance_id)
    .bind(checkpoint_id)
    .bind(&closure.owned)
    .bind(frames)
    .bind(&frames_end)
    .bind(passes)
    .bind(&passes_end)
    .bind(&closure.child_step)
    .fetch_one(&mut *db)
    .await?;
    Ok(deleted as u64)
}
