// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Upgrades of parked runs, as the engine answers them
//! (`runtara_environment::run_upgrade`).
//!
//! The run names its workflow by the image it is bound to; the engine takes
//! no caller's word for it. The version it moves onto is the one asked for,
//! or the workflow's current one, and only as the engine approved it to run
//! (its record, `workflow_approvals`): its approved image, and a definition
//! that is still the one approved. Whether each capability has side effects
//! is the engine's agent catalog's to say.
//!
//! A bulk upgrade moves a workflow's parked runs in the background
//! (`runtara_environment::run_upgrade_jobs`): the engine works through each
//! tenant's jobs ([`work_jobs`]), deciding a step that needs a decision as
//! the target version's header says (`:on-upgrade`).

use std::collections::BTreeMap;

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_environment::run_upgrade::{
    ApplyRequest, CheckRequest, UpgradeApplied, UpgradeCheck, UpgradeDecision,
};
use runtara_environment::run_upgrade_jobs::{
    JobRunsPage, UpgradeJob, UpgradeJobState, UpgradeJobView,
};
use serde::{Deserialize, Serialize};

use crate::runtime_client::RuntimeClient;
use crate::workers::execution_engine::ExecutionError;

/// What a check of a run's upgrade is asked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeCheckRequest {
    /// The version to move the run onto; the workflow's current version
    /// where none is named.
    #[serde(default)]
    pub version: Option<i32>,
    /// What to do with each step an earlier check named, by its record key:
    /// `{"action": "run"}`, `{"action": "skip"}` or
    /// `{"action": "map", "from": "<old key>"}`.
    #[serde(default)]
    pub decisions: BTreeMap<String, UpgradeDecision>,
}

/// What a move of a run onto another version is asked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeApplyRequest {
    /// The version, as the check named it.
    #[serde(default)]
    pub version: Option<i32>,
    /// The fingerprint the check answered: the run is moved only while it
    /// is as the check found it.
    pub fingerprint: String,
    /// The decisions the check was given.
    #[serde(default)]
    pub decisions: BTreeMap<String, UpgradeDecision>,
}

/// Whether each capability (`agent/capability`) must stop a shadow replay
/// instead of running for real: true for any capability with side effects,
/// external connections/integrations, suspension, child-workflow execution, or
/// platform control access. Only pure local WASM capabilities return `false`;
/// anything missing from the map is taken to be `true`.
fn side_effects(catalog: Option<&AgentCatalog>) -> BTreeMap<String, bool> {
    let mut known = BTreeMap::new();
    for agent in catalog.map(AgentCatalog::agents).unwrap_or_default() {
        let canonical = runtara_dsl::agent_meta::canonical_agent_id(&agent.id);
        let agent_reaches_outside = agent.supports_connections
            || !agent.integration_ids.is_empty()
            || canonical == "control";
        for capability in &agent.capabilities {
            let blocks_shadow = capability.has_side_effects
                || agent_reaches_outside
                || capability.suspends
                || capability.workflow_run.is_some();
            known.insert(format!("{canonical}/{}", capability.id), blocks_shadow);
        }
    }
    known
}

/// The image of `version` (or the current one) of the workflow the run is a
/// run of, as the engine approved it to run.
async fn target_image(
    runtime: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
    version: Option<i32>,
) -> Result<String, ExecutionError> {
    let (_, image_name) = runtime
        .run_upgrades()
        .bound_image(tenant_id, instance_id)
        .await
        .map_err(environment_error)?
        .ok_or_else(|| ExecutionError::NotFound(format!("run {instance_id}")))?;
    let workflow_id = image_name
        .rsplit_once(':')
        .map(|(workflow, _)| workflow)
        .unwrap_or(&image_name)
        .to_owned();
    Ok(approved_image(tenant_id, &workflow_id, version).await?.0)
}

/// The image of `version` (or the current one) of `workflow_id`, as the
/// engine approved it to run, with the version and approved source checksum.
async fn approved_image(
    tenant_id: &str,
    workflow_id: &str,
    version: Option<i32>,
) -> Result<(String, i32, String), ExecutionError> {
    let workflow_id = workflow_id.to_owned();
    let approvals = super::approvals::installed()
        .ok_or_else(|| ExecutionError::NotConnected("the engine keeps no approvals here".into()))?;
    let version = match version {
        Some(version) => version,
        None => approvals
            .current(tenant_id, &workflow_id)
            .await
            .map_err(ExecutionError::DatabaseError)?
            .ok_or_else(|| {
                ExecutionError::ValidationError(format!(
                    "workflow '{workflow_id}' has no current version: name one"
                ))
            })?,
    };
    let not_compiled = || ExecutionError::NotCompiled {
        workflow_id: workflow_id.clone(),
        version,
        compilation_queued: false,
    };
    let approval = approvals
        .approval(tenant_id, &workflow_id, version)
        .await
        .map_err(ExecutionError::DatabaseError)?
        .ok_or_else(not_compiled)?;
    let image = approval.image_id.clone().ok_or_else(not_compiled)?;
    let verdict = approvals
        .verdict(tenant_id, &workflow_id, version, Some(&image))
        .await
        .map_err(ExecutionError::DatabaseError)?;
    if verdict != super::approvals::Verdict::Run {
        return Err(not_compiled());
    }
    Ok((image, version, approval.source.checksum))
}

fn environment_error(error: runtara_environment::Error) -> ExecutionError {
    match error {
        runtara_environment::Error::InstanceNotFound(id) => {
            ExecutionError::NotFound(format!("run {id}"))
        }
        runtara_environment::Error::ImageNotFound(id) => {
            ExecutionError::NotFound(format!("image {id}"))
        }
        runtara_environment::Error::InvalidRequest(reason) => {
            ExecutionError::ValidationError(reason)
        }
        runtara_environment::Error::Conflict(reason) => ExecutionError::Conflict(reason),
        runtara_environment::Error::Busy(reason) => ExecutionError::NotConnected(reason),
        other => ExecutionError::RuntimeError(other.to_string()),
    }
}

/// Check whether the run may move onto the version asked for.
pub(crate) async fn check(
    runtime: &RuntimeClient,
    catalog: Option<&AgentCatalog>,
    tenant_id: &str,
    instance_id: &str,
    request: UpgradeCheckRequest,
) -> Result<UpgradeCheck, ExecutionError> {
    let target_image_id = target_image(runtime, tenant_id, instance_id, request.version).await?;
    runtime
        .run_upgrades()
        .check(CheckRequest {
            tenant_id: tenant_id.to_owned(),
            instance_id: instance_id.to_owned(),
            target_image_id,
            side_effects: side_effects(catalog),
            decisions: request.decisions,
        })
        .await
        .map_err(environment_error)
}

/// Move the run onto the version asked for, as its check allowed.
pub(crate) async fn apply(
    runtime: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
    request: UpgradeApplyRequest,
) -> Result<UpgradeApplied, ExecutionError> {
    let target_image_id = target_image(runtime, tenant_id, instance_id, request.version).await?;
    runtime
        .run_upgrades()
        .apply(ApplyRequest {
            tenant_id: tenant_id.to_owned(),
            instance_id: instance_id.to_owned(),
            target_image_id,
            fingerprint: request.fingerprint,
            decisions: request.decisions,
            asked_by: super::approvals::asker(),
            wake_delay: std::time::Duration::ZERO,
        })
        .await
        .map_err(environment_error)
}

/// What a bulk upgrade is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeRunsRequest {
    /// The version to move the workflow's runs onto; its current version
    /// where none is named.
    #[serde(default)]
    pub version: Option<i32>,
}

/// What the target version's header says a run does at a step that needs a
/// decision, verified against the approved source checksum so a tampered
/// server-DB definition cannot alter `:on-upgrade`.
async fn on_upgrade(
    pool: &sqlx::PgPool,
    tenant_id: &str,
    workflow_id: &str,
    version: i32,
    approved_checksum: &str,
) -> Result<Option<runtara_dsl::OnUpgrade>, ExecutionError> {
    let saved = crate::api::repositories::workflows::WorkflowRepository::new(pool.clone())
        .get_lisp_source(tenant_id, workflow_id, Some(version))
        .await
        .map_err(|error| ExecutionError::DatabaseError(error.to_string()))?
        .ok_or_else(|| {
            ExecutionError::WorkflowNotFound(format!("{workflow_id} version {version}"))
        })?;
    if saved.checksum != approved_checksum {
        return Err(ExecutionError::NotCompiled {
            workflow_id: workflow_id.to_owned(),
            version,
            compilation_queued: false,
        });
    }
    let workflow = runtara_dsl::lisp_steps::parse_workflow(&saved.source).map_err(|error| {
        ExecutionError::ValidationError(format!("version {version} does not parse: {error}"))
    })?;
    runtara_dsl::lisp_steps::settings::read_settings(&workflow)
        .map(|settings| settings.on_upgrade)
        .map_err(|error| ExecutionError::ValidationError(error.to_string()))
}

/// Ask for `workflow_id`'s parked runs to move onto the version asked for.
pub(crate) async fn start_job(
    runtime: &RuntimeClient,
    pool: &sqlx::PgPool,
    tenant_id: &str,
    workflow_id: &str,
    request: UpgradeRunsRequest,
) -> Result<UpgradeJob, ExecutionError> {
    let (image, version, checksum) =
        approved_image(tenant_id, workflow_id, request.version).await?;
    let on_upgrade = on_upgrade(pool, tenant_id, workflow_id, version, &checksum).await?;
    runtime
        .run_upgrade_jobs()
        .start(
            tenant_id,
            workflow_id,
            version,
            &image,
            on_upgrade,
            super::approvals::asker(),
        )
        .await
        .map_err(environment_error)
}

/// Which of a bulk upgrade's runs its view lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub struct UpgradeJobRunsQuery {
    /// The `nextAfter` of the page before.
    #[serde(default)]
    pub after: Option<String>,
    /// How many runs a page lists (at most 500; 200 where none is named).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Only the runs it moved (`true`), or only those that stay (`false`).
    #[serde(default)]
    pub moved: Option<bool>,
}

/// A bulk upgrade of `workflow_id`, with a page of the runs it worked on.
pub(crate) async fn get_job(
    runtime: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    job_id: uuid::Uuid,
    query: UpgradeJobRunsQuery,
) -> Result<UpgradeJobView, ExecutionError> {
    let page = JobRunsPage {
        after: query.after,
        limit: query.limit,
        moved: query.moved,
    };
    runtime
        .run_upgrade_jobs()
        .get(tenant_id, job_id, &page)
        .await
        .map_err(environment_error)?
        .filter(|view| view.job.workflow_id == workflow_id)
        .ok_or_else(|| ExecutionError::NotFound(format!("upgrade job {job_id}")))
}

/// Stop a bulk upgrade of `workflow_id`: the runs it moved stay moved.
pub(crate) async fn cancel_job(
    runtime: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    job_id: uuid::Uuid,
) -> Result<UpgradeJobView, ExecutionError> {
    let before = get_job(runtime, tenant_id, workflow_id, job_id, Default::default()).await?;
    if before.job.state == UpgradeJobState::Done {
        return Err(ExecutionError::Conflict(format!(
            "upgrade job {job_id} has already completed"
        )));
    }
    let _ = runtime
        .run_upgrade_jobs()
        .cancel(tenant_id, job_id)
        .await
        .map_err(environment_error)?;
    get_job(runtime, tenant_id, workflow_id, job_id, Default::default()).await
}

/// Which of a workflow's parked runs an upgrade could move.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub struct UpgradableRunsQuery {
    /// The version they would move onto; the workflow's current version
    /// where none is named.
    #[serde(default)]
    pub version: Option<i32>,
    /// The `nextAfter` of the page before.
    #[serde(default)]
    pub after: Option<String>,
    /// How many runs a page lists (at most 500; 100 where none is named).
    #[serde(default)]
    pub limit: Option<i64>,
}

/// A page of a workflow's parked runs not on the version named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpgradableRunsPage {
    /// The version they would move onto.
    pub to_version: i32,
    /// Its image.
    pub to_image_id: String,
    /// The runs, and where the next page starts.
    #[serde(flatten)]
    pub page: runtara_environment::run_upgrade::UpgradableRuns,
}

/// `workflow_id`'s parked runs not on the version asked for (or its current
/// one), a page at a time. Nothing is checked.
pub(crate) async fn upgradable_runs(
    runtime: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    query: UpgradableRunsQuery,
) -> Result<UpgradableRunsPage, ExecutionError> {
    let (image, version, _) = approved_image(tenant_id, workflow_id, query.version).await?;
    let page = runtime
        .run_upgrades()
        .upgradable(
            tenant_id,
            workflow_id,
            &image,
            query.after.as_deref(),
            query.limit.unwrap_or(100),
        )
        .await
        .map_err(environment_error)?;
    Ok(UpgradableRunsPage {
        to_version: version,
        to_image_id: image,
        page,
    })
}

/// `workflow_id`'s bulk upgrades, the latest first (at most 100).
pub(crate) async fn list_jobs(
    runtime: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
) -> Result<Vec<UpgradeJob>, ExecutionError> {
    runtime
        .run_upgrade_jobs()
        .list(tenant_id, workflow_id, 100)
        .await
        .map_err(environment_error)
}

/// How long the worker waits when a tenant has no job to work.
const IDLE: std::time::Duration = std::time::Duration::from_secs(5);

/// Work `tenant_id`'s bulk upgrades, a batch at a time, until `shutdown`.
/// Live views of each run a job moves are told it changed. Runs in the
/// tenant's scope.
pub async fn work_jobs(
    runtime: std::sync::Arc<RuntimeClient>,
    catalog: std::sync::Arc<AgentCatalog>,
    executions: std::sync::Arc<crate::workers::execution_engine::ExecutionEngine>,
    tenant_id: String,
    shutdown: crate::shutdown::ShutdownSignal,
) {
    let jobs = runtime.run_upgrade_jobs();
    let known = side_effects(Some(&catalog));
    while !shutdown.is_shutting_down() {
        match jobs
            .work_until(
                &tenant_id,
                &known,
                || shutdown.is_shutting_down(),
                |moved| {
                    let executions = executions.clone();
                    let tenant_id = tenant_id.clone();
                    async move { executions.publish_run_update(&tenant_id, &moved).await }
                },
            )
            .await
        {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(tenant = %tenant_id, %error, "a bulk upgrade could not be worked");
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(IDLE) => {}
            _ = shutdown.clone().wait() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capability_the_catalog_does_not_know_is_not_listed() {
        let catalog: AgentCatalog =
            serde_json::from_value(serde_json::json!({"agents": []})).unwrap_or_default();
        assert!(side_effects(Some(&catalog)).is_empty());
        assert!(side_effects(None).is_empty());
    }

    #[test]
    fn read_only_external_capabilities_block_shadow_replay_while_pure_local_ones_run() {
        let catalog: AgentCatalog = serde_json::from_value(serde_json::json!({
            "agents": [
                {
                    "id": "text",
                    "name": "Text",
                    "description": "Pure text",
                    "hasSideEffects": false,
                    "supportsConnections": false,
                    "integrationIds": [],
                    "capabilities": [{
                        "id": "upper",
                        "name": "upper",
                        "inputType": "TextInput",
                        "inputs": [],
                        "output": {"type": "String", "nullable": false},
                        "hasSideEffects": false,
                        "isIdempotent": true,
                        "rateLimited": false
                    }]
                },
                {
                    "id": "postgres",
                    "name": "Postgres",
                    "description": "SQL",
                    "hasSideEffects": true,
                    "supportsConnections": true,
                    "integrationIds": ["postgres"],
                    "capabilities": [{
                        "id": "query",
                        "name": "query",
                        "inputType": "QueryInput",
                        "inputs": [],
                        "output": {"type": "Json", "nullable": false},
                        "hasSideEffects": false,
                        "isIdempotent": true,
                        "rateLimited": false
                    }]
                },
                {
                    "id": "control",
                    "name": "Control",
                    "description": "Control",
                    "hasSideEffects": true,
                    "supportsConnections": false,
                    "integrationIds": [],
                    "capabilities": [{
                        "id": "get_instance",
                        "name": "get_instance",
                        "inputType": "GetInput",
                        "inputs": [],
                        "output": {"type": "Json", "nullable": false},
                        "hasSideEffects": false,
                        "isIdempotent": true,
                        "rateLimited": false
                    }]
                }
            ]
        }))
        .unwrap();
        let map = side_effects(Some(&catalog));
        assert_eq!(map.get("text/upper"), Some(&false));
        assert_eq!(map.get("postgres/query"), Some(&true));
        assert_eq!(map.get("control/get_instance"), Some(&true));
    }

    #[test]
    fn conflict_errors_map_to_http_409() {
        let err = environment_error(runtara_environment::Error::Conflict("stale".into()));
        assert_eq!(err.http_status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(err.code(), "conflict");
    }

    #[test]
    fn decisions_read_as_the_api_writes_them() {
        let request: UpgradeCheckRequest = serde_json::from_value(serde_json::json!({
            "version": 3,
            "decisions": {
                "notify": {"action": "skip"},
                "welcome-email": {"action": "map", "from": "send-welcome"},
                "ticket": {"action": "run"}
            }
        }))
        .unwrap();
        assert_eq!(request.version, Some(3));
        assert_eq!(request.decisions["notify"], UpgradeDecision::Skip);
        assert_eq!(
            request.decisions["welcome-email"],
            UpgradeDecision::Map {
                from: "send-welcome".into()
            }
        );
        assert_eq!(request.decisions["ticket"], UpgradeDecision::Run);
    }
}
