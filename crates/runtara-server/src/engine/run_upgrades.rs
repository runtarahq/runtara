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
use runtara_environment::run_upgrade_jobs::{UpgradeJob, UpgradeJobView};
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
    #[schema(value_type = Object)]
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
    #[schema(value_type = Object)]
    pub decisions: BTreeMap<String, UpgradeDecision>,
}

/// Whether each capability (`agent/capability`) has side effects, as the
/// catalog says. One it does not know is taken to have them.
fn side_effects(catalog: Option<&AgentCatalog>) -> BTreeMap<String, bool> {
    let mut known = BTreeMap::new();
    for agent in catalog.map(AgentCatalog::agents).unwrap_or_default() {
        for capability in &agent.capabilities {
            known.insert(
                format!(
                    "{}/{}",
                    runtara_dsl::agent_meta::canonical_agent_id(&agent.id),
                    capability.id
                ),
                capability.has_side_effects,
            );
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
        .map_err(|error| ExecutionError::RuntimeError(error.to_string()))?
        .ok_or_else(|| ExecutionError::NotFound(format!("run {instance_id}")))?;
    let workflow_id = image_name.split(':').next().unwrap_or_default().to_owned();
    Ok(approved_image(tenant_id, &workflow_id, version).await?.0)
}

/// The image of `version` (or the current one) of `workflow_id`, as the
/// engine approved it to run, with the version.
async fn approved_image(
    tenant_id: &str,
    workflow_id: &str,
    version: Option<i32>,
) -> Result<(String, i32), ExecutionError> {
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
    let image = approvals
        .approval(tenant_id, &workflow_id, version)
        .await
        .map_err(ExecutionError::DatabaseError)?
        .and_then(|approval| approval.image_id)
        .ok_or_else(not_compiled)?;
    let verdict = approvals
        .verdict(tenant_id, &workflow_id, version, Some(&image))
        .await
        .map_err(ExecutionError::DatabaseError)?;
    if verdict != super::approvals::Verdict::Run {
        return Err(not_compiled());
    }
    Ok((image, version))
}

fn environment_error(error: runtara_environment::Error) -> ExecutionError {
    match error {
        runtara_environment::Error::InstanceNotFound(id) => {
            ExecutionError::NotFound(format!("run {id}"))
        }
        runtara_environment::Error::ImageNotFound(id) => {
            ExecutionError::NotFound(format!("image {id}"))
        }
        runtara_environment::Error::InvalidRequest(reason)
        | runtara_environment::Error::Conflict(reason) => ExecutionError::ValidationError(reason),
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
/// decision.
async fn on_upgrade(
    pool: &sqlx::PgPool,
    tenant_id: &str,
    workflow_id: &str,
    version: i32,
) -> Result<Option<runtara_dsl::OnUpgrade>, ExecutionError> {
    let saved = crate::api::repositories::workflows::WorkflowRepository::new(pool.clone())
        .get_lisp_source(tenant_id, workflow_id, Some(version))
        .await
        .map_err(|error| ExecutionError::DatabaseError(error.to_string()))?
        .ok_or_else(|| {
            ExecutionError::WorkflowNotFound(format!("{workflow_id} version {version}"))
        })?;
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
    let (image, version) = approved_image(tenant_id, workflow_id, request.version).await?;
    let on_upgrade = on_upgrade(pool, tenant_id, workflow_id, version).await?;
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

/// A bulk upgrade of `workflow_id`, with the runs it worked on.
pub(crate) async fn get_job(
    runtime: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    job_id: uuid::Uuid,
) -> Result<UpgradeJobView, ExecutionError> {
    runtime
        .run_upgrade_jobs()
        .get(tenant_id, job_id)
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
    get_job(runtime, tenant_id, workflow_id, job_id).await?;
    runtime
        .run_upgrade_jobs()
        .cancel(tenant_id, job_id)
        .await
        .map_err(environment_error)?;
    get_job(runtime, tenant_id, workflow_id, job_id).await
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    let (image, version) = approved_image(tenant_id, workflow_id, query.version).await?;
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
/// Runs in the tenant's scope.
pub async fn work_jobs(
    runtime: std::sync::Arc<RuntimeClient>,
    catalog: std::sync::Arc<AgentCatalog>,
    tenant_id: String,
    shutdown: crate::shutdown::ShutdownSignal,
) {
    let jobs = runtime.run_upgrade_jobs();
    let known = side_effects(Some(&catalog));
    while !shutdown.is_shutting_down() {
        match jobs.work(&tenant_id, &known).await {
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
