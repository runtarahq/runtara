//! Child workflow loading for EmbedWorkflow step compilation
//!
//! This module provides utilities to recursively load child workflows from the database,
//! resolve version strings, and detect circular dependencies.

use sqlx::PgPool;
use std::collections::{HashMap, HashSet};

use runtara_workflows::dependency_analysis::{DependencyGraph, WorkflowReference, resolve_version};

/// Builds a workflow reference key for deduplication: "workflow_id::version"
fn workflow_ref_key(workflow_id: &str, version: i32) -> String {
    format!("{}::{}", workflow_id, version)
}

/// Information about a Lisp DSL 4.0 child workflow to be embedded.
#[derive(Debug, Clone)]
pub struct LispChildWorkflowInfo {
    pub step_id: String,
    pub workflow_ref: WorkflowReference,
    pub lisp_source: String,
    pub version_requested: String,
}

/// Recursively load all embedded Lisp child workflows from the database (strict: errors on
/// missing child, missing `lisp_source`, unresolvable version, or cycle).
pub async fn load_lisp_child_workflows(
    pool: &PgPool,
    tenant_id: &str,
    parent_workflow_id: &str,
    parent_version: i32,
    parent_wf: &runtara_lisp::ast::LispWorkflow,
) -> Result<Vec<LispChildWorkflowInfo>, String> {
    let mut children = Vec::new();
    let mut loaded: HashSet<String> = HashSet::new();
    let mut cache: HashMap<String, (String, String)> = HashMap::new();
    let mut dep_graph = DependencyGraph::new();
    let parent_ref = WorkflowReference {
        workflow_id: parent_workflow_id.to_string(),
        version: parent_version,
    };

    let mut queue: Vec<(WorkflowReference, runtara_lisp::ast::LispWorkflow)> =
        vec![(parent_ref.clone(), parent_wf.clone())];

    while let Some((cur_ref, cur_wf)) = queue.pop() {
        for embed in runtara_dsl::lisp_steps::summary::collect_embed_steps(&cur_wf) {
            let (child_src, version_req, child_ref) = load_or_get_cached_lisp_workflow(
                pool,
                tenant_id,
                &embed.child_workflow_id,
                &embed.version_requested,
                &embed.step_id,
                &mut cache,
            )
            .await?;
            dep_graph.add_edge(cur_ref.clone(), child_ref.clone());
            children.push(LispChildWorkflowInfo {
                step_id: embed.step_id.clone(),
                workflow_ref: child_ref.clone(),
                lisp_source: child_src.clone(),
                version_requested: version_req,
            });
            let key = workflow_ref_key(&child_ref.workflow_id, child_ref.version);
            if loaded.insert(key) {
                let parsed = runtara_dsl::lisp_steps::parse_workflow(&child_src).map_err(|d| {
                    format!(
                        "Child workflow '{}' Lisp parse error: {d}",
                        child_ref.workflow_id
                    )
                })?;
                queue.push((child_ref, parsed));
            }
        }
    }

    if let Err(cycle) = dep_graph.detect_cycles(&parent_ref) {
        return Err(DependencyGraph::format_cycle_error(&cycle));
    }
    Ok(children)
}

/// Load the Lisp child-workflow closure for validation (skips missing children so closure
/// validation reports all problems in one pass; DB errors still propagate).
pub async fn load_lisp_child_workflows_for_validation(
    pool: &PgPool,
    tenant_id: &str,
    parent_wf: &runtara_lisp::ast::LispWorkflow,
) -> Result<Vec<LispChildWorkflowInfo>, String> {
    let mut children = Vec::new();
    let mut loaded: HashSet<String> = HashSet::new();
    let mut cache: HashMap<String, (String, String)> = HashMap::new();
    let mut pending: Vec<runtara_lisp::ast::LispWorkflow> = vec![parent_wf.clone()];

    while let Some(wf) = pending.pop() {
        for embed in runtara_dsl::lisp_steps::summary::collect_embed_steps(&wf) {
            match load_or_get_cached_lisp_workflow(
                pool,
                tenant_id,
                &embed.child_workflow_id,
                &embed.version_requested,
                &embed.step_id,
                &mut cache,
            )
            .await
            {
                Ok((child_src, version_req, child_ref)) => {
                    children.push(LispChildWorkflowInfo {
                        step_id: embed.step_id.clone(),
                        workflow_ref: child_ref.clone(),
                        lisp_source: child_src.clone(),
                        version_requested: version_req,
                    });
                    let key = workflow_ref_key(&child_ref.workflow_id, child_ref.version);
                    if loaded.insert(key)
                        && let Ok(parsed) = runtara_dsl::lisp_steps::parse_workflow(&child_src)
                    {
                        pending.push(parsed);
                    }
                }
                Err(e) if e.starts_with("Database error") => return Err(e),
                Err(_) => {}
            }
        }
    }
    Ok(children)
}

async fn load_or_get_cached_lisp_workflow(
    pool: &PgPool,
    tenant_id: &str,
    child_workflow_id: &str,
    version_requested: &str,
    step_id: &str,
    cache: &mut HashMap<String, (String, String)>,
) -> Result<(String, String, WorkflowReference), String> {
    let workflow = sqlx::query!(
        r#"
        SELECT latest_version, current_version
        FROM workflows
        WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
        "#,
        tenant_id,
        child_workflow_id
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        format!(
            "Database error loading child workflow '{}': {}",
            child_workflow_id, e
        )
    })?
    .ok_or_else(|| {
        format!(
            "EmbedWorkflow step '{}': child workflow '{}' not found",
            step_id, child_workflow_id
        )
    })?;

    let latest_version = workflow.latest_version.ok_or_else(|| {
        format!(
            "EmbedWorkflow step '{}': child workflow '{}' has no latest_version",
            step_id, child_workflow_id
        )
    })?;
    let resolved_version =
        resolve_version(version_requested, latest_version, workflow.current_version)?;
    let key = workflow_ref_key(child_workflow_id, resolved_version);

    if let Some((src, ver_req)) = cache.get(&key) {
        return Ok((
            src.clone(),
            ver_req.clone(),
            WorkflowReference {
                workflow_id: child_workflow_id.to_string(),
                version: resolved_version,
            },
        ));
    }

    let row: Option<(Option<String>,)> = sqlx::query_as(
        r#"
        SELECT lisp_source
        FROM workflow_definitions
        WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
        "#,
    )
    .bind(tenant_id)
    .bind(child_workflow_id)
    .bind(resolved_version)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        format!(
            "Database error loading child workflow '{}' version {} lisp_source: {}",
            child_workflow_id, resolved_version, e
        )
    })?;

    let lisp_source = row.and_then(|(s,)| s).ok_or_else(|| {
        format!(
            "EmbedWorkflow step '{}': child workflow '{}' version {} has no Lisp source",
            step_id, child_workflow_id, resolved_version
        )
    })?;

    cache.insert(key, (lisp_source.clone(), version_requested.to_string()));
    Ok((
        lisp_source,
        version_requested.to_string(),
        WorkflowReference {
            workflow_id: child_workflow_id.to_string(),
            version: resolved_version,
        },
    ))
}
