//! Workflow Service
//!
//! Business logic for workflow management
//! Handles validation, orchestration, and error mapping

use crate::api::dto::workflows::*;
use crate::api::repositories::workflows::{
    LispSaveOutcome, LispSaveTarget, SourceBase, StoredLispSource, WorkflowRepository,
};
use crate::api::utils::pagination::normalize_page;
use crate::api::utils::validation::is_valid_identifier;
use crate::types::{DEFAULT_MEMORY_MB, MAX_MEMORY_MB};

/// A workflow's memory must be a whole number of MiB from 1 to
/// [`MAX_MEMORY_MB`]; compiling checks it against the workflow's floor.
fn validate_memory_mb(memory_mb: Option<u32>) -> Result<(), ServiceError> {
    match memory_mb {
        Some(mb) if mb == 0 || mb > MAX_MEMORY_MB => Err(ServiceError::ValidationError(format!(
            "memoryMb must be between 1 and {MAX_MEMORY_MB} MiB"
        ))),
        _ => Ok(()),
    }
}
use crate::engine::Engine;
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_workflows::validation::validate_workflow;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

/// The most source a workflow may have.
pub const MAX_LISP_SOURCE_BYTES: usize = 256 * 1024;

/// Sources are stored with LF line ends; CRLF in a write becomes LF.
pub fn normalize_lisp_source(source: &str) -> String {
    source.replace("\r\n", "\n")
}

/// A source that passed the gate.
pub struct ValidatedLisp {
    pub wf: runtara_lisp::ast::LispWorkflow,
    pub metadata_def: Value,
    /// Warnings as text, as the REST routes have always returned them.
    pub warnings: Vec<String>,
    /// The same warnings with code, position and excerpt.
    pub warning_details: Vec<ValidationErrorDto>,
}

/// A stored version that no longer matches a writer's base.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceConflict {
    pub version: i32,
    pub checksum: String,
    pub source: String,
}

/// The result of [`WorkflowService::save_lisp_source`].
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceSaveResult {
    /// The version written (with `check_only`, the latest).
    pub version: i32,
    /// Whether the write made a new version.
    pub created_version: bool,
    /// The checksum of the source as saved (or as it would be saved).
    pub checksum: String,
    /// Warnings, with position and excerpt.
    pub warnings: Vec<ValidationErrorDto>,
    /// False for `check_only`.
    pub saved: bool,
}

struct SavedLisp {
    version: i32,
    created: bool,
    checksum: String,
}

pub struct WorkflowService {
    repository: Arc<WorkflowRepository>,
    /// Asked which connections a tenant has, and to take down the webhooks
    /// of a deleted workflow's triggers. `None` for work that asks neither.
    engine: Option<Arc<dyn Engine>>,
    /// Snapshot of every agent the runtime can route to. Validators read
    /// this instead of the statically-linked `runtara_agents::registry`,
    /// so the service-side view matches what the dispatcher loaded.
    agent_catalog: Arc<AgentCatalog>,
}

/// Validate a folder path for workflows.
/// Valid paths must:
/// - Start with '/'
/// - End with '/'
/// - Not contain empty segments ('//')
/// - Not contain '.' or '..' segments
/// - Be at most 512 characters
fn validate_path(path: &str) -> Result<(), ServiceError> {
    if path.len() > 512 {
        return Err(ServiceError::ValidationError(
            "Path must be at most 512 characters".to_string(),
        ));
    }

    if !path.starts_with('/') {
        return Err(ServiceError::ValidationError(
            "Path must start with '/'".to_string(),
        ));
    }

    if !path.ends_with('/') {
        return Err(ServiceError::ValidationError(
            "Path must end with '/'".to_string(),
        ));
    }

    // Check for empty segments (consecutive slashes)
    if path.contains("//") {
        return Err(ServiceError::ValidationError(
            "Path cannot contain empty segments ('//')".to_string(),
        ));
    }

    // Check for '.' or '..' segments
    for segment in path.split('/') {
        if segment == "." || segment == ".." {
            return Err(ServiceError::ValidationError(
                "Path cannot contain '.' or '..' segments".to_string(),
            ));
        }
    }

    Ok(())
}

/// Validate that `definition` is a JSON object with a non-empty, ≤255-char `name`.
/// Returns specific errors so callers see what's actually wrong instead of the
/// historical catch-all "non-empty 'name' field" message.
pub(crate) fn validate_execution_graph_name(definition: &Value) -> Result<(), ServiceError> {
    let object = definition.as_object().ok_or_else(|| {
        ServiceError::ValidationError(format!(
            "executionGraph must be a JSON object, got {}. Some MCP clients stringify large arguments — pass the graph as an object, not a JSON-encoded string.",
            json_value_kind(definition)
        ))
    })?;
    let Some(name_value) = object.get("name") else {
        return Err(ServiceError::ValidationError(
            "Execution graph must contain a non-empty 'name' field".to_string(),
        ));
    };
    let name = name_value.as_str().ok_or_else(|| {
        ServiceError::ValidationError(format!(
            "Execution graph 'name' must be a string, got {}",
            json_value_kind(name_value)
        ))
    })?;
    if name.trim().is_empty() {
        return Err(ServiceError::ValidationError(
            "Execution graph must contain a non-empty 'name' field".to_string(),
        ));
    }
    if name.len() > 255 {
        return Err(ServiceError::ValidationError(
            "Workflow name cannot exceed 255 characters".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_execution_timeout(definition: &Value) -> Result<(), ServiceError> {
    crate::config::execution_timeout_policy()
        .timeout_from_definition(definition)
        .map(|_| ())
        .map_err(|error| {
            ServiceError::ValidationError(format!("Invalid executionTimeoutSeconds: {error}"))
        })
}

/// A Lisp source's `:execution-timeout-ms` against this server's limit, refused in the
/// source's own terms: the option it wrote, in milliseconds, and what to use instead.
pub(crate) fn validate_lisp_execution_timeout(
    wf: &runtara_lisp::ast::LispWorkflow,
) -> Result<(), ServiceError> {
    use runtara_environment::execution_timeout::ExecutionTimeoutError;
    crate::config::execution_timeout_policy()
        .timeout_from_definition(&runtara_dsl::lisp_steps::summary::metadata_summary_json(
            &wf,
        ))
        .map(|_| ())
        .map_err(|error| {
            let written = runtara_dsl::lisp_steps::settings::read_settings(wf)
                .ok()
                .and_then(|settings| settings.execution_timeout_ms)
                .unwrap_or(0);
            ServiceError::ValidationError(match error {
                ExecutionTimeoutError::ExceedsMaximum {
                    maximum_seconds, ..
                } => format!(
                    "`:execution-timeout-ms` {written} is over this server's limit of {} ms. It \
                     bounds the time a run spends working; time parked in a wait or a delay does \
                     not count. Keep `:execution-timeout-ms` for the working time, and bound a \
                     run that waits longer with `:max-lifetime` (e.g. \"3d\").",
                    u64::from(maximum_seconds) * 1000
                ),
                other => format!("`:execution-timeout-ms` {written}: {other}"),
            })
        })
}

pub(crate) fn validate_description_length(definition: &Value) -> Result<(), ServiceError> {
    match definition.get("description").and_then(|v| v.as_str()) {
        Some(description) if description.len() > 1000 => Err(ServiceError::ValidationError(
            "Workflow description cannot exceed 1000 characters".to_string(),
        )),
        _ => Ok(()),
    }
}

/// The connection problems saving rejects `workflow` for: each connection a
/// step pins that the tenant does not have, with the tenant's candidate
/// connections in the message. The tenant's connections are listed only when
/// the workflow pins one.
pub(crate) async fn tenant_connection_issues(
    engine: &dyn Engine,
    tenant_id: &str,
    workflow: &runtara_dsl::Workflow,
    catalog: &AgentCatalog,
) -> Result<Vec<crate::api::utils::reference_validation::ValidationIssue>, ServiceError> {
    use crate::api::utils::connection_validation::{
        ConnectionRef, extract_connection_ids, validate_connections_with_candidates,
    };
    if extract_connection_ids(workflow).is_empty() {
        return Ok(Vec::new());
    }
    let tenant_refs: Vec<ConnectionRef> =
        engine.tenant_connections(tenant_id).await.map_err(|e| {
            ServiceError::DatabaseError(format!("Failed to validate connections: {}", e))
        })?;
    Ok(validate_connections_with_candidates(
        workflow,
        &tenant_refs,
        catalog,
    ))
}

fn json_value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl WorkflowService {
    pub fn new(
        repository: Arc<WorkflowRepository>,
        engine: Arc<dyn Engine>,
        agent_catalog: Arc<AgentCatalog>,
    ) -> Self {
        Self {
            repository,
            engine: Some(engine),
            agent_catalog,
        }
    }

    /// For work on workflows' own records that asks the engine nothing, such
    /// as what is done to them when the server starts.
    pub fn without_engine(
        repository: Arc<WorkflowRepository>,
        agent_catalog: Arc<AgentCatalog>,
    ) -> Self {
        Self {
            repository,
            engine: None,
            agent_catalog,
        }
    }

    /// Has the engine forget what a version was compiled to, after its
    /// definition was changed in place. The record of compilations is the
    /// engine's; until it is forgotten it is stale by its checksum, and is
    /// not run from.
    async fn forget_compiled(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<(), ServiceError> {
        let Some(engine) = &self.engine else {
            return Ok(());
        };
        engine
            .invalidate_compilation(tenant_id, workflow_id, version)
            .await
            .map_err(|error| {
                ServiceError::DatabaseError(format!(
                    "Failed to invalidate the compiled artifact: {error}"
                ))
            })
    }

    fn engine(&self) -> Result<&dyn Engine, ServiceError> {
        self.engine.as_deref().ok_or_else(|| {
            ServiceError::DatabaseError(
                "Failed to validate connections: no engine to ask".to_owned(),
            )
        })
    }

    /// Create a new workflow with metadata
    /// Note: name/description are stored in the execution graph, not in the workflows table
    #[allow(clippy::too_many_arguments)]
    pub async fn create_workflow(
        &self,
        tenant_id: &str,
        name: String,
        description: String,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
        created_by: &str,
        requested_slug: Option<String>,
        path: Option<String>,
        space_id: Option<String>,
        tags: Vec<String>,
        lisp_source: Option<String>,
        layout_sidecar: Option<Value>,
    ) -> Result<WorkflowDto, ServiceError> {
        validate_memory_mb(memory_mb)?;

        // Validation: name should not be empty
        if name.trim().is_empty() {
            return Err(ServiceError::ValidationError(
                "Workflow name cannot be empty".to_string(),
            ));
        }

        // Validation: name length
        if name.len() > 255 {
            return Err(ServiceError::ValidationError(
                "Workflow name cannot exceed 255 characters".to_string(),
            ));
        }

        // Validation: description length
        if description.len() > 1000 {
            return Err(ServiceError::ValidationError(
                "Workflow description cannot exceed 1000 characters".to_string(),
            ));
        }

        // Folder to create in; same rules as move_workflow.
        let path = path.unwrap_or_else(|| "/".to_string());
        validate_path(&path)?;

        // Count-before-create against `maxWorkflows`. Counts non-deleted
        // workflow rows for this tenant.
        let snapshot = crate::config::entitlements_for(tenant_id);
        if let Some(cap) = snapshot.limits.max_workflows {
            let current: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM workflows WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .fetch_one(self.repository.pool())
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to enforce workflow limit: {}", e))
            })?;
            crate::middleware::entitlement::limit_decision(
                current as u64,
                Some(cap),
                "maxWorkflows",
            )
            .map_err(ServiceError::EntitlementDenied)?;
        }

        // Generate new workflow ID
        let workflow_id = Uuid::new_v4().to_string();

        // Source for the first version passes the gate an update's does, before anything is
        // written: a refused source creates no workflow.
        let first_source = match lisp_source {
            Some(source) => {
                let source = normalize_lisp_source(&source);
                let validated = self
                    .validate_lisp_source(tenant_id, &workflow_id, &source, layout_sidecar.as_ref())
                    .await?;
                Some((source, validated))
            }
            None => None,
        };

        // Resolve the slug: a supplied one is validated + must be free; an
        // auto-derived one disambiguates on collision instead of failing.
        let slug = self
            .resolve_new_slug(tenant_id, requested_slug, &name, &workflow_id)
            .await?;

        // Create workflow metadata entry (name/description are now in execution graph)
        let (created_at, updated_at) = self
            .repository
            .create_with_placement(
                tenant_id,
                &workflow_id,
                Some(created_by),
                &slug,
                &path,
                space_id.as_deref(),
                &tags,
            )
            .await
            .map_err(map_slug_db_error)?;

        let memory_mb = memory_mb.unwrap_or(DEFAULT_MEMORY_MB);

        // Use provided track_events or default to true
        let track_events = track_events.unwrap_or(true);

        // Create initial empty version (version 1) with name/description embedded in execution graph
        self.repository
            .create_initial_version(
                tenant_id,
                &workflow_id,
                &name,
                &description,
                memory_mb,
                track_events,
            )
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        if let Some((source, validated)) = first_source {
            self.save_checked(
                tenant_id,
                &workflow_id,
                LispSaveTarget::InPlace(1),
                None,
                &validated.metadata_def,
                &source,
                layout_sidecar.as_ref(),
                None,
                None,
            )
            .await?;
            return self.get_workflow(tenant_id, &workflow_id, Some(1)).await;
        }

        // Build and return WorkflowDto with empty graph containing name/description
        // execution_timeout is now stored in executionGraph, so it's None for new workflows
        Ok(WorkflowDto {
            id: workflow_id,
            created: created_at.to_rfc3339(),
            updated: updated_at.to_rfc3339(),
            started: None,
            finished: None,
            execution_time: None,
            execution_timeout: None,
            name: name.clone(),
            description: description.clone(),
            execution_graph: serde_json::json!({
                "name": name,
                "description": description,
                "steps": {},
                "executionPlan": [],
                "inputSchema": {},
                "outputSchema": {}
            }),
            lisp_source: None,
            layout_sidecar: None,
            input_schema: serde_json::json!({}),
            output_schema: serde_json::json!({}),
            state_schema: serde_json::json!({}),
            variables: serde_json::json!({}),
            current_version_number: 1,
            last_version_number: 1,
            memory_mb,
            track_events,
            notes: Vec::new(), // Empty notes for new workflow
            path,
            slug: Some(slug),
            // A new workflow's graph has no steps at all, so nothing waits yet.
            supports_chat: false,
            space_id,
            tags,
        })
    }

    /// Resolve the slug for a NEW workflow row. A user-supplied slug is
    /// validated and must be free (reserved/taken → error); an auto-derived
    /// slug never fails the create — collisions get a deterministic
    /// `-<hex-of-workflow-id>` disambiguator.
    async fn resolve_new_slug(
        &self,
        tenant_id: &str,
        requested: Option<String>,
        name: &str,
        workflow_id: &str,
    ) -> Result<String, ServiceError> {
        use runtara_dsl::agent_meta::{WORKFLOW_SLUG_MAX_LEN, generate_workflow_slug};

        if let Some(raw) = requested {
            let slug = raw.trim().to_string();
            self.ensure_slug_available(tenant_id, &slug).await?;
            return Ok(slug);
        }

        let slug = generate_workflow_slug(name, workflow_id);
        if !self.slug_taken_or_reserved(tenant_id, &slug).await? {
            return Ok(slug);
        }
        // Deterministic disambiguation: append hex of the workflow id, keeping
        // within the length cap. 4 hex chars, then 8 if a tenant is unlucky.
        let hex: String = workflow_id
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        for take in [4usize, 8] {
            let suffix = &hex[..take.min(hex.len())];
            let mut base = slug.clone();
            base.truncate(WORKFLOW_SLUG_MAX_LEN.saturating_sub(suffix.len() + 1));
            while base.ends_with('-') {
                base.pop();
            }
            let candidate = format!("{base}-{suffix}");
            if !self.slug_taken_or_reserved(tenant_id, &candidate).await? {
                return Ok(candidate);
            }
        }
        Err(ServiceError::Conflict(format!(
            "Could not derive a unique slug for workflow '{name}'; supply one explicitly"
        )))
    }

    /// Validate a user-supplied slug and error if it is reserved or taken.
    async fn ensure_slug_available(&self, tenant_id: &str, slug: &str) -> Result<(), ServiceError> {
        use runtara_dsl::agent_meta::validate_workflow_slug;
        validate_workflow_slug(slug)
            .map_err(|e| ServiceError::ValidationError(format!("Invalid slug: {e}")))?;
        if self.slug_reserved(slug) {
            return Err(ServiceError::Conflict(format!(
                "Slug '{slug}' collides with a native agent id"
            )));
        }
        if let Some((holder, deleted)) = self
            .repository
            .slug_holder(tenant_id, slug)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
        {
            return Err(slug_conflict(slug, &holder, deleted));
        }
        Ok(())
    }

    fn slug_reserved(&self, slug: &str) -> bool {
        use runtara_dsl::agent_meta::canonical_agent_id;
        // A slug that folds onto a live native agent id would collide with the
        // real `runtara:agent-<id>` package at composition time; the legacy
        // "workflow-agent" placeholder stays reserved too.
        let canonical = canonical_agent_id(slug);
        canonical == "workflow-agent"
            || crate::workflow_agents::folds_onto_reserved_agent(&canonical)
            || self.agent_catalog.has_agent(&canonical)
    }

    /// Boot check: workflows whose slug folds onto a reserved built-in id
    /// (`control`) predate the reservation. Each is logged; the catalog
    /// overlay already excludes its published agent and `stage` refuses to
    /// republish it, so the owner must pick a new slug. Returns how many.
    pub async fn warn_reserved_slug_collisions(&self) -> Result<usize, ServiceError> {
        let collisions = self
            .repository
            .list_slugs_folding_onto(&[runtara_dsl::agent_meta::CONTROL_AGENT_ID])
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;
        for (tenant_id, workflow_id, slug) in &collisions {
            tracing::warn!(
                %tenant_id,
                %workflow_id,
                %slug,
                "workflow slug collides with a reserved built-in agent id; its workflow-agent is excluded until the slug changes"
            );
        }
        Ok(collisions.len())
    }

    async fn slug_taken_or_reserved(
        &self,
        tenant_id: &str,
        slug: &str,
    ) -> Result<bool, ServiceError> {
        if self.slug_reserved(slug) {
            return Ok(true);
        }
        self.repository
            .slug_exists(tenant_id, slug)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))
    }

    /// Startup backfill: derive slugs for rows created before the slug column
    /// existed. Idempotent (guarded by `slug IS NULL`); per-row failures are
    /// logged and skipped so a bad legacy row never bricks boot. Returns the
    /// number of rows filled.
    pub async fn backfill_workflow_slugs(&self) -> Result<usize, ServiceError> {
        let missing = self
            .repository
            .list_missing_slugs()
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;
        let mut filled = 0usize;
        for (tenant_id, workflow_id, name) in missing {
            let name = name.unwrap_or_default();
            let slug = match self
                .resolve_new_slug(&tenant_id, None, &name, &workflow_id)
                .await
            {
                Ok(slug) => slug,
                Err(e) => {
                    tracing::warn!(%tenant_id, %workflow_id, error = %e, "slug backfill: could not derive slug");
                    continue;
                }
            };
            match self
                .repository
                .set_slug(&tenant_id, &workflow_id, &slug)
                .await
            {
                Ok(true) => filled += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(%tenant_id, %workflow_id, %slug, error = %e, "slug backfill: write failed");
                }
            }
        }
        Ok(filled)
    }

    /// Update a workflow's slug (identity-level; always allowed — a parent
    /// that composed `agent-<oldslug>` keeps that pin until it recompiles).
    pub async fn update_workflow_slug(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        slug: &str,
    ) -> Result<String, ServiceError> {
        let slug = slug.trim();
        // Editing to the workflow's own current slug is a no-op, not a conflict.
        if let Some(current) = self
            .repository
            .get_slug(tenant_id, workflow_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            && current == slug
        {
            return Ok(current);
        }
        self.ensure_slug_available(tenant_id, slug).await?;
        let updated = self
            .repository
            .set_slug(tenant_id, workflow_id, slug)
            .await
            .map_err(map_slug_db_error)?;
        if !updated {
            return Err(ServiceError::NotFound(format!(
                "Workflow {workflow_id} not found"
            )));
        }
        Ok(slug.to_string())
    }

    /// List workflows with pagination and optional folder filtering
    ///
    /// # Arguments
    /// * `page` - 0-based page number; page 0 is the first page.
    /// * `path` - Optional folder path to filter by. If None, returns all workflows (backward compatible).
    /// * `recursive` - If true and path is provided, includes workflows in subfolders.
    pub async fn list_workflows(
        &self,
        tenant_id: &str,
        page: i32,
        page_size: i32,
        path: Option<&str>,
        recursive: bool,
        search: Option<&str>,
    ) -> Result<(Vec<WorkflowDto>, i64, i32, i32), ServiceError> {
        // Validate path if provided
        if let Some(p) = path {
            validate_path(p)?;
        }

        // Normalize page/page_size (allow 1..=200 per R2 list spec)
        let normalized_page = normalize_page(Some(page));
        let normalized_page_size = page_size.clamp(1, 200);

        // Call repository
        let (workflows, total) = self
            .repository
            .list(
                tenant_id,
                normalized_page,
                normalized_page_size,
                path,
                recursive,
                search,
            )
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        Ok((workflows, total, normalized_page, normalized_page_size))
    }

    /// Get a workflow by ID and optional version
    pub async fn get_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<WorkflowDto, ServiceError> {
        // Call repository
        let workflow = self
            .repository
            .get_by_id(tenant_id, workflow_id, version)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            .ok_or_else(|| ServiceError::NotFound("Workflow not found".to_string()))?;

        Ok(workflow)
    }

    /// List all versions of a workflow
    pub async fn list_versions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Vec<WorkflowVersionInfoDto>, ServiceError> {
        // Check if workflow exists
        let exists = self
            .repository
            .exists(tenant_id, workflow_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        if !exists {
            return Err(ServiceError::NotFound("Workflow not found".to_string()));
        }

        // Get versions
        let versions = self
            .repository
            .list_versions(tenant_id, workflow_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        Ok(versions)
    }

    /// The validation gate every Lisp write goes through: parse, metadata checks,
    /// entitlements over the embed closure, closure validation in the
    /// validation sandbox, and the connection checks. Any error refuses;
    /// warnings come back with the parsed workflow.
    pub async fn validate_lisp_source(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        lisp_source: &str,
        layout_sidecar: Option<&Value>,
    ) -> Result<ValidatedLisp, ServiceError> {
        if !is_valid_identifier(workflow_id) {
            return Err(ServiceError::ValidationError(
                "Workflow ID must contain only alphanumeric characters, hyphens, and underscores. It cannot start or end with a hyphen or underscore.".to_string(),
            ));
        }
        if lisp_source.len() > MAX_LISP_SOURCE_BYTES {
            return Err(ServiceError::ValidationError(format!(
                "Workflow source is {} bytes; the limit is {} bytes",
                lisp_source.len(),
                MAX_LISP_SOURCE_BYTES
            )));
        }

        let wf = runtara_dsl::lisp_steps::parse_workflow(lisp_source).map_err(|diag| {
            ServiceError::WorkflowValidationError {
                message: diag.to_string(),
                errors: vec![ValidationErrorDto::from_lisp_diagnostic(lisp_source, &diag)],
            }
        })?;
        let metadata_def = runtara_dsl::lisp_steps::summary::metadata_summary_json(&wf);
        validate_execution_graph_name(&metadata_def)?;
        validate_lisp_execution_timeout(&wf)?;
        validate_description_length(&metadata_def)?;

        if let Some(sidecar) = layout_sidecar {
            serde_json::from_value::<runtara_lisp::ast::LayoutSidecar>(sidecar.clone()).map_err(
                |e| ServiceError::ValidationError(format!("Invalid layoutSidecar: {e}")),
            )?;
        }

        let child_infos =
            crate::compiler::child_workflows::load_lisp_child_workflows_for_validation(
                self.repository.pool(),
                tenant_id,
                &wf,
            )
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to load child workflows: {e}"))
            })?;

        let mut parsed_children = Vec::with_capacity(child_infos.len());
        let mut closure_children = Vec::with_capacity(child_infos.len());
        for info in child_infos {
            if let Ok(cwf) = runtara_dsl::lisp_steps::parse_workflow(&info.lisp_source) {
                parsed_children.push(cwf);
            }
            closure_children.push(runtara_workflows::LispClosureChild {
                workflow_id: info.workflow_ref.workflow_id,
                version: info.workflow_ref.version,
                lisp_source: info.lisp_source,
            });
        }

        crate::middleware::entitlement::walk_lisp_closure_for_agents(
            &crate::config::entitlements_for(tenant_id),
            &wf,
            &parsed_children,
            &crate::workflow_agents::published_agent_ids(tenant_id),
        )
        .map_err(ServiceError::EntitlementDenied)?;

        let effective_catalog =
            crate::workflow_agents::catalog_with_workflow_agents(&self.agent_catalog, tenant_id);
        let lisp_input = runtara_workflows::LispClosureValidationInput {
            root_source: lisp_source.to_string(),
            children: closure_children.clone(),
        };
        let report = match &self.engine {
            Some(engine) => engine
                .validate_closure(
                    tenant_id,
                    workflow_id,
                    runtara_dsl::ExecutionGraph::default(),
                    Vec::new(),
                    Some(lisp_input),
                )
                .await
                .unwrap_or_else(crate::validation_sandbox::refused),
            None => crate::validation_sandbox::validate_lisp_workflow_closure(
                workflow_id,
                lisp_source,
                &effective_catalog,
                &closure_children,
            ),
        };

        let source_of = |origin: Option<(&str, i32)>| -> &str {
            match origin {
                None => lisp_source,
                Some((child_id, version)) => closure_children
                    .iter()
                    .find(|c| c.workflow_id == child_id && c.version == version)
                    .map(|c| c.lisp_source.as_str())
                    .unwrap_or(""),
            }
        };
        let structured_errors: Vec<ValidationErrorDto> = report
            .errors_with_graph_paths()
            .map(|(origin, graph_path, error)| {
                let dto = ValidationErrorDto::from_runtara_error(error)
                    .in_graph(graph_path)
                    .with_excerpt(source_of(origin));
                match origin {
                    Some((child_id, _version)) => dto.in_workflow(child_id),
                    None => dto,
                }
            })
            .collect();
        if !structured_errors.is_empty() {
            let message = structured_errors
                .iter()
                .map(|e| e.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ServiceError::WorkflowValidationError {
                message,
                errors: structured_errors,
            });
        }

        let mut warnings: Vec<String> = Vec::new();
        let mut warning_details: Vec<ValidationErrorDto> = Vec::new();
        for (origin, warning) in report.warnings() {
            let mut dto = match warning {
                runtara_workflows::validation::ValidationWarning::Lisp(issue) => {
                    ValidationErrorDto::from_lisp_issue(issue).with_excerpt(source_of(origin))
                }
                other => ValidationErrorDto {
                    code: other.code().to_string(),
                    message: other.to_string(),
                    ..Default::default()
                },
            };
            match origin {
                Some((child_id, _version)) => {
                    warnings.push(format!("in child workflow '{}': {}", child_id, warning));
                    dto = dto.in_workflow(child_id);
                }
                None => warnings.push(warning.to_string()),
            }
            warning_details.push(dto);
        }

        // Statically bound connection references against tenant connections.
        if !crate::api::utils::connection_validation::extract_lisp_connection_ids(&wf).is_empty()
            || runtara_dsl::lisp_steps::summary::collect_static_connections(&wf)
                .iter()
                .any(|u| !u.has_dynamic_connection && !u.is_ai_agent)
        {
            let tenant_refs = self
                .engine()?
                .tenant_connections(tenant_id)
                .await
                .map_err(|e| {
                    ServiceError::DatabaseError(format!("Failed to validate connections: {e}"))
                })?;
            let issues =
                crate::api::utils::connection_validation::validate_lisp_connections_with_candidates(
                    &wf,
                    &tenant_refs,
                    &effective_catalog,
                );
            if !issues.is_empty() {
                let positions =
                    runtara_dsl::lisp_steps::source_map::step_source_map(lisp_source, &wf);
                let errors: Vec<ValidationErrorDto> = issues
                    .into_iter()
                    .map(|issue| {
                        let span = positions.get(&issue.step_id);
                        ValidationErrorDto {
                            code: "E042".to_string(),
                            message: issue.message,
                            step_id: Some(issue.step_id),
                            field_name: issue.field_name,
                            line: span.map(|s| s.start_line),
                            col: span.map(|s| s.start_col),
                            end_line: span.map(|s| s.end_line),
                            end_col: span.map(|s| s.end_col),
                            ..Default::default()
                        }
                        .with_excerpt(lisp_source)
                    })
                    .collect();
                let message = format!(
                    "Connection validation failed: {}",
                    errors
                        .iter()
                        .map(|e| e.message.clone())
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                return Err(ServiceError::WorkflowValidationError { message, errors });
            }
        }

        Ok(ValidatedLisp {
            wf,
            metadata_def,
            warnings,
            warning_details,
        })
    }

    /// Update a workflow by creating a new version authored in native DSL 4.0 Lisp.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_lisp_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        lisp_source: String,
        layout_sidecar: Option<Value>,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
        base: Option<SourceBase>,
    ) -> Result<(i32, Vec<String>), ServiceError> {
        validate_memory_mb(memory_mb)?;
        let lisp_source = normalize_lisp_source(&lisp_source);
        let validated = self
            .validate_lisp_source(
                tenant_id,
                workflow_id,
                &lisp_source,
                layout_sidecar.as_ref(),
            )
            .await?;
        let saved = self
            .save_checked(
                tenant_id,
                workflow_id,
                LispSaveTarget::NewVersion,
                base.as_ref(),
                &validated.metadata_def,
                &lisp_source,
                layout_sidecar.as_ref(),
                memory_mb,
                track_events,
            )
            .await?;
        Ok((saved.version, validated.warnings))
    }

    /// Update an existing version's native Lisp source in place, through the
    /// same gate as a new version.
    pub async fn patch_version_lisp(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        lisp_source: String,
        layout_sidecar: Option<Value>,
        base: Option<SourceBase>,
    ) -> Result<Vec<String>, ServiceError> {
        let lisp_source = normalize_lisp_source(&lisp_source);
        let validated = self
            .validate_lisp_source(
                tenant_id,
                workflow_id,
                &lisp_source,
                layout_sidecar.as_ref(),
            )
            .await?;
        self.save_checked(
            tenant_id,
            workflow_id,
            LispSaveTarget::InPlace(version),
            base.as_ref(),
            &validated.metadata_def,
            &lisp_source,
            layout_sidecar.as_ref(),
            None,
            None,
        )
        .await?;
        self.forget_compiled(tenant_id, workflow_id, version)
            .await?;
        Ok(validated.warnings)
    }

    /// Save source the way source editing does: a new version when the
    /// latest is the current one, else the latest in place; checked against
    /// `base` under the workflow's row lock. With `check_only`, runs
    /// the gate and the base check and writes nothing.
    pub async fn save_lisp_source(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        lisp_source: &str,
        base: Option<SourceBase>,
        layout_sidecar: Option<Value>,
        check_only: bool,
    ) -> Result<SourceSaveResult, ServiceError> {
        let lisp_source = normalize_lisp_source(lisp_source);
        let latest = self
            .repository
            .get_lisp_source(tenant_id, workflow_id, None)
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to read source: {e}")))?;
        if !self
            .repository
            .exists(tenant_id, workflow_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
        {
            return Err(ServiceError::NotFound(format!(
                "Workflow '{workflow_id}' not found"
            )));
        }
        match (&latest, &base) {
            // Checking alone needs no base: nothing is written.
            (Some(_), None) if check_only => {}
            (Some(_), None) => {
                return Err(ServiceError::ValidationError(
                    "base is required: pass the version and checksum read_source returned"
                        .to_string(),
                ));
            }
            (Some(stored), Some(base))
                if base.version != stored.version || base.checksum != stored.checksum =>
            {
                return Err(ServiceError::SourceConflict(Box::new(SourceConflict {
                    version: stored.version,
                    checksum: stored.checksum.clone(),
                    source: stored.source.clone(),
                })));
            }
            _ => {}
        }

        let validated = self
            .validate_lisp_source(
                tenant_id,
                workflow_id,
                &lisp_source,
                layout_sidecar.as_ref(),
            )
            .await?;
        if check_only {
            return Ok(SourceSaveResult {
                version: latest.as_ref().map(|l| l.version).unwrap_or(0),
                created_version: false,
                checksum: crate::api::repositories::workflows::workflow_source_checksum(
                    &validated.metadata_def,
                    Some(&lisp_source),
                ),
                warnings: validated.warning_details,
                saved: false,
            });
        }
        let saved = self
            .save_checked(
                tenant_id,
                workflow_id,
                LispSaveTarget::Edit,
                base.as_ref(),
                &validated.metadata_def,
                &lisp_source,
                layout_sidecar.as_ref(),
                None,
                None,
            )
            .await?;
        if !saved.created {
            self.forget_compiled(tenant_id, workflow_id, saved.version)
                .await?;
        }
        Ok(SourceSaveResult {
            version: saved.version,
            created_version: saved.created,
            checksum: saved.checksum,
            warnings: validated.warning_details,
            saved: true,
        })
    }

    /// Read a version's source (the latest when `version` is `None`).
    pub async fn read_lisp_source(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<StoredLispSource, ServiceError> {
        self.repository
            .get_lisp_source(tenant_id, workflow_id, version)
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to read source: {e}")))?
            .ok_or_else(|| {
                ServiceError::NotFound(match version {
                    Some(v) => format!("Version {v} of workflow '{workflow_id}' not found"),
                    None => format!("Workflow '{workflow_id}' has no version"),
                })
            })
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_checked(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        target: LispSaveTarget,
        base: Option<&SourceBase>,
        metadata_def: &Value,
        lisp_source: &str,
        layout_sidecar: Option<&Value>,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
    ) -> Result<SavedLisp, ServiceError> {
        let outcome = self
            .repository
            .save_lisp_checked(
                tenant_id,
                workflow_id,
                target,
                base,
                metadata_def,
                lisp_source,
                layout_sidecar,
                memory_mb,
                track_events,
            )
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to save workflow: {e}")))?;
        match outcome {
            LispSaveOutcome::Saved {
                version,
                created,
                checksum,
            } => Ok(SavedLisp {
                version,
                created,
                checksum,
            }),
            LispSaveOutcome::Conflict {
                version,
                checksum,
                source,
            } => Err(ServiceError::SourceConflict(Box::new(SourceConflict {
                version,
                checksum,
                source,
            }))),
            LispSaveOutcome::NotFound => Err(ServiceError::NotFound(match target {
                LispSaveTarget::InPlace(v) => {
                    format!("Version {v} not found for workflow '{workflow_id}'")
                }
                _ => format!("Workflow '{workflow_id}' not found"),
            })),
        }
    }

    /// Toggle track-events mode for a specific workflow version.
    /// When toggled, the compiled binary is invalidated to force recompilation.
    pub async fn toggle_track_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        track_events: bool,
    ) -> Result<WorkflowDto, ServiceError> {
        // Validate workflow ID format
        if !is_valid_identifier(workflow_id) {
            return Err(ServiceError::ValidationError(
                "Workflow ID must contain only alphanumeric characters, hyphens, and underscores. It cannot start or end with a hyphen or underscore.".to_string()
            ));
        }

        // Check if version exists
        let exists = self
            .repository
            .version_exists(tenant_id, workflow_id, version)
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to query version: {}", e)))?;

        if !exists {
            return Err(ServiceError::NotFound(format!(
                "Workflow version not found: '{}' version {}",
                workflow_id, version
            )));
        }

        // Update track-events mode and invalidate compilation
        let changed = self
            .repository
            .update_track_events(tenant_id, workflow_id, version, track_events)
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to update track events: {}", e))
            })?;
        if changed {
            self.forget_compiled(tenant_id, workflow_id, version)
                .await?;
        }

        // Fetch and return updated workflow
        self.repository
            .get_by_id(tenant_id, workflow_id, Some(version))
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to fetch workflow: {}", e)))?
            .ok_or_else(|| ServiceError::NotFound(format!("Workflow not found: '{}'", workflow_id)))
    }

    /// Delete a workflow (soft delete)
    ///
    /// Validates workflow exists and delegates to repository for soft deletion.
    pub async fn delete_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<u64, ServiceError> {
        // Check if workflow exists (use exists() to handle edge cases where current_version is NULL)
        let exists = self
            .repository
            .exists(tenant_id, workflow_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to query workflow: {}", e)))?;

        if !exists {
            return Err(ServiceError::NotFound(format!(
                "Workflow not found: '{}'",
                workflow_id
            )));
        }

        // Look the slug up BEFORE the soft delete (the lookup filters
        // deleted rows) so any published workflow-agent artifact can be
        // unstaged below.
        let slug = self
            .repository
            .get_slug(tenant_id, workflow_id)
            .await
            .ok()
            .flatten();

        let deleted = self
            .repository
            .delete_workflow(tenant_id, workflow_id)
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to delete workflow: {}", e))
            })?;

        // The soft delete RESERVES the slug (by design), but a deleted
        // workflow's PUBLISHED agent must stop being composable: remove the
        // staged artifacts so new parent compiles fail with a clear
        // missing-component error instead of composing dead logic. Parents
        // that already composed it keep their baked copy. Best-effort — a
        // cleanup failure must not resurrect the workflow.
        if let Some(slug) = slug
            && let Some(engine) = &self.engine
            && let Err(e) = engine.unstage_workflow_agent(tenant_id, &slug).await
        {
            tracing::warn!(
                tenant_id,
                workflow_id,
                slug,
                error = %e,
                "Failed to remove staged workflow-agent artifacts on delete"
            );
        }

        if !deleted.deactivated_triggers.is_empty() {
            let trigger_ids: Vec<&str> = deleted
                .deactivated_triggers
                .iter()
                .map(|t| t.id.as_str())
                .collect();
            tracing::info!(
                tenant_id,
                workflow_id,
                ?trigger_ids,
                "Deactivated triggers of deleted workflow"
            );
        }

        Ok(deleted.definitions_deleted)
    }

    /// Clone a workflow with a new name
    ///
    /// Generates a new UUID for the cloned workflow, validates source exists,
    /// and delegates to repository to clone all versions.
    /// Returns the new workflow ID and number of versions cloned.
    pub async fn clone_workflow(
        &self,
        tenant_id: &str,
        source_workflow_id: &str,
        new_name: &str,
        created_by: &str,
    ) -> Result<(String, i32), ServiceError> {
        // Clones count toward `maxWorkflows` like fresh creates.
        let snapshot = crate::config::entitlements_for(tenant_id);
        if let Some(cap) = snapshot.limits.max_workflows {
            let current: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM workflows WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .fetch_one(self.repository.pool())
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to enforce workflow limit: {}", e))
            })?;
            crate::middleware::entitlement::limit_decision(
                current as u64,
                Some(cap),
                "maxWorkflows",
            )
            .map_err(ServiceError::EntitlementDenied)?;
        }

        // Generate new workflow ID
        let new_workflow_id = Uuid::new_v4().to_string();

        // Check if source workflow exists
        let source_exists = self
            .repository
            .exists(tenant_id, source_workflow_id)
            .await
            .map_err(|e| {
                ServiceError::DatabaseError(format!("Failed to query source workflow: {}", e))
            })?;

        if !source_exists {
            return Err(ServiceError::NotFound(format!(
                "Source workflow not found: '{}'",
                source_workflow_id
            )));
        }

        // Delegate to repository
        let versions_cloned = self
            .repository
            .clone_workflow(
                tenant_id,
                source_workflow_id,
                &new_workflow_id,
                new_name,
                Some(created_by),
            )
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to clone workflow: {}", e)))?;

        if versions_cloned == 0 {
            return Err(ServiceError::DatabaseError(
                "Failed to clone workflow: no versions found".to_string(),
            ));
        }
        // A clone runs its first version, which the engine records as every
        // other choice of version.
        if let Some(engine) = &self.engine {
            engine
                .set_current_version(tenant_id, &new_workflow_id, 1)
                .await
                .map_err(|error| {
                    ServiceError::DatabaseError(format!(
                        "Failed to set the clone's current version: {error}"
                    ))
                })?;
        }

        // A clone is a NEW workflow — derive its own slug from the new name
        // (never inherit the source's; slugs are per-tenant unique).
        let slug = self
            .resolve_new_slug(tenant_id, None, new_name, &new_workflow_id)
            .await?;
        self.repository
            .set_slug(tenant_id, &new_workflow_id, &slug)
            .await
            .map_err(map_slug_db_error)?;

        Ok((new_workflow_id, versions_cloned))
    }

    /// Set current version for a workflow
    ///
    /// Validates version number and delegates to repository.
    /// Also invalidates cache to ensure the new version is used on next execution.
    /// Note: Requires database migration for current_version column.
    pub async fn set_current_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version_number: i32,
    ) -> Result<(), ServiceError> {
        // Validate version number
        if version_number <= 0 {
            return Err(ServiceError::ValidationError(
                "Version number must be a positive integer".to_string(),
            ));
        }

        // Check if workflow exists
        let exists = self
            .repository
            .get_by_id(tenant_id, workflow_id, None)
            .await
            .map_err(|e| ServiceError::DatabaseError(format!("Failed to query workflow: {}", e)))?;

        if exists.is_none() {
            return Err(ServiceError::NotFound(format!(
                "Workflow not found: '{}'",
                workflow_id
            )));
        }

        // Which version runs is the engine's to record: the server database's
        // column is what is shown.
        match self
            .engine()?
            .set_current_version(tenant_id, workflow_id, version_number)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(ServiceError::NotFound(format!(
                "Version {} not found for workflow '{}'",
                version_number, workflow_id
            ))),
            Err(error) => Err(ServiceError::DatabaseError(format!(
                "Failed to set current version: {error}"
            ))),
        }
    }

    /// Get schemas and variables from a specific workflow version's execution graph
    ///
    /// Returns the input, output and state schemas and the variables
    /// extracted from the execution_graph
    pub async fn get_version_schemas(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<VersionSchemasResponse, ServiceError> {
        let schemas = self
            .repository
            .get_version_schemas(tenant_id, workflow_id, version)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            .ok_or_else(|| {
                ServiceError::NotFound(format!(
                    "Workflow {} version {} not found",
                    workflow_id, version
                ))
            })?;

        Ok(schemas)
    }

    /// Validate workflow mappings without full compilation
    /// Returns validation issues (errors and warnings) for all input mappings
    pub async fn validate_mappings(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<Vec<crate::api::utils::reference_validation::ValidationIssue>, ServiceError> {
        // Validate workflow ID format
        if !is_valid_identifier(workflow_id) {
            return Err(ServiceError::ValidationError(
                "Workflow ID must contain only alphanumeric characters, hyphens, and underscores."
                    .to_string(),
            ));
        }

        // Get workflow definition
        let workflow_result = self
            .repository
            .get_by_id(tenant_id, workflow_id, version)
            .await;
        let workflow = match workflow_result {
            Ok(Some(s)) => s,
            Ok(None) => {
                return Err(ServiceError::NotFound(format!(
                    "Workflow '{}' not found",
                    workflow_id
                )));
            }
            Err(e) => return Err(ServiceError::DatabaseError(e.to_string())),
        };

        let definition = workflow.execution_graph;

        // Collect all validation issues
        let mut all_issues = Vec::new();

        // Wrap definition as Workflow (definition is the executionGraph contents)
        // runtara_dsl::Workflow expects {"executionGraph": {...}}
        let workflow_wrapper = serde_json::json!({
            "executionGraph": definition
        });

        // Parse workflow definition - return parsing error as validation issue
        let workflow = match serde_json::from_value::<runtara_dsl::Workflow>(workflow_wrapper) {
            Ok(s) => s,
            Err(e) => {
                all_issues.push(crate::api::utils::reference_validation::ValidationIssue::error(
                    crate::api::utils::reference_validation::IssueCategory::InvalidReferencePath,
                    "workflow",
                    format!("Invalid workflow format: {}", e),
                ));
                return Ok(all_issues);
            }
        };

        // Run comprehensive workflow validation from runtara-workflows
        // This validates security (connection leaks), structure, and configuration
        let catalog =
            crate::workflow_agents::catalog_with_workflow_agents(&self.agent_catalog, tenant_id);
        let validation_result = validate_workflow(&workflow.execution_graph, &catalog);

        // Convert workflow errors to ValidationIssue format
        for error in &validation_result.errors {
            all_issues.push(
                crate::api::utils::reference_validation::ValidationIssue::error(
                    crate::api::utils::reference_validation::IssueCategory::InvalidReferencePath,
                    "workflow",
                    error.to_string(),
                ),
            );
        }

        // Convert workflow warnings to ValidationIssue format
        for warning in &validation_result.warnings {
            all_issues.push(
                crate::api::utils::reference_validation::ValidationIssue::warning(
                    crate::api::utils::reference_validation::IssueCategory::UnknownFieldPath,
                    "workflow",
                    warning.to_string(),
                ),
            );
        }

        for warning in runtara_workflows::ignored_fields::raw_definition_warnings(&definition) {
            all_issues.push(
                crate::api::utils::reference_validation::ValidationIssue::warning(
                    crate::api::utils::reference_validation::IssueCategory::UnknownFieldPath,
                    "workflow",
                    warning.to_string(),
                ),
            );
        }

        // Validate connection existence in database, converting each issue to
        // the same format.
        for issue in
            tenant_connection_issues(self.engine()?, tenant_id, &workflow, &catalog).await?
        {
            all_issues.push(
                crate::api::utils::reference_validation::ValidationIssue::error(
                    crate::api::utils::reference_validation::IssueCategory::MissingConnection,
                    &issue.step_id,
                    issue.message,
                ),
            );
        }

        Ok(all_issues)
    }

    /// Move a workflow to a different folder
    pub async fn move_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        path: &str,
    ) -> Result<MoveWorkflowResponse, ServiceError> {
        // Validate path format
        validate_path(path)?;

        // Verify workflow exists
        let _workflow = self
            .repository
            .get_by_id(tenant_id, workflow_id, None)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?
            .ok_or_else(|| {
                ServiceError::NotFound(format!("Workflow '{}' not found", workflow_id))
            })?;

        // Update the path
        self.repository
            .update_path(tenant_id, workflow_id, path)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        Ok(MoveWorkflowResponse {
            success: true,
            workflow_id: workflow_id.to_string(),
            path: path.to_string(),
        })
    }

    /// List all distinct folders for a tenant
    pub async fn list_folders(&self, tenant_id: &str) -> Result<FoldersResponse, ServiceError> {
        let rows = self
            .repository
            .list_folders(tenant_id)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        let folders = rows.iter().map(|(path, _)| path.clone()).collect();
        let counts = rows
            .into_iter()
            .map(|(path, workflow_count)| FolderWorkflowCount {
                path,
                workflow_count,
            })
            .collect();

        Ok(FoldersResponse { folders, counts })
    }

    /// Rename a folder (updates all workflows with paths starting with old_path)
    pub async fn rename_folder(
        &self,
        tenant_id: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<RenameFolderResponse, ServiceError> {
        // Validate both paths
        validate_path(old_path)?;
        validate_path(new_path)?;

        // Don't allow renaming root
        if old_path == "/" {
            return Err(ServiceError::ValidationError(
                "Cannot rename the root folder".to_string(),
            ));
        }

        // Perform the rename
        let workflows_updated = self
            .repository
            .rename_folder(tenant_id, old_path, new_path)
            .await
            .map_err(|e| ServiceError::DatabaseError(e.to_string()))?;

        Ok(RenameFolderResponse {
            success: true,
            old_path: old_path.to_string(),
            new_path: new_path.to_string(),
            workflows_updated,
        })
    }
}

use crate::api::dto::workflows::ValidationErrorDto;

/// The conflict for a slug a workflow holds. A deleted workflow keeps its
/// slug, so a published capability id is never reused by another workflow
/// (docs/workflow-slug-plan.md, decision 4); say so, rather than that a
/// workflow exists, which nothing listed shows.
fn slug_conflict(slug: &str, holder: &str, deleted: bool) -> ServiceError {
    ServiceError::Conflict(if deleted {
        format!(
            "Slug '{slug}' is kept by deleted workflow '{holder}': a workflow's slug is \
             its agent's capability id, which is never reused by another workflow. \
             Choose another slug."
        )
    } else {
        format!("A workflow with slug '{slug}' already exists ('{holder}')")
    })
}

/// Map a workflows-table write error to a ServiceError, folding a violation of
/// the `idx_workflows_tenant_slug` unique index into a 409-able Conflict (the
/// pre-checks race with concurrent writers; the index is the authority).
fn map_slug_db_error(error: sqlx::Error) -> ServiceError {
    if let sqlx::Error::Database(db_error) = &error
        && db_error
            .constraint()
            .is_some_and(|c| c == "idx_workflows_tenant_slug")
    {
        return ServiceError::Conflict("A workflow with this slug already exists".to_string());
    }
    ServiceError::DatabaseError(error.to_string())
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum ServiceError {
    ValidationError(String),
    /// A source write's `base` is not the stored source: the version it was
    /// checked against, as stored now.
    SourceConflict(Box<SourceConflict>),
    /// Structured workflow validation errors with step context
    WorkflowValidationError {
        message: String,
        errors: Vec<ValidationErrorDto>,
    },
    NotFound(String),
    Conflict(String),
    DatabaseError(String),
    ExecutionError(String),
    /// Compilation timed out while waiting
    CompilationTimeout(String),
    /// Workflow graph references an agent module that this tenant's
    /// `enabled_agents` allowlist doesn't permit. Carries the
    /// `AGENT_NOT_ENABLED` denial so the handler surfaces the same stable
    /// `code` as the per-handler agent gates.
    EntitlementDenied(crate::entitlement_error::EntitlementDenial),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServiceError::ValidationError(msg) => write!(f, "Validation error: {}", msg),
            ServiceError::SourceConflict(c) => write!(
                f,
                "Conflict: version {} changed since it was read (checksum {})",
                c.version, c.checksum
            ),
            ServiceError::WorkflowValidationError { message, .. } => {
                write!(f, "Workflow validation failed: {}", message)
            }
            ServiceError::NotFound(msg) => write!(f, "Not found: {}", msg),
            ServiceError::Conflict(msg) => write!(f, "Conflict: {}", msg),
            ServiceError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
            ServiceError::ExecutionError(msg) => write!(f, "Execution error: {}", msg),
            ServiceError::CompilationTimeout(msg) => write!(f, "Compilation timeout: {}", msg),
            ServiceError::EntitlementDenied(denial) => {
                write!(f, "Entitlement denied: {}", denial.message())
            }
        }
    }
}

impl std::error::Error for ServiceError {}

#[cfg(test)]
mod tests {
    /// A slug kept by a deleted workflow says so, and that it is kept on
    /// purpose; one held by a live workflow names it
    /// (docs/workflow-authoring-gaps.md, 8).
    #[test]
    fn a_slug_conflict_names_who_keeps_it() {
        let ServiceError::Conflict(kept) = slug_conflict("tool-x", "wf-1", true) else {
            panic!("a conflict");
        };
        assert!(kept.contains("deleted workflow 'wf-1'"), "{kept}");
        assert!(kept.contains("never reused"), "{kept}");
        let ServiceError::Conflict(live) = slug_conflict("tool-x", "wf-2", false) else {
            panic!("a conflict");
        };
        assert!(live.contains("already exists ('wf-2')"), "{live}");
    }

    use super::*;

    #[test]
    fn memory_is_a_whole_number_of_mib_within_bounds() {
        assert!(validate_memory_mb(None).is_ok());
        assert!(validate_memory_mb(Some(1)).is_ok());
        assert!(validate_memory_mb(Some(MAX_MEMORY_MB)).is_ok());
        assert!(validate_memory_mb(Some(0)).is_err());
        assert!(validate_memory_mb(Some(MAX_MEMORY_MB + 1)).is_err());
    }

    #[test]
    fn a_tier_is_a_memory_preset_and_memory_mb_wins() {
        use crate::types::{MemoryTier, requested_memory_mb};
        assert_eq!(requested_memory_mb(None, Some(MemoryTier::S)), Some(8));
        assert_eq!(requested_memory_mb(None, Some(MemoryTier::XL)), Some(256));
        assert_eq!(requested_memory_mb(Some(48), Some(MemoryTier::S)), Some(48));
        assert_eq!(requested_memory_mb(None, None), None);
    }

    // =========================================================================
    // Incremental patch validation
    // =========================================================================

    // =========================================================================
    // ServiceError Display tests
    // =========================================================================

    #[test]
    fn test_service_error_validation_display() {
        let error = ServiceError::ValidationError("Name cannot be empty".to_string());
        assert_eq!(error.to_string(), "Validation error: Name cannot be empty");
    }

    #[test]
    fn test_service_error_workflow_validation_display() {
        let error = ServiceError::WorkflowValidationError {
            message: "Invalid step configuration".to_string(),
            errors: vec![ValidationErrorDto {
                code: "E001".to_string(),
                message: "Required input missing".to_string(),
                step_id: Some("step1".to_string()),
                field_name: Some("data".to_string()),
                related_step_ids: None,
                workflow_id: None,
                graph_path: None,
                ..Default::default()
            }],
        };
        assert_eq!(
            error.to_string(),
            "Workflow validation failed: Invalid step configuration"
        );
    }

    #[test]
    fn test_service_error_not_found_display() {
        let error = ServiceError::NotFound("Workflow 'abc' not found".to_string());
        assert_eq!(error.to_string(), "Not found: Workflow 'abc' not found");
    }

    #[test]
    fn test_service_error_conflict_display() {
        let error = ServiceError::Conflict("Version already exists".to_string());
        assert_eq!(error.to_string(), "Conflict: Version already exists");
    }

    #[test]
    fn test_service_error_database_display() {
        let error = ServiceError::DatabaseError("Connection pool exhausted".to_string());
        assert_eq!(
            error.to_string(),
            "Database error: Connection pool exhausted"
        );
    }

    #[test]
    fn test_service_error_execution_display() {
        let error = ServiceError::ExecutionError("Timeout exceeded".to_string());
        assert_eq!(error.to_string(), "Execution error: Timeout exceeded");
    }

    #[test]
    fn test_service_error_compilation_timeout_display() {
        let error =
            ServiceError::CompilationTimeout("Compilation timed out after 5 minutes".to_string());
        assert_eq!(
            error.to_string(),
            "Compilation timeout: Compilation timed out after 5 minutes"
        );
    }

    #[test]
    fn test_service_error_is_std_error() {
        // Verify ServiceError implements std::error::Error trait
        let error: Box<dyn std::error::Error> =
            Box::new(ServiceError::NotFound("test".to_string()));
        assert!(error.to_string().contains("Not found"));
    }

    // =========================================================================
    // ServiceError Debug tests
    // =========================================================================

    #[test]
    fn test_service_error_debug_format() {
        let error = ServiceError::ValidationError("test".to_string());
        let debug_str = format!("{:?}", error);
        assert!(debug_str.contains("ValidationError"));
        assert!(debug_str.contains("test"));
    }

    #[test]
    fn test_workflow_validation_error_preserves_structured_errors() {
        let errors = vec![
            ValidationErrorDto {
                code: "E023".to_string(),
                message: "Field not found".to_string(),
                step_id: Some("step1".to_string()),
                field_name: Some("user.name".to_string()),
                related_step_ids: None,
                workflow_id: None,
                graph_path: None,
                ..Default::default()
            },
            ValidationErrorDto {
                code: "E042".to_string(),
                message: "Connection 'db' not found".to_string(),
                step_id: None,
                field_name: None,
                related_step_ids: Some(vec!["step2".to_string(), "step3".to_string()]),
                workflow_id: None,
                graph_path: None,
                ..Default::default()
            },
        ];

        let error = ServiceError::WorkflowValidationError {
            message: "Multiple validation failures".to_string(),
            errors: errors.clone(),
        };

        // Extract errors back from the enum
        if let ServiceError::WorkflowValidationError {
            errors: extracted, ..
        } = error
        {
            assert_eq!(extracted.len(), 2);
            assert_eq!(extracted[0].step_id, Some("step1".to_string()));
            assert_eq!(extracted[0].code, "E023");
            assert_eq!(extracted[1].code, "E042");
            assert_eq!(
                extracted[1].related_step_ids,
                Some(vec!["step2".to_string(), "step3".to_string()])
            );
        } else {
            panic!("Expected WorkflowValidationError variant");
        }
    }

    // =========================================================================
    // validate_execution_graph_name() tests
    // =========================================================================

    #[test]
    fn test_validate_graph_name_accepts_valid_name() {
        let v = serde_json::json!({"name": "MyWorkflow"});
        assert!(validate_execution_graph_name(&v).is_ok());
    }

    #[test]
    fn test_validate_graph_name_rejects_string_definition_with_specific_message() {
        let v = serde_json::Value::String(r#"{"name":"MyWorkflow"}"#.to_string());
        let err = validate_execution_graph_name(&v).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("must be a JSON object") && msg.contains("got string"),
            "expected type-aware message, got: {msg}"
        );
    }

    #[test]
    fn test_validate_graph_name_rejects_array_definition() {
        let v = serde_json::json!([]);
        let err = validate_execution_graph_name(&v).unwrap_err();
        assert!(err.to_string().contains("got array"), "got: {err}");
    }

    #[test]
    fn test_validate_graph_name_rejects_missing_name() {
        let v = serde_json::json!({"description": "no name"});
        let err = validate_execution_graph_name(&v).unwrap_err();
        assert!(
            err.to_string().contains("non-empty 'name' field"),
            "got: {err}"
        );
    }

    #[test]
    fn test_validate_graph_name_rejects_non_string_name() {
        let v = serde_json::json!({"name": 42});
        let err = validate_execution_graph_name(&v).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("'name' must be a string") && msg.contains("got number"),
            "got: {msg}"
        );
    }

    #[test]
    fn test_validate_graph_name_rejects_empty_string() {
        let v = serde_json::json!({"name": ""});
        let err = validate_execution_graph_name(&v).unwrap_err();
        assert!(
            err.to_string().contains("non-empty 'name' field"),
            "got: {err}"
        );
    }

    #[test]
    fn test_validate_graph_name_rejects_whitespace_only() {
        let v = serde_json::json!({"name": "   "});
        let err = validate_execution_graph_name(&v).unwrap_err();
        assert!(
            err.to_string().contains("non-empty 'name' field"),
            "got: {err}"
        );
    }

    #[test]
    fn test_validate_graph_name_rejects_too_long() {
        let v = serde_json::json!({"name": "a".repeat(256)});
        let err = validate_execution_graph_name(&v).unwrap_err();
        assert!(err.to_string().contains("255"), "got: {err}");
    }

    #[test]
    fn execution_timeout_validation_accepts_omitted_or_bounded_seconds() {
        assert!(validate_execution_timeout(&serde_json::json!({ "name": "test" })).is_ok());
        assert!(
            validate_execution_timeout(&serde_json::json!({
                "name": "test",
                "executionTimeoutSeconds": 300,
            }))
            .is_ok()
        );
    }

    #[test]
    fn execution_timeout_validation_rejects_invalid_legacy_values_at_save_time() {
        for invalid in [
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(3601),
            serde_json::json!("300"),
            serde_json::json!(1.5),
        ] {
            let err = validate_execution_timeout(&serde_json::json!({
                "name": "test",
                "executionTimeoutSeconds": invalid,
            }))
            .unwrap_err();
            assert!(
                err.to_string().contains("executionTimeoutSeconds"),
                "unexpected error: {err}"
            );
        }
    }

    fn lisp_with(config: &str) -> runtara_lisp::ast::LispWorkflow {
        runtara_dsl::lisp_steps::parse_workflow(&format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(def config {{:name \"T\" {config}}})\n(defn run [data] 1)"
        ))
        .expect("parses")
    }

    #[test]
    fn execution_timeout_validation_accepts_omitted_or_bounded_timeouts() {
        assert!(validate_lisp_execution_timeout(&lisp_with("")).is_ok());
        assert!(
            validate_lisp_execution_timeout(&lisp_with(":execution-timeout-ms 300000")).is_ok()
        );
    }

    #[test]
    fn execution_timeout_over_the_limit_is_refused_in_the_sources_terms() {
        let err = validate_lisp_execution_timeout(&lisp_with(":execution-timeout-ms 172800000"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("`:execution-timeout-ms` 172800000"), "{err}");
        assert!(err.contains("3600000 ms"), "{err}");
        assert!(err.contains(":max-lifetime"), "{err}");
        assert!(!err.contains("executionTimeoutSeconds"), "{err}");
    }

    // =========================================================================
    // validate_path() tests
    // =========================================================================

    #[test]
    fn test_validate_path_accepts_root() {
        assert!(validate_path("/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_simple_folder() {
        assert!(validate_path("/Sales/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_nested_folder() {
        assert!(validate_path("/Sales/Shopify/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_deeply_nested() {
        assert!(validate_path("/Level1/Level2/Level3/Level4/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_folder_with_spaces() {
        assert!(validate_path("/My Folder/Sub Folder/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_folder_with_numbers() {
        assert!(validate_path("/2024/Q1/Reports/").is_ok());
    }

    #[test]
    fn test_validate_path_accepts_folder_with_special_chars() {
        assert!(validate_path("/My-Folder_123/").is_ok());
    }

    #[test]
    fn test_validate_path_rejects_missing_leading_slash() {
        let result = validate_path("Sales/");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("start with '/'"));
    }

    #[test]
    fn test_validate_path_rejects_missing_trailing_slash() {
        let result = validate_path("/Sales");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("end with '/'"));
    }

    #[test]
    fn test_validate_path_rejects_empty_segments() {
        let result = validate_path("/Sales//Shopify/");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty segments"));
    }

    #[test]
    fn test_validate_path_rejects_dot_segment() {
        let result = validate_path("/Sales/./Shopify/");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("'.' or '..'"));
    }

    #[test]
    fn test_validate_path_rejects_double_dot_segment() {
        let result = validate_path("/Sales/../Shopify/");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("'.' or '..'"));
    }

    #[test]
    fn test_validate_path_rejects_too_long() {
        let long_path = format!("/{}/", "a".repeat(512));
        let result = validate_path(&long_path);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("512 characters"));
    }

    #[test]
    fn test_validate_path_accepts_max_length() {
        // 512 chars total: '/' + 510 chars + '/'
        let max_path = format!("/{}/", "a".repeat(510));
        assert!(validate_path(&max_path).is_ok());
    }

    #[test]
    fn test_validate_path_rejects_empty_string() {
        let result = validate_path("");
        assert!(result.is_err());
    }
}
