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

use std::collections::BTreeMap;

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_environment::run_upgrade::{
    ApplyRequest, CheckRequest, UpgradeApplied, UpgradeCheck, UpgradeDecision,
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
                format!("{}/{}", agent.id, capability.id),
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
    Ok(image)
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
        })
        .await
        .map_err(environment_error)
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
