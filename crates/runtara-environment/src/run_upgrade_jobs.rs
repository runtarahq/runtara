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
    ApplyRequest, CheckRequest, DecisionChoice, RunUpgrades, UpgradeCheck, UpgradeDecision, Verdict,
};

/// How many runs one pass of a job works on.
pub const BATCH: i64 = 20;
/// How far apart the wakes of the runs a job wakes to run a step are.
pub const WAKE_PACE: Duration = Duration::from_millis(250);
/// How many decisions one run is checked again for.
const MAX_DECISIONS: usize = 16;
/// How many runs a job's view lists.
const LISTED_RUNS: i64 = 200;
/// How long a worker's lease on a bulk upgrade job lasts before another
/// worker may reclaim it after a crash.
const JOB_LEASE_SECS: f64 = 120.0;

/// How often a run that fails for a reason that may pass is tried before
/// the job records it as staying and goes on.
pub const MAX_RUN_ATTEMPTS: i32 = 3;

fn is_transient_upgrade_error(error: &Error) -> bool {
    matches!(
        error,
        Error::Database(_)
            | Error::Io(_)
            | Error::Runner(_)
            | Error::Core(_)
            | Error::Busy(_)
            | Error::Timeout(_)
            | Error::Other(_)
    )
}

/// Where a bulk upgrade stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum UpgradeJobState {
    /// Not started yet.
    Pending,
    /// Working through the workflow's runs.
    Running,
    /// Every run was worked on.
    Done,
    /// Stopped: the runs it moved stay moved.
    Cancelled,
}

impl UpgradeJobState {
    /// The state as the table keeps it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    /// The state the table keeps as `text`; an unknown one reads as done.
    pub fn parse(text: &str) -> Self {
        match text {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "cancelled" => Self::Cancelled,
            _ => Self::Done,
        }
    }

    /// Whether the job still works.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Running)
    }
}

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
    /// Where it stands.
    pub state: UpgradeJobState,
    /// Runs checked.
    pub checked: i32,
    /// Runs moved.
    pub moved: i32,
    /// Runs that stay on their version.
    pub stayed: i32,
    /// Runs moved and woken to run a step.
    pub woken: i32,
    /// Who asked for it: the user id of the caller (the same kind of id as
    /// a run's `startedByUser`, which a console resolves to a name); none
    /// where nobody asked.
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
    /// Its label, if it has one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub run_label: Option<String>,
    /// When the run started; none once the run is gone.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub run_created_at: Option<DateTime<Utc>>,
    /// How the run was started (`manual`, `schedule`, `webhook`,
    /// `child_run`, …), as the server's run list says it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub started_by: Option<String>,
    /// The user who started the run (their user id, as `startedByUser` in
    /// the run list), when one did.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub started_by_user: Option<String>,
    /// When the job worked on it.
    pub worked_at: DateTime<Utc>,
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
    /// A page of what it did with each run, the latest first.
    pub runs: Vec<UpgradeJobRun>,
    /// Pass as `after` for the next page; none on the last.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub next_after: Option<String>,
}

/// Which of a job's runs a view lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobRunsPage {
    /// The `nextAfter` of the page before.
    pub after: Option<String>,
    /// How many (at most 500; 200 where none is named).
    pub limit: Option<i64>,
    /// Only the runs it moved (`true`), or only those that stay (`false`).
    pub moved: Option<bool>,
}

/// Most runs one page of a job's view lists.
pub const MAX_JOB_RUNS_PAGE: i64 = 500;

/// A page cursor of a job's runs: `<worked at, µs>:<instance id>`.
fn job_runs_cursor(run: &UpgradeJobRun) -> String {
    format!("{}:{}", run.worked_at.timestamp_micros(), run.instance_id)
}

fn parse_job_runs_cursor(cursor: &str) -> Result<(DateTime<Utc>, String)> {
    let invalid = || Error::InvalidRequest(format!("`after` is not a page cursor: {cursor}"));
    let (micros, instance_id) = cursor.split_once(':').ok_or_else(invalid)?;
    let micros: i64 = micros.parse().map_err(|_| invalid())?;
    let at = DateTime::<Utc>::from_timestamp_micros(micros).ok_or_else(invalid)?;
    Ok((at, instance_id.to_owned()))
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
    choices: &[DecisionChoice],
    paused: bool,
) -> Option<UpgradeDecision> {
    match on_upgrade? {
        OnUpgrade::Skip if choices.contains(&DecisionChoice::Skip) => Some(UpgradeDecision::Skip),
        OnUpgrade::Run if !paused && choices.contains(&DecisionChoice::Run) => {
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
            if check.verdict != Verdict::Decision {
                break check;
            }
            if decisions.len() >= MAX_DECISIONS {
                let mut capped = check;
                capped.reasons.push(format!(
                    "stopped after {MAX_DECISIONS} automatic step decisions"
                ));
                break capped;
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
        state: UpgradeJobState::parse(row.get::<&str, _>("state")),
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

    /// A job, with a page of the runs it worked on, the latest first.
    pub async fn get(
        &self,
        tenant_id: &str,
        id: Uuid,
        page: &JobRunsPage,
    ) -> Result<Option<UpgradeJobView>> {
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
        let limit = page
            .limit
            .unwrap_or(LISTED_RUNS)
            .clamp(1, MAX_JOB_RUNS_PAGE);
        let after = page
            .after
            .as_deref()
            .map(parse_job_runs_cursor)
            .transpose()?;
        let rows = sqlx::query(
            "SELECT r.instance_id, r.verdict, r.moved, r.reasons::text AS reasons, \
                    r.created_at AS worked_at, i.run_label, i.created_at AS run_created_at \
             FROM upgrade_job_runs r \
             LEFT JOIN instances i ON i.instance_id = r.instance_id AND i.tenant_id = r.tenant_id \
             WHERE r.job_id = $1 AND r.tenant_id = $2 \
               AND ($3::boolean IS NULL OR r.moved = $3) \
               AND ($4::timestamptz IS NULL \
                    OR r.created_at < $4 OR (r.created_at = $4 AND r.instance_id > $5)) \
             ORDER BY r.created_at DESC, r.instance_id LIMIT $6",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(page.moved)
        .bind(after.as_ref().map(|(at, _)| *at))
        .bind(
            after
                .as_ref()
                .map(|(_, instance)| instance.as_str())
                .unwrap_or(""),
        )
        .bind(limit + 1)
        .fetch_all(&self.pool)
        .await?;
        let more = rows.len() as i64 > limit;
        let runs: Vec<UpgradeJobRun> = rows
            .into_iter()
            .take(limit as usize)
            .map(|row| UpgradeJobRun {
                instance_id: row.get("instance_id"),
                run_label: row.get("run_label"),
                run_created_at: row.get("run_created_at"),
                started_by: None,
                started_by_user: None,
                worked_at: row.get("worked_at"),
                verdict: serde_json::from_value(serde_json::Value::String(row.get("verdict")))
                    .unwrap_or(Verdict::Fail),
                moved: row.get("moved"),
                reasons: serde_json::from_str(&row.get::<String, _>("reasons")).unwrap_or_default(),
            })
            .collect();
        Ok(Some(UpgradeJobView {
            job: job_of(&row),
            next_after: more.then(|| runs.last().map(job_runs_cursor)).flatten(),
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
                 lease_owner = NULL, leased_until = NULL, updated_at = clock_timestamp() \
             WHERE id = $1 AND tenant_id = $2 AND state IN ('pending', 'running')",
        )
        .bind(id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    async fn release_lease(&self, tenant_id: &str, job_id: Uuid, lease_owner: &str) {
        let _ = sqlx::query(
            "UPDATE upgrade_jobs SET lease_owner = NULL, leased_until = NULL, \
                 updated_at = clock_timestamp() \
             WHERE id = $1 AND tenant_id = $2 AND lease_owner = $3",
        )
        .bind(job_id)
        .bind(tenant_id)
        .bind(lease_owner)
        .execute(&self.pool)
        .await;
    }

    /// Work one batch of `tenant_id`'s oldest active job: `false` when it
    /// has none. Each run is checked and moved on its own outside the job row
    /// lock so cancellations and shutdown are responsive and DB connections
    /// are never held across external replays. Transient infrastructure errors
    /// release the lease without advancing the cursor.
    pub async fn work(
        &self,
        tenant_id: &str,
        side_effects: &BTreeMap<String, bool>,
    ) -> Result<bool> {
        self.work_until(tenant_id, side_effects, || false, |_| async {})
            .await
    }

    /// Like [`Self::work`], stopping early between runs when `stop()` returns
    /// `true` (e.g. graceful shutdown), and calling `on_moved` with each run
    /// it moved once its move is recorded.
    pub async fn work_until<Moved, Told>(
        &self,
        tenant_id: &str,
        side_effects: &BTreeMap<String, bool>,
        stop: impl Fn() -> bool,
        on_moved: Moved,
    ) -> Result<bool>
    where
        Moved: Fn(String) -> Told,
        Told: std::future::Future<Output = ()>,
    {
        // Phase 1: Claim an active job with a short-lived lease and select the
        // next batch of runs, then commit immediately so no row lock or DB
        // connection is held across external shadow replays.
        let lease_owner = Uuid::new_v4().to_string();
        let (job, runs, mut next_wake_at) = {
            let mut tx = self.pool.begin().await?;
            let Some(row) = sqlx::query(&format!(
                "SELECT {JOB_COLUMNS}, cursor, next_wake_at FROM upgrade_jobs \
                 WHERE tenant_id = $1 AND state IN ('pending', 'running') \
                   AND (leased_until IS NULL OR leased_until < clock_timestamp()) \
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
            let next_wake_at: Option<DateTime<Utc>> = row.get("next_wake_at");
            sqlx::query(
                "UPDATE upgrade_jobs SET \
                     state = 'running', \
                     lease_owner = $2, \
                     leased_until = clock_timestamp() + make_interval(secs => $3::double precision), \
                     updated_at = clock_timestamp() \
                 WHERE id = $1 AND tenant_id = $4",
            )
            .bind(job.id)
            .bind(&lease_owner)
            .bind(JOB_LEASE_SECS)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
            let runs: Vec<String> = sqlx::query_scalar(
                "SELECT i.instance_id FROM instances i \
                 JOIN instance_images ii ON ii.instance_id = i.instance_id \
                 JOIN images im ON im.image_id = ii.image_id \
                 WHERE i.tenant_id = $1 AND split_part(im.name, ':', 1) = $2 \
                   AND ii.image_id <> $3 AND i.status = 'suspended' \
                   AND i.instance_id COLLATE \"C\" > $4 \
                 ORDER BY i.instance_id COLLATE \"C\" LIMIT $5",
            )
            .bind(tenant_id)
            .bind(&job.workflow_id)
            .bind(&job.to_image_id)
            .bind(cursor.as_deref().unwrap_or(""))
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            (job, runs, next_wake_at)
        };

        // Phase 2: Process each run outside any job transaction, checking for
        // cancellation / shutdown and persisting progress after every run.
        for instance_id in &runs {
            if stop() {
                self.release_lease(tenant_id, job.id, &lease_owner).await;
                return Ok(false);
            }
            let still_running = sqlx::query(
                "UPDATE upgrade_jobs SET \
                     leased_until = clock_timestamp() + make_interval(secs => $4::double precision), \
                     updated_at = clock_timestamp() \
                 WHERE id = $1 AND tenant_id = $2 AND state = 'running' AND lease_owner = $3",
            )
            .bind(job.id)
            .bind(tenant_id)
            .bind(&lease_owner)
            .bind(JOB_LEASE_SECS)
            .execute(&self.pool)
            .await?
            .rows_affected();
            if still_running != 1 {
                return Ok(true);
            }
            let now = Utc::now();
            let wake_at = next_wake_at.filter(|at| *at > now).unwrap_or(now);
            let wake_delay = (wake_at - now).to_std().unwrap_or(Duration::ZERO);
            let upgraded = self
                .upgrades
                .upgrade_one(
                    UpgradeOne {
                        tenant_id,
                        instance_id,
                        target_image_id: &job.to_image_id,
                        on_upgrade: job.on_upgrade,
                        asked_by: job.asked_by.clone(),
                        wake_delay,
                    },
                    side_effects,
                )
                .await;
            let (verdict, moved, reasons, was_woken) = match upgraded {
                Ok(run) => (run.check.verdict, run.moved, run.check.reasons, run.woken),
                Err(error) if is_transient_upgrade_error(&error) => {
                    // Tried again on a later pass, a few times: a run that
                    // always fails so (a target that never parks runs past
                    // its time) stays, and the job goes on.
                    let attempts = self
                        .record_attempt(job.id, tenant_id, instance_id, &error)
                        .await?;
                    if attempts < MAX_RUN_ATTEMPTS {
                        self.release_lease(tenant_id, job.id, &lease_owner).await;
                        return Err(error);
                    }
                    (
                        Verdict::Fail,
                        false,
                        vec![
                            error.to_string(),
                            format!("gave up after {attempts} attempts"),
                        ],
                        false,
                    )
                }
                Err(error) => (Verdict::Fail, false, vec![error.to_string()], false),
            };
            if was_woken {
                let pace = chrono::Duration::from_std(WAKE_PACE).unwrap_or_default();
                next_wake_at = Some(wake_at + pace);
            }
            let mut tx = self.pool.begin().await?;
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
            sqlx::query(
                "UPDATE upgrade_jobs SET \
                     cursor = $4, \
                     checked = checked + 1, \
                     moved = moved + $5, \
                     stayed = stayed + $6, \
                     woken = woken + $7, \
                     next_wake_at = $8, \
                     updated_at = clock_timestamp() \
                 WHERE id = $1 AND tenant_id = $2 \
                   AND (lease_owner = $3 OR state = 'cancelled')",
            )
            .bind(job.id)
            .bind(tenant_id)
            .bind(&lease_owner)
            .bind(instance_id)
            .bind(i32::from(moved))
            .bind(i32::from(!moved))
            .bind(i32::from(was_woken))
            .bind(next_wake_at)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            if moved {
                on_moved(instance_id.clone()).await;
            }
        }

        // Phase 3: Finish the job if this was the last page, or release the
        // lease for the next pass.
        let done = runs.len() < BATCH as usize;
        if done {
            sqlx::query(
                "UPDATE upgrade_jobs SET \
                     state = CASE WHEN state = 'running' THEN 'done' ELSE state END, \
                     finished_at = CASE WHEN state = 'running' THEN clock_timestamp() ELSE finished_at END, \
                     lease_owner = NULL, leased_until = NULL, \
                     updated_at = clock_timestamp() \
                 WHERE id = $1 AND tenant_id = $2 \
                   AND (lease_owner = $3 OR state = 'cancelled')",
            )
            .bind(job.id)
            .bind(tenant_id)
            .bind(&lease_owner)
            .execute(&self.pool)
            .await?;
        } else {
            self.release_lease(tenant_id, job.id, &lease_owner).await;
        }
        Ok(true)
    }

    /// Note a failed attempt at a run that may pass, and say how many there
    /// have been.
    async fn record_attempt(
        &self,
        job_id: Uuid,
        tenant_id: &str,
        instance_id: &str,
        error: &Error,
    ) -> Result<i32> {
        let reasons = serde_json::to_string(&[error.to_string(), "it is tried again".to_owned()])?;
        Ok(sqlx::query_scalar(
            "INSERT INTO upgrade_job_runs (job_id, tenant_id, instance_id, verdict, moved, \
                 reasons, attempts) \
             VALUES ($1, $2, $3, 'fail', FALSE, $4::text::jsonb, 1) \
             ON CONFLICT (job_id, instance_id) DO UPDATE SET \
                 attempts = upgrade_job_runs.attempts + 1, reasons = EXCLUDED.reasons \
             RETURNING attempts",
        )
        .bind(job_id)
        .bind(tenant_id)
        .bind(instance_id)
        .bind(reasons)
        .fetch_one(&self.pool)
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_state_is_said_as_the_table_keeps_it() {
        for state in [
            UpgradeJobState::Pending,
            UpgradeJobState::Running,
            UpgradeJobState::Done,
            UpgradeJobState::Cancelled,
        ] {
            assert_eq!(UpgradeJobState::parse(state.as_str()), state);
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(state.as_str())
            );
        }
    }

    #[test]
    fn a_page_cursor_of_a_jobs_runs_reads_back() {
        let run = UpgradeJobRun {
            instance_id: "run-1".into(),
            run_label: None,
            run_created_at: None,
            started_by: None,
            started_by_user: None,
            worked_at: DateTime::<Utc>::from_timestamp_micros(1_765_000_000_123_456).unwrap(),
            verdict: Verdict::Pass,
            moved: true,
            reasons: Vec::new(),
        };
        let (at, instance_id) = parse_job_runs_cursor(&job_runs_cursor(&run)).unwrap();
        assert_eq!((at, instance_id.as_str()), (run.worked_at, "run-1"));
        assert!(parse_job_runs_cursor("nope").is_err());
    }

    fn choices(names: &[&str]) -> Vec<DecisionChoice> {
        names
            .iter()
            .map(|name| serde_json::from_value(serde_json::json!(name)).unwrap())
            .collect()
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
