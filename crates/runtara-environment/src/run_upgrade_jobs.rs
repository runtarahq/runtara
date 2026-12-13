// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Moving a workflow's parked runs onto a newer version in the background
//! (a bulk upgrade).
//!
//! A job names a workflow and the image of the version its runs move onto,
//! with what the version's header says a run does at a step that needs a
//! decision (`:on-upgrade`, [`runtara_dsl::OnUpgrade`]). The engine works
//! through it a few runs at a time ([`RunUpgradeJobs::work`]), in run id
//! order after its cursor, each run checked and moved on its own
//! ([`RunUpgrades::upgrade_one`]): a run that cannot be moved, or needs a
//! decision the header does not make, stays on its version, and the job
//! says why. Runs woken to run a step are spread out
//! ([`WAKE_PACE`]), so a large workflow does not wake all at once.
//!
//! A job is its tenant's: it is read and worked in the tenant's scope, and
//! one job at a time works on a workflow's runs.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use runtara_dsl::OnUpgrade;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::run_upgrade::{
    ApplyRequest, CheckRequest, RunUpgrades, UpgradeCheck, UpgradeDecision, Verdict,
};

/// How many runs one pass of a job works on.
pub const BATCH: i64 = 20;
/// How far apart the wakes of the runs a job wakes to run a step are.
pub const WAKE_PACE: Duration = Duration::from_millis(250);
/// How many decisions one run is checked again for.
const MAX_DECISIONS: usize = 16;
/// How many runs a job's view lists.
const LISTED_RUNS: i64 = 200;

/// A bulk upgrade.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradeJob {
    /// The job.
    pub id: Uuid,
    /// The workflow whose runs move.
    pub workflow_id: String,
    /// The version they move onto.
    pub to_version: i32,
    /// Its image.
    pub to_image_id: String,
    /// What a run does at a step that needs a decision; `None`: it stays.
    pub on_upgrade: Option<OnUpgrade>,
    /// `pending`, `running`, `done` or `cancelled`.
    pub state: String,
    /// Runs checked.
    pub checked: i32,
    /// Runs moved.
    pub moved: i32,
    /// Runs that stay on their version.
    pub stayed: i32,
    /// Runs moved and woken to run a step.
    pub woken: i32,
    /// Who asked for it.
    pub asked_by: Option<String>,
    /// When it was asked for.
    pub created_at: DateTime<Utc>,
    /// When it was done.
    pub finished_at: Option<DateTime<Utc>>,
}

/// What a job did with one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradeJobRun {
    /// The run.
    pub instance_id: String,
    /// Its last check's verdict.
    pub verdict: Verdict,
    /// Whether it was moved.
    pub moved: bool,
    /// Why it stays, or what to know of its move.
    pub reasons: Vec<String>,
}

/// A job with the runs it worked on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradeJobView {
    /// The job.
    #[serde(flatten)]
    pub job: UpgradeJob,
    /// What it did with each run, the latest first (at most 200).
    pub runs: Vec<UpgradeJobRun>,
}

/// What one run's upgrade did.
#[derive(Clone, Debug, PartialEq)]
pub struct UpgradedRun {
    /// The last check.
    pub check: UpgradeCheck,
    /// Whether it was moved.
    pub moved: bool,
    /// Whether it was woken to run a step.
    pub woken: bool,
}

/// The decision `on_upgrade` makes for a step a check named, if it makes one.
fn decided(
    on_upgrade: Option<OnUpgrade>,
    choices: &[String],
    paused: bool,
) -> Option<UpgradeDecision> {
    match on_upgrade? {
        OnUpgrade::Skip if choices.iter().any(|choice| choice == "skip") => {
            Some(UpgradeDecision::Skip)
        }
        OnUpgrade::Run if !paused && choices.iter().any(|choice| choice == "run") => {
            Some(UpgradeDecision::Run)
        }
        _ => None,
    }
}

/// One run to upgrade as a header says.
#[derive(Clone, Debug)]
pub struct UpgradeOne<'a> {
    /// Whose run it is.
    pub tenant_id: &'a str,
    /// The run.
    pub instance_id: &'a str,
    /// The image to move it onto.
    pub target_image_id: &'a str,
    /// What the target's header decides at a step that needs a decision.
    pub on_upgrade: Option<OnUpgrade>,
    /// Who asked for it.
    pub asked_by: Option<String>,
    /// How long after the move a run woken to run a step wakes.
    pub wake_delay: Duration,
}

impl RunUpgrades {
    /// Check a run against its target and move it where the check allows,
    /// making the decisions its target's header makes.
    pub async fn upgrade_one(
        &self,
        run: UpgradeOne<'_>,
        side_effects: &BTreeMap<String, bool>,
    ) -> Result<UpgradedRun> {
        let UpgradeOne {
            tenant_id,
            instance_id,
            target_image_id,
            on_upgrade,
            asked_by,
            wake_delay,
        } = run;
        let mut decisions = BTreeMap::new();
        let check = loop {
            let check = self
                .check(CheckRequest {
                    tenant_id: tenant_id.to_owned(),
                    instance_id: instance_id.to_owned(),
                    target_image_id: target_image_id.to_owned(),
                    side_effects: side_effects.clone(),
                    decisions: decisions.clone(),
                })
                .await?;
            if check.verdict != Verdict::Decision || decisions.len() >= MAX_DECISIONS {
                break check;
            }
            let Some(needed) = check.decisions.first() else {
                break check;
            };
            match decided(on_upgrade, &needed.choices, check.paused) {
                Some(decision) => {
                    decisions.insert(needed.key.clone(), decision);
                }
                None => break check,
            }
        };
        if !check.verdict.allows_move() {
            return Ok(UpgradedRun {
                check,
                moved: false,
                woken: false,
            });
        }
        let applied = self
            .apply(ApplyRequest {
                tenant_id: tenant_id.to_owned(),
                instance_id: instance_id.to_owned(),
                target_image_id: target_image_id.to_owned(),
                fingerprint: check.fingerprint.clone(),
                decisions,
                asked_by,
                wake_delay,
            })
            .await?;
        Ok(UpgradedRun {
            check,
            moved: true,
            woken: applied.woken,
        })
    }
}

/// The bulk upgrades of the runtime database.
#[derive(Clone)]
pub struct RunUpgradeJobs {
    pool: PgPool,
    upgrades: RunUpgrades,
}

fn job_of(row: &sqlx::postgres::PgRow) -> UpgradeJob {
    UpgradeJob {
        id: row.get("id"),
        workflow_id: row.get("workflow_id"),
        to_version: row.get("to_version"),
        to_image_id: row.get("to_image_id"),
        on_upgrade: row
            .get::<Option<String>, _>("on_upgrade")
            .and_then(|text| OnUpgrade::parse(&text)),
        state: row.get("state"),
        checked: row.get("checked"),
        moved: row.get("moved"),
        stayed: row.get("stayed"),
        woken: row.get("woken"),
        asked_by: row.get("asked_by"),
        created_at: row.get("created_at"),
        finished_at: row.get("finished_at"),
    }
}

const JOB_COLUMNS: &str = "id, workflow_id, to_version, to_image_id, on_upgrade, state, \
     checked, moved, stayed, woken, asked_by, created_at, finished_at";

impl RunUpgradeJobs {
    /// Jobs over the runtime database, whose runs `upgrades` checks and
    /// moves.
    pub fn new(pool: PgPool, upgrades: RunUpgrades) -> Self {
        Self { pool, upgrades }
    }

    /// Ask for `workflow_id`'s parked runs to move onto `to_image_id`
    /// (version `to_version`). Refused while another job works on the
    /// workflow's runs, and for a header that pins them.
    pub async fn start(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        to_version: i32,
        to_image_id: &str,
        on_upgrade: Option<OnUpgrade>,
        asked_by: Option<String>,
    ) -> Result<UpgradeJob> {
        if on_upgrade == Some(OnUpgrade::Pin) {
            return Err(Error::InvalidRequest(format!(
                "version {to_version} of '{workflow_id}' pins its runs (`:on-upgrade :pin`)"
            )));
        }
        let image: Option<(String, String)> =
            sqlx::query_as("SELECT tenant_id, name FROM images WHERE image_id = $1")
                .bind(to_image_id)
                .fetch_optional(&self.pool)
                .await?;
        match image {
            Some((tenant, name))
                if tenant == tenant_id && name.split(':').next() == Some(workflow_id) => {}
            _ => {
                return Err(Error::InvalidRequest(format!(
                    "`{to_image_id}` is no image of '{workflow_id}'"
                )));
            }
        }
        let row = sqlx::query(&format!(
            "INSERT INTO upgrade_jobs (tenant_id, workflow_id, to_version, to_image_id, \
                 on_upgrade, asked_by) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING {JOB_COLUMNS}"
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(to_version)
        .bind(to_image_id)
        .bind(on_upgrade.map(OnUpgrade::as_str))
        .bind(&asked_by)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| match &error {
            sqlx::Error::Database(db) if db.constraint() == Some("upgrade_jobs_one_active") => {
                Error::Conflict(format!(
                    "the runs of '{workflow_id}' are being moved by another job"
                ))
            }
            _ => Error::Database(error),
        })?;
        Ok(job_of(&row))
    }

    /// A job, with the runs it worked on.
    pub async fn get(&self, tenant_id: &str, id: Uuid) -> Result<Option<UpgradeJobView>> {
        let Some(row) = sqlx::query(&format!(
            "SELECT {JOB_COLUMNS} FROM upgrade_jobs WHERE id = $1 AND tenant_id = $2"
        ))
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let runs = sqlx::query(
            "SELECT instance_id, verdict, moved, reasons::text AS reasons FROM upgrade_job_runs \
             WHERE job_id = $1 ORDER BY created_at DESC, instance_id LIMIT $2",
        )
        .bind(id)
        .bind(LISTED_RUNS)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|row| UpgradeJobRun {
            instance_id: row.get("instance_id"),
            verdict: serde_json::from_value(serde_json::Value::String(row.get("verdict")))
                .unwrap_or(Verdict::Fail),
            moved: row.get("moved"),
            reasons: serde_json::from_str(&row.get::<String, _>("reasons")).unwrap_or_default(),
        })
        .collect();
        Ok(Some(UpgradeJobView {
            job: job_of(&row),
            runs,
        }))
    }

    /// `workflow_id`'s jobs, the latest first, at most `limit` (capped at
    /// 100).
    pub async fn list(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        limit: i64,
    ) -> Result<Vec<UpgradeJob>> {
        Ok(sqlx::query(&format!(
            "SELECT {JOB_COLUMNS} FROM upgrade_jobs WHERE tenant_id = $1 AND workflow_id = $2 \
             ORDER BY created_at DESC, id LIMIT $3"
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(limit.clamp(1, 100))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(job_of)
        .collect())
    }

    /// Stop a job: the runs it moved stay moved.
    pub async fn cancel(&self, tenant_id: &str, id: Uuid) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE upgrade_jobs SET state = 'cancelled', finished_at = clock_timestamp(), \
                 updated_at = clock_timestamp() \
             WHERE id = $1 AND tenant_id = $2 AND state IN ('pending', 'running')",
        )
        .bind(id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Work one batch of `tenant_id`'s oldest active job: `false` when it
    /// has none. Each run is checked and moved on its own; a run that fails
    /// to be is recorded as staying. A job with no runs left is done.
    pub async fn work(
        &self,
        tenant_id: &str,
        side_effects: &BTreeMap<String, bool>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query(&format!(
            "SELECT {JOB_COLUMNS}, cursor FROM upgrade_jobs \
             WHERE tenant_id = $1 AND state IN ('pending', 'running') \
             ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED"
        ))
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(false);
        };
        let job = job_of(&row);
        let cursor: Option<String> = row.get("cursor");
        let runs: Vec<String> = sqlx::query_scalar(
            "SELECT i.instance_id FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images im ON im.image_id = ii.image_id \
             WHERE i.tenant_id = $1 AND split_part(im.name, ':', 1) = $2 \
               AND ii.image_id <> $3 AND i.status = 'suspended' \
               AND i.instance_id > $4 \
             ORDER BY i.instance_id LIMIT $5",
        )
        .bind(tenant_id)
        .bind(&job.workflow_id)
        .bind(&job.to_image_id)
        .bind(cursor.as_deref().unwrap_or(""))
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let mut woken = job.woken;
        let mut counts = (0, 0, 0, 0);
        for instance_id in &runs {
            let upgraded = self
                .upgrades
                .upgrade_one(
                    UpgradeOne {
                        tenant_id,
                        instance_id,
                        target_image_id: &job.to_image_id,
                        on_upgrade: job.on_upgrade,
                        asked_by: job.asked_by.clone(),
                        wake_delay: WAKE_PACE * u32::try_from(woken).unwrap_or(0),
                    },
                    side_effects,
                )
                .await;
            let (verdict, moved, reasons, was_woken) = match upgraded {
                Ok(run) => (run.check.verdict, run.moved, run.check.reasons, run.woken),
                Err(error) => (Verdict::Fail, false, vec![error.to_string()], false),
            };
            woken += i32::from(was_woken);
            counts.0 += 1;
            if moved {
                counts.1 += 1;
            } else {
                counts.2 += 1;
            }
            counts.3 += i32::from(was_woken);
            sqlx::query(
                "INSERT INTO upgrade_job_runs (job_id, tenant_id, instance_id, verdict, moved, \
                     reasons) \
                 VALUES ($1, $2, $3, $4, $5, $6::text::jsonb) \
                 ON CONFLICT (job_id, instance_id) DO UPDATE SET verdict = EXCLUDED.verdict, \
                     moved = EXCLUDED.moved, reasons = EXCLUDED.reasons",
            )
            .bind(job.id)
            .bind(tenant_id)
            .bind(instance_id)
            .bind(
                serde_json::to_value(verdict)?
                    .as_str()
                    .unwrap_or("fail")
                    .to_owned(),
            )
            .bind(moved)
            .bind(serde_json::to_string(&reasons)?)
            .execute(&mut *tx)
            .await?;
        }
        let done = runs.len() < BATCH as usize;
        sqlx::query(
            "UPDATE upgrade_jobs SET \
                 state = CASE WHEN $2 THEN 'done' ELSE 'running' END, \
                 cursor = COALESCE($3, cursor), \
                 checked = checked + $4, moved = moved + $5, stayed = stayed + $6, \
                 woken = woken + $7, updated_at = clock_timestamp(), \
                 finished_at = CASE WHEN $2 THEN clock_timestamp() END \
             WHERE id = $1",
        )
        .bind(job.id)
        .bind(done)
        .bind(runs.last())
        .bind(counts.0)
        .bind(counts.1)
        .bind(counts.2)
        .bind(counts.3)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_header_decides_only_what_a_step_allows() {
        let all = choices(&["run", "skip", "map", "stay"]);
        let read = choices(&["run", "map", "stay"]);
        assert_eq!(
            decided(Some(OnUpgrade::Skip), &all, false),
            Some(UpgradeDecision::Skip)
        );
        assert_eq!(decided(Some(OnUpgrade::Skip), &read, false), None);
        assert_eq!(
            decided(Some(OnUpgrade::Run), &read, false),
            Some(UpgradeDecision::Run)
        );
        // A paused run runs nothing on wake: it stays.
        assert_eq!(decided(Some(OnUpgrade::Run), &read, true), None);
        assert_eq!(decided(Some(OnUpgrade::Pin), &all, false), None);
        assert_eq!(decided(None, &all, false), None);
    }
}
