//! Projection and publication helpers for all 16 Live SSE event types.
//!
//! Every helper runs AFTER the database transaction has committed, projects the
//! exact DTO shape expected by `runtara-ui`, and publishes onto [`LiveEventBus`].

use std::collections::BTreeMap;

use chrono::Utc;
use sqlx::PgPool;

use crate::api::dto::executions::{RunStatus, RunSummary};
use crate::api::dto::onboarding::AiToolState;
use crate::api::dto::spaces::{Space, WorkflowSummary};
use crate::api::dto::triggers::PendingStart;
use crate::api::handlers::executions::dto_to_run_summary;
use crate::api::handlers::step_summaries::{
    ScopeAncestry, assemble_run_steps_from_parts_with_ancestry, build_scope_ancestry_from_events,
};
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::{
    PlacedItems, SpaceService, SpaceTree, build_scope_match_and_paths,
};
use crate::api::services::workflow_runtime::{
    DecisionAssigneeDto, DecisionProjectionContext, build_decision_from_source,
};
use crate::engine::Engine;
use crate::runtime_client::RuntimeClient;
use crate::valkey::live_bus::{LiveBusEventPayload, LiveEventBus, WaitingCountSnapshot};
use crate::workers::execution_outbox::ExecutionOutbox;
use crate::workers::runtara_dto::{
    format_status_text, runtara_info_to_dto, workflow_instance_display_status,
};

pub(crate) async fn publish_space_created(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    space: Space,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(tree) = space_service.load_tree(tenant_id).await else {
        return;
    };
    let parent_ancestors = space
        .parent_id
        .as_deref()
        .map(|p| tree.ancestors_and_self(p))
        .unwrap_or_default();
    let parent_id_for_rollup = space
        .parent_id
        .clone()
        .unwrap_or_else(|| tree.top.id.clone());

    bus.publish(
        tenant_id,
        LiveBusEventPayload::SpaceCreated {
            space,
            parent_ancestors,
        },
    )
    .await;

    publish_rollups_for_placements(
        pool,
        engine,
        bus,
        tenant_id,
        &[(parent_id_for_rollup, vec![])],
    )
    .await;
}

pub(crate) async fn publish_space_changed(
    pool: &PgPool,
    bus: &LiveEventBus,
    tenant_id: &str,
    space: Space,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let ancestors = match space_service.load_tree(tenant_id).await {
        Ok(tree) => tree.ancestors_and_self(&space.id),
        Err(_) => vec![space.id.clone()],
    };
    bus.publish(
        tenant_id,
        LiveBusEventPayload::SpaceChanged {
            space,
            ancestors,
            prev_parent_id: None,
            prev_ancestors: Vec::new(),
        },
    )
    .await;
}

/// A space moved: announced where it is now and where it was. The rollups
/// that changed with it are `publish_placements_changed`'s.
pub(crate) async fn publish_space_moved(
    pool: &PgPool,
    bus: &LiveEventBus,
    tenant_id: &str,
    space: Space,
    prev_parent_id: String,
    prev_ancestors: Vec<String>,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let ancestors = match space_service.load_tree(tenant_id).await {
        Ok(tree) => tree.ancestors_and_self(&space.id),
        Err(_) => vec![space.id.clone()],
    };
    bus.publish(
        tenant_id,
        LiveBusEventPayload::SpaceChanged {
            space,
            ancestors,
            prev_parent_id: Some(prev_parent_id),
            prev_ancestors,
        },
    )
    .await;
}

/// The spaces inside `space_id`, each announced again: the path each one
/// carries runs through the space that moved or was renamed.
pub(crate) async fn publish_spaces_below_changed(
    pool: &PgPool,
    bus: &LiveEventBus,
    tenant_id: &str,
    space_id: &str,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(tree) = space_service.load_tree(tenant_id).await else {
        return;
    };
    for below in &tree.spaces {
        if below.id != space_id && tree.within(&below.id, space_id) {
            bus.publish(
                tenant_id,
                LiveBusEventPayload::SpaceChanged {
                    space: below.clone(),
                    ancestors: tree.ancestors_and_self(&below.id),
                    prev_parent_id: None,
                    prev_ancestors: Vec::new(),
                },
            )
            .await;
        }
    }
}

/// A space was removed: announced to its own views and its parent's. The
/// rollups that changed with it are `publish_placements_changed`'s.
pub(crate) async fn publish_space_deleted(
    bus: &LiveEventBus,
    tenant_id: &str,
    space_id: &str,
    parent_id: &str,
    ancestors: Vec<String>,
) {
    bus.publish(
        tenant_id,
        LiveBusEventPayload::SpaceDeleted {
            space_id: space_id.to_string(),
            parent_id: parent_id.to_string(),
            ancestors,
        },
    )
    .await;
}

/// More items than this changing at once, and views are told to refetch
/// instead of hearing of each.
pub(crate) const PLACEMENT_EVENTS_MAX: usize = 200;

/// One `*.changed` event for each item whose placement, or the path shown
/// for it, changed, and each rollup that changed with them, once. `before`
/// is the space tree as it was and `items` are placed as they were, so the
/// views an item left hear of it too. `extra_before` and `extra_now` are
/// placements whose rollups changed besides the items': a parent that lost
/// or gained a space. Past [`PLACEMENT_EVENTS_MAX`] items, a resync instead.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_placements_changed(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    before: &SpaceTree,
    items: &PlacedItems,
    extra_before: &[(String, Vec<String>)],
    extra_now: &[(String, Vec<String>)],
) {
    if items.len() > PLACEMENT_EVENTS_MAX {
        bus.publish(tenant_id, LiveBusEventPayload::Resync).await;
        return;
    }
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    let bundle = match space_service
        .project_placements_live_bundle(
            tenant_id,
            engine,
            before,
            items,
            extra_before,
            extra_now,
            &cut_scopes,
        )
        .await
    {
        Ok(bundle) => bundle,
        Err(err) => {
            tracing::warn!(tenant_id, ?err, "Failed to project moved placements");
            bus.publish(tenant_id, LiveBusEventPayload::Resync).await;
            return;
        }
    };
    for (workflow, space_paths, scope_ctx) in bundle.workflows {
        bus.publish(
            tenant_id,
            LiveBusEventPayload::WorkflowChanged {
                workflow,
                space_paths,
                scope_ctx,
            },
        )
        .await;
    }
    for conn in bundle.connections {
        bus.publish(
            tenant_id,
            LiveBusEventPayload::ConnectionChanged {
                connection: conn.connection,
                space_paths: conn.space_paths,
                used_by_placements: conn.used_by_placements,
                scope_ctx: conn.scope_ctx,
            },
        )
        .await;
    }
    for table in bundle.tables {
        bus.publish(
            tenant_id,
            LiveBusEventPayload::TableChanged {
                table: table.table,
                space_paths: table.space_paths,
                scope_ctx: table.scope_ctx,
            },
        )
        .await;
    }
    for rollup in bundle.rollups {
        bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
            .await;
    }
}

pub(crate) async fn publish_top_space_changed(pool: &PgPool, bus: &LiveEventBus, tenant_id: &str) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    if let Ok(tree) = space_service.load_tree(tenant_id).await {
        let space = tree.top.clone();
        let ancestors = vec![space.id.clone()];
        bus.publish(
            tenant_id,
            LiveBusEventPayload::SpaceChanged {
                space,
                ancestors,
                prev_parent_id: None,
                prev_ancestors: Vec::new(),
            },
        )
        .await;
    }
}

pub(crate) async fn publish_organisation_created(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    spaces: &[Space],
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    if let Ok(tree) = space_service.load_tree(tenant_id).await {
        for space in spaces {
            let parent_ancestors = space
                .parent_id
                .as_deref()
                .map(|p| tree.ancestors_and_self(p))
                .unwrap_or_default();
            bus.publish(
                tenant_id,
                LiveBusEventPayload::SpaceCreated {
                    space: space.clone(),
                    parent_ancestors,
                },
            )
            .await;
        }
        publish_rollups_for_placements(
            pool,
            engine,
            bus,
            tenant_id,
            &[(tree.top.id.clone(), vec![])],
        )
        .await;
    }
    bus.publish(tenant_id, LiveBusEventPayload::Resync).await;
}

pub(crate) async fn publish_rollups_for_placements(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    placements: &[(String, Vec<String>)],
) {
    if placements.is_empty() {
        return;
    }
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    match space_service
        .project_rollups_for_placements(tenant_id, engine, placements, &cut_scopes)
        .await
    {
        Ok(rollups) => {
            for rollup in rollups {
                bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
                    .await;
            }
        }
        Err(err) => {
            tracing::warn!(tenant_id, ?err, "Failed to project rollups for live event");
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_workflow_changed(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    workflow_id: &str,
    prev_space_id: Option<&str>,
    prev_tags: &[String],
    extra_table_refs: &[String],
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    match space_service
        .project_workflow_live_bundle(
            tenant_id,
            engine,
            workflow_id,
            prev_space_id,
            prev_tags,
            extra_table_refs,
            &cut_scopes,
        )
        .await
    {
        Ok(Some(bundle)) => {
            bus.publish(
                tenant_id,
                LiveBusEventPayload::WorkflowChanged {
                    workflow: bundle.workflow,
                    space_paths: bundle.space_paths,
                    scope_ctx: bundle.scope_ctx,
                },
            )
            .await;
            for tbl in bundle.affected_tables {
                bus.publish(
                    tenant_id,
                    LiveBusEventPayload::TableChanged {
                        table: tbl.table,
                        space_paths: tbl.space_paths,
                        scope_ctx: tbl.scope_ctx,
                    },
                )
                .await;
            }
            for rollup in bundle.rollups {
                bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
                    .await;
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                tenant_id,
                workflow_id,
                ?err,
                "Failed to project workflow.changed"
            );
        }
    }
}

pub(crate) async fn publish_workflow_deleted(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    space_id: Option<&str>,
    tags: &[String],
    affected_table_refs: &[String],
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    let extra = vec![(space_id.unwrap_or_default().to_string(), tags.to_vec())];
    match space_service
        .project_tables_and_rollups_bundle(
            tenant_id,
            engine,
            affected_table_refs,
            &extra,
            &cut_scopes,
        )
        .await
    {
        Ok((tables, rollups)) => {
            for tbl in tables {
                bus.publish(
                    tenant_id,
                    LiveBusEventPayload::TableChanged {
                        table: tbl.table,
                        space_paths: tbl.space_paths,
                        scope_ctx: tbl.scope_ctx,
                    },
                )
                .await;
            }
            for rollup in rollups {
                bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
                    .await;
            }
        }
        Err(err) => {
            tracing::warn!(
                tenant_id,
                ?err,
                "Failed to project workflow delete live events"
            );
        }
    }
}

pub(crate) async fn publish_connection_changed(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    connection_id: &str,
    prev_space_id: Option<&str>,
    prev_tags: &[String],
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    match space_service
        .project_connection_live_bundle(
            tenant_id,
            engine,
            connection_id,
            prev_space_id,
            prev_tags,
            &cut_scopes,
        )
        .await
    {
        Ok(Some(bundle)) => {
            bus.publish(
                tenant_id,
                LiveBusEventPayload::ConnectionChanged {
                    connection: bundle.connection,
                    space_paths: bundle.space_paths,
                    used_by_placements: bundle.used_by_placements,
                    scope_ctx: bundle.scope_ctx,
                },
            )
            .await;
            for (workflow, space_paths, scope_ctx) in bundle.affected_workflows {
                bus.publish(
                    tenant_id,
                    LiveBusEventPayload::WorkflowChanged {
                        workflow,
                        space_paths,
                        scope_ctx,
                    },
                )
                .await;
            }
            for rollup in bundle.rollups {
                bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
                    .await;
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                tenant_id,
                connection_id,
                ?err,
                "Failed to project connection.changed"
            );
        }
    }
}

pub(crate) async fn publish_connection_deleted(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    space_id: Option<&str>,
    tags: &[String],
) {
    publish_rollups_for_placements(
        pool,
        engine,
        bus,
        tenant_id,
        &[(space_id.unwrap_or_default().to_string(), tags.to_vec())],
    )
    .await;
}

pub(crate) async fn publish_table_changed(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    table_id_or_name: &str,
    prev_space_id: Option<&str>,
    prev_tags: &[String],
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let cut_scopes = bus.subscribed_rollup_cut_scopes(tenant_id).await;
    match space_service
        .project_table_live_bundle(
            tenant_id,
            engine,
            table_id_or_name,
            prev_space_id,
            prev_tags,
            &cut_scopes,
        )
        .await
    {
        Ok(Some(bundle)) => {
            bus.publish(
                tenant_id,
                LiveBusEventPayload::TableChanged {
                    table: bundle.table.table,
                    space_paths: bundle.table.space_paths,
                    scope_ctx: bundle.table.scope_ctx,
                },
            )
            .await;
            for rollup in bundle.rollups {
                bus.publish(tenant_id, LiveBusEventPayload::RollupChanged { rollup })
                    .await;
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                tenant_id,
                table_id_or_name,
                ?err,
                "Failed to project table.changed"
            );
        }
    }
}

pub(crate) async fn publish_table_deleted(
    pool: &PgPool,
    engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    space_id: Option<&str>,
    tags: &[String],
) {
    publish_rollups_for_placements(
        pool,
        engine,
        bus,
        tenant_id,
        &[(space_id.unwrap_or_default().to_string(), tags.to_vec())],
    )
    .await;
}

pub(crate) async fn publish_start_received(
    bus: &LiveEventBus,
    tenant_id: &str,
    start: PendingStart,
) {
    bus.publish(tenant_id, LiveBusEventPayload::StartReceived { start })
        .await;
}

pub(crate) async fn publish_ai_tool_connected(
    bus: &LiveEventBus,
    tenant_id: &str,
    state: AiToolState,
) {
    bus.publish(tenant_id, LiveBusEventPayload::AiToolConnected { state })
        .await;
}

pub(crate) async fn publish_sample_run_started(
    pool: &PgPool,
    _engine: &dyn Engine,
    bus: &LiveEventBus,
    tenant_id: &str,
    workflow: &WorkflowSummary,
    run_id: &str,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(scope_data) = space_service.load_run_scope_data(tenant_id).await else {
        return;
    };
    let (scope_ctx, _) = build_scope_match_and_paths(
        &scope_data.tree,
        &workflow.space_id,
        &workflow.tags,
        None,
        &[],
    );
    let run = RunSummary {
        id: run_id.to_string(),
        workflow_id: workflow.id.clone(),
        workflow_name: workflow.name.clone(),
        space_id: Some(workflow.space_id.clone()),
        space_path: scope_data
            .tree
            .path_below(&workflow.space_id, &scope_data.tree.top.id),
        started_by: "sample".to_string(),
        started_by_user: None,
        started_at: Utc::now(),
        duration_ms: Some(0),
        status: RunStatus::Sample,
        status_text: Some("Sample trigger".to_string()),
        decision_id: None,
        run_label: None,
    };
    bus.publish(
        tenant_id,
        LiveBusEventPayload::RunStarted { run, scope_ctx },
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_queued_run_started(
    pool: &PgPool,
    engine: Option<&dyn Engine>,
    bus: &LiveEventBus,
    tenant_id: &str,
    instance_id: &str,
    workflow_id: &str,
    started_by: &str,
    run_label: Option<String>,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(scope_data) = space_service.load_run_scope_data(tenant_id).await else {
        return;
    };
    let wf_meta = scope_data.workflows.get(workflow_id);
    let eff_space = wf_meta
        .map(|w| w.effective_space_id.as_str())
        .unwrap_or(&scope_data.tree.top.id);
    let tags = wf_meta.map(|w| w.tags.as_slice()).unwrap_or(&[]);
    let (scope_ctx, _) = build_scope_match_and_paths(&scope_data.tree, eff_space, tags, None, &[]);
    let run = RunSummary {
        id: instance_id.to_string(),
        workflow_id: workflow_id.to_string(),
        workflow_name: wf_meta
            .map(|w| w.name.clone())
            .unwrap_or_else(|| workflow_id.to_string()),
        space_id: wf_meta.and_then(|w| w.space_id.clone()),
        space_path: scope_data
            .tree
            .path_below(eff_space, &scope_data.tree.top.id),
        started_by: started_by.to_string(),
        started_by_user: None,
        started_at: Utc::now(),
        duration_ms: None,
        status: RunStatus::Running,
        status_text: None,
        decision_id: None,
        run_label,
    };
    bus.publish(
        tenant_id,
        LiveBusEventPayload::RunStarted { run, scope_ctx },
    )
    .await;
    if let Some(engine) = engine {
        publish_workflow_changed(pool, engine, bus, tenant_id, workflow_id, None, &[], &[]).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_outbox_run_expired(
    pool: &PgPool,
    bus: &LiveEventBus,
    tenant_id: &str,
    instance_id: &str,
    workflow_id: &str,
    reason: &str,
    run_label: Option<String>,
    started_at: chrono::DateTime<Utc>,
) {
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(scope_data) = space_service.load_run_scope_data(tenant_id).await else {
        return;
    };
    let wf_meta = scope_data.workflows.get(workflow_id);
    let eff_space = wf_meta
        .map(|w| w.effective_space_id.as_str())
        .unwrap_or(&scope_data.tree.top.id);
    let tags = wf_meta.map(|w| w.tags.as_slice()).unwrap_or(&[]);
    let (scope_ctx, _) = build_scope_match_and_paths(&scope_data.tree, eff_space, tags, None, &[]);
    let run = RunSummary {
        id: instance_id.to_string(),
        workflow_id: workflow_id.to_string(),
        workflow_name: wf_meta
            .map(|w| w.name.clone())
            .unwrap_or_else(|| workflow_id.to_string()),
        space_id: wf_meta.and_then(|w| w.space_id.clone()),
        space_path: scope_data
            .tree
            .path_below(eff_space, &scope_data.tree.top.id),
        started_by: "trigger".to_string(),
        started_by_user: None,
        started_at,
        duration_ms: Some(
            Utc::now()
                .signed_duration_since(started_at)
                .num_milliseconds()
                .max(0),
        ),
        status: RunStatus::Failed,
        status_text: Some(reason.to_string()),
        decision_id: None,
        run_label,
    };
    bus.publish(
        tenant_id,
        LiveBusEventPayload::RunChanged { run, scope_ctx },
    )
    .await;
}

pub(crate) async fn publish_run_lifecycle(
    pool: &PgPool,
    runtime_client: Option<&RuntimeClient>,
    engine: Option<&dyn Engine>,
    bus: &LiveEventBus,
    tenant_id: &str,
    instance_id: &str,
    is_started: bool,
) {
    let Some(client) = runtime_client else {
        return;
    };
    let Ok(info) = client.get_instance_info(instance_id).await else {
        return;
    };
    if info.tenant_id != tenant_id {
        return;
    }
    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let Ok(scope_data) = space_service.load_run_scope_data(tenant_id).await else {
        return;
    };

    let mut dto = runtara_info_to_dto(info);
    let ids = vec![instance_id.to_string()];
    if let Ok(mut decisions) = client
        .open_decision_ids_for_instances(tenant_id, &ids)
        .await
    {
        dto.decision_id = decisions.remove(instance_id);
    }
    let outbox = ExecutionOutbox::new(pool.clone());
    if let Ok(mut sources) = outbox.request_sources_for_instances(tenant_id, &ids).await {
        let (started_by, user) = sources
            .remove(instance_id)
            .unwrap_or_else(|| ("manual".to_string(), None));
        dto.started_by = if dto.parent_instance_id.is_some() {
            Some("child_run".to_string())
        } else {
            Some(started_by)
        };
        dto.started_by_user = user;
    }
    if dto.status_text.is_none() {
        let disp = workflow_instance_display_status(&dto);
        dto.status_text = format_status_text(
            disp,
            dto.error.as_deref(),
            dto.suspension_reason,
            dto.failed_step,
            dto.retried_from_step,
        );
    }

    let workflow_id = dto.workflow_id.clone();
    let wf_meta = scope_data.workflows.get(&workflow_id);
    let eff_space = wf_meta
        .map(|w| w.effective_space_id.as_str())
        .unwrap_or(&scope_data.tree.top.id);
    let tags = wf_meta.map(|w| w.tags.as_slice()).unwrap_or(&[]);
    let (scope_ctx, _) = build_scope_match_and_paths(&scope_data.tree, eff_space, tags, None, &[]);
    let run = dto_to_run_summary(dto, &scope_data, &scope_data.tree.top.id);

    let payload = if is_started {
        LiveBusEventPayload::RunStarted { run, scope_ctx }
    } else {
        LiveBusEventPayload::RunChanged { run, scope_ctx }
    };
    bus.publish(tenant_id, payload).await;

    if let Some(engine) = engine
        && !workflow_id.is_empty()
    {
        publish_workflow_changed(pool, engine, bus, tenant_id, &workflow_id, None, &[], &[]).await;
    }
}

async fn build_run_steps_with_runtime_client(
    client: &RuntimeClient,
    engine: Option<&dyn Engine>,
    pool: &PgPool,
    tenant_id: &str,
    instance_id: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let instance_info = client
        .get_instance_info(instance_id)
        .await
        .map_err(|e| e.to_string())?;
    if instance_info.tenant_id != tenant_id {
        return Err("Instance not found".to_string());
    }
    let (workflow_id, parsed_ver) =
        crate::workers::runtara_dto::parse_image_id(&instance_info.image_name);
    let wf_repo = crate::api::repositories::workflows::WorkflowRepository::new(pool.clone());
    let version = if parsed_ver > 0 {
        parsed_ver
    } else if !workflow_id.is_empty() {
        wf_repo
            .get_latest_version(tenant_id, &workflow_id)
            .await
            .ok()
            .flatten()
            .unwrap_or(0)
    } else {
        0
    };
    let (def, lisp) = if version > 0 && !workflow_id.is_empty() {
        wf_repo
            .get_definition_with_lisp(tenant_id, &workflow_id, version)
            .await
            .ok()
            .flatten()
            .map(|(d, l)| (Some(d), l))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };
    const PAGE_SIZE: u32 = 1000;
    const MAX_PAGES: usize = 1000;
    let mut runtime_summaries = Vec::new();
    let mut offset = 0u32;
    for _ in 0..MAX_PAGES {
        let opts = crate::runtime_types::ListStepSummariesOptions::new()
            .with_limit(PAGE_SIZE)
            .with_offset(offset)
            .with_sort_order(crate::runtime_types::StepSortOrder::Asc);
        let page = client
            .list_step_summaries(instance_id, Some(opts))
            .await
            .map_err(|e| e.to_string())?;
        let count = page.steps.len();
        let total = page.total_count as usize;
        runtime_summaries.extend(page.steps);
        if count == 0 || count < PAGE_SIZE as usize || runtime_summaries.len() >= total {
            break;
        }
        offset = offset.saturating_add(PAGE_SIZE);
    }
    let archived_attempts = client
        .list_step_attempts(tenant_id, instance_id)
        .await
        .unwrap_or_default();
    let has_scoped = runtime_summaries.iter().any(|s| s.scope_id.is_some())
        || archived_attempts.iter().any(|a| a.scope_id.is_some());
    let ancestry: Option<ScopeAncestry> = if has_scoped {
        let mut scope_events = Vec::new();
        for subtype in ["scope_enter", "scope_exit"] {
            let mut ev_offset = 0u32;
            for _ in 0..20 {
                let opts = crate::runtime_types::ListEventsOptions {
                    subtype: Some(subtype.to_string()),
                    limit: Some(PAGE_SIZE),
                    offset: Some(ev_offset),
                    sort_order: Some(crate::runtime_types::EventSortOrder::Asc),
                    ..Default::default()
                };
                let Ok(page) = client.list_events(instance_id, Some(opts)).await else {
                    break;
                };
                let count = page.events.len();
                let total = page.total_count as usize;
                scope_events.extend(page.events);
                if count == 0 || count < PAGE_SIZE as usize || total <= ev_offset as usize + count {
                    break;
                }
                ev_offset = ev_offset.saturating_add(PAGE_SIZE);
            }
        }
        Some(build_scope_ancestry_from_events(&scope_events))
    } else {
        None
    };
    let conn_titles: std::collections::HashMap<String, String> = match engine {
        Some(eng) => eng
            .tenant_connections(tenant_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.id, c.title))
            .collect(),
        None => std::collections::HashMap::new(),
    };
    Ok(assemble_run_steps_from_parts_with_ancestry(
        instance_info.status,
        instance_info.retried_at,
        instance_info.retried_from_step,
        def.as_ref(),
        lisp.as_deref(),
        runtime_summaries,
        archived_attempts,
        &conn_titles,
        ancestry.as_ref(),
    ))
}

pub(crate) async fn publish_run_step(
    pool: &PgPool,
    runtime_client: Option<&RuntimeClient>,
    engine: Option<&dyn Engine>,
    bus: &LiveEventBus,
    tenant_id: &str,
    instance_id: &str,
    step_id: Option<&str>,
) {
    let Some(client) = runtime_client else {
        return;
    };
    let Ok(steps) =
        build_run_steps_with_runtime_client(client, engine, pool, tenant_id, instance_id).await
    else {
        return;
    };
    for step in steps {
        let matches = match step_id {
            Some(target) => step.get("stepId").and_then(|v| v.as_str()) == Some(target),
            None => true,
        };
        if matches {
            bus.publish(
                tenant_id,
                LiveBusEventPayload::RunStep {
                    run_id: instance_id.to_string(),
                    step,
                },
            )
            .await;
        }
    }
}

pub(crate) async fn publish_decision_by_id(
    pool: &PgPool,
    runtime_client: Option<&RuntimeClient>,
    bus: &LiveEventBus,
    tenant_id: &str,
    request_id: &str,
    answered: bool,
) {
    let Some(client) = runtime_client else {
        return;
    };
    let Ok(Some(row)) = client.get_decision_source(tenant_id, request_id).await else {
        return;
    };
    let proj_ctx = DecisionProjectionContext::load(pool, tenant_id, "").await;
    let decision = build_decision_from_source(&proj_ctx, &row, None);
    let payload = if answered {
        LiveBusEventPayload::DecisionAnswered { decision }
    } else {
        LiveBusEventPayload::DecisionCreated { decision }
    };
    bus.publish(tenant_id, payload).await;
}

pub(crate) async fn publish_open_decisions_for_instance(
    pool: &PgPool,
    runtime_client: Option<&RuntimeClient>,
    bus: &LiveEventBus,
    tenant_id: &str,
    instance_id: &str,
) {
    let Some(client) = runtime_client else {
        return;
    };
    let Ok(rows) = client.list_decision_sources(tenant_id, false).await else {
        return;
    };
    let matching: Vec<_> = rows
        .into_iter()
        .filter(|r| r.instance_id == instance_id)
        .collect();
    if matching.is_empty() {
        return;
    }
    let proj_ctx = DecisionProjectionContext::load(pool, tenant_id, "").await;
    for row in matching {
        let decision = build_decision_from_source(&proj_ctx, &row, None);
        bus.publish(tenant_id, LiveBusEventPayload::DecisionCreated { decision })
            .await;
    }
    publish_waiting_count(pool, Some(client), bus, tenant_id).await;
}

pub(crate) async fn publish_waiting_count(
    pool: &PgPool,
    runtime_client: Option<&RuntimeClient>,
    bus: &LiveEventBus,
    tenant_id: &str,
) {
    let Some(client) = runtime_client else {
        return;
    };
    let Ok(rows) = client.list_decision_sources(tenant_id, false).await else {
        return;
    };
    let now = Utc::now();
    let proj_ctx = DecisionProjectionContext::load(pool, tenant_id, "").await;
    let mut unassigned = 0u64;
    let mut by_person: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_team: BTreeMap<String, u64> = BTreeMap::new();
    for row in &rows {
        if !row.is_active_open(now) {
            continue;
        }
        let decision = build_decision_from_source(&proj_ctx, row, None);
        match decision.assignee {
            None => unassigned += 1,
            Some(DecisionAssigneeDto::Person { person_id, .. }) => {
                *by_person.entry(person_id).or_default() += 1;
            }
            Some(DecisionAssigneeDto::Team { team_id, .. }) => {
                *by_team.entry(team_id).or_default() += 1;
            }
        }
    }
    bus.publish(
        tenant_id,
        LiveBusEventPayload::WaitingCount {
            snapshot: WaitingCountSnapshot {
                unassigned,
                by_person,
                by_team,
            },
        },
    )
    .await;
}
