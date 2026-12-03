use chrono::{DateTime, Utc};
use runtara_environment::execution_timeout::{ExecutionTimeoutError, ExecutionTimeoutSeconds};
use serde_json::Value;
use sha2::Digest;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::api::dto::triggers::InvocationTrigger;
use crate::api::dto::workflows::{
    Note, VersionSchemasResponse, WorkflowDto, WorkflowVersionInfoDto, graph_supports_chat,
    state_schema_from_definition,
};
use crate::types::DEFAULT_MEMORY_MB;

/// The newest version of the workflow `alias` names that is not known to fail
/// to compile: one that compiled, or one not compiled yet (compiled on demand),
/// but never one whose compilation failed. A failed save does not take a
/// workflow over (docs/workflow-authoring-gaps.md, 1). A version with no Lisp
/// source is one that cannot compile either: it was saved as a graph, or is
/// the empty version a workflow is created with, and when the version after
/// it fails a run must not fall back to it.
fn latest_runnable_version_sql(alias: &str) -> String {
    format!(
        "(SELECT MAX(d.version) FROM workflow_definitions d \
         LEFT JOIN workflow_compilations c \
           ON c.tenant_id = d.tenant_id AND c.workflow_id = d.workflow_id AND c.version = d.version \
         WHERE d.tenant_id = {alias}.tenant_id AND d.workflow_id = {alias}.workflow_id \
           AND d.deleted_at IS NULL AND d.lisp_source IS NOT NULL \
           AND c.compilation_status IS DISTINCT FROM 'failed')"
    )
}

/// The current version of the workflow `alias` names: the one chosen, else the
/// latest that is not known to fail to compile, else the latest.
fn current_version_sql(alias: &str) -> String {
    format!(
        "COALESCE({alias}.current_version, {}, {alias}.latest_version)",
        latest_runnable_version_sql(alias)
    )
}

#[derive(sqlx::FromRow)]
struct WorkflowVersionRow {
    version: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    track_events: bool,
    compiled_at: Option<DateTime<Utc>>,
    current_version: Option<i32>,
    latest_version: Option<i32>,
    /// Composed `.wasm` bytes.
    wasm_size: Option<i32>,
    /// Generated workflow-logic crate source bytes.
    package_size: Option<i32>,
    /// `success`, `failed`, or `pending`.
    compilation_status: Option<String>,
    error_message: Option<String>,
    registered_image_id: Option<String>,
    source_checksum: Option<String>,
    compiled_track_events: Option<bool>,
    compiled_template_major: Option<String>,
    compiled_lowering_mode: Option<String>,
    compiled_trusted_pins: Option<Vec<String>>,
    compiled_component_release: Option<String>,
    memory_floor_bytes: Option<i64>,
    definition: Value,
    lisp_source: Option<String>,
}

pub fn workflow_definition_checksum(definition: &Value) -> String {
    let bytes = serde_json::to_vec(definition).unwrap_or_default();
    hex::encode(sha2::Sha256::digest(&bytes))
}

/// Canonical source checksum for either a native Lisp DSL 4.0 workflow (`lisp_source = Some`)
/// or a legacy JSON workflow (`lisp_source = None`).
pub fn workflow_source_checksum(definition: &Value, lisp_source: Option<&str>) -> String {
    if let Some(src) = lisp_source {
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"lisp\0");
        hasher.update(src.as_bytes());
        return hex::encode(hasher.finalize());
    }
    workflow_definition_checksum(definition)
}

/// The version a Lisp write goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LispSaveTarget {
    /// Always a new version.
    NewVersion,
    /// This version, in place.
    InPlace(i32),
    /// Source editing's rule: a new version when the latest is the current
    /// one (or there is none), else the latest in place.
    Edit,
}

/// What a writer last read: a version and its source checksum.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceBase {
    /// The version the writer read.
    pub version: i32,
    /// Its `checksum` as read.
    pub checksum: String,
}

/// The outcome of [`WorkflowRepository::save_lisp_checked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LispSaveOutcome {
    /// Written.
    Saved {
        version: i32,
        created: bool,
        checksum: String,
    },
    /// `base` did not match: the version it is compared with, as stored.
    Conflict {
        version: i32,
        checksum: String,
        source: String,
    },
    /// No such workflow or version.
    NotFound,
}

/// `(version, definition, lisp_source, has sidecar, latest, current, compiled)`.
type StoredSourceRow = (
    i32,
    Value,
    Option<String>,
    bool,
    Option<i32>,
    Option<i32>,
    bool,
);

/// A stored version's Lisp source and where it stands.
#[derive(Debug, Clone)]
pub struct StoredLispSource {
    pub version: i32,
    pub source: String,
    pub checksum: String,
    pub is_latest: bool,
    pub is_current: bool,
    pub latest_version: i32,
    pub current_version: Option<i32>,
    pub compiled: bool,
    pub has_layout_sidecar: bool,
}

/// Whether durable compilation provenance still describes this server's
/// compiler.  Missing fields deliberately miss: legacy rows cannot safely
/// attest that they were produced by the current template and lowering mode.
/// The component release is part of it: new agent or stdlib bytes compose a
/// different artifact.
fn compiler_provenance_matches(
    template_major: Option<&str>,
    lowering_mode: Option<&str>,
    component_release: Option<&str>,
) -> bool {
    let current = compiles_by();
    template_major == Some(runtara_workflows::TEMPLATE_MAJOR_VERSION)
        && lowering_mode == Some(current.lowering_mode.as_str())
        && component_release == current.component_release.as_deref()
}

/// What makes one compiler's artifacts another's: its lowering mode and the
/// release of components it composes from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompilesBy {
    pub lowering_mode: String,
    pub component_release: Option<String>,
}

/// What an engine in another process compiles by, once it has said. A process
/// that only takes requests compiles nothing, and judges whether an artifact
/// is current by the engine's compiler and not by its own configuration.
static ENGINE_COMPILES_BY: std::sync::RwLock<Option<CompilesBy>> = std::sync::RwLock::new(None);

/// Record what the engine in another process compiles by.
pub fn set_engine_compiles_by(by: CompilesBy) {
    *ENGINE_COMPILES_BY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(by);
}

/// What this process compiles by.
pub fn own_compiles_by() -> CompilesBy {
    CompilesBy {
        lowering_mode: crate::config::workflow_lowering_tag(),
        component_release: current_component_release().map(str::to_owned),
    }
}

/// What artifacts are compiled by: by the engine elsewhere if this process
/// has one, and by this process otherwise.
fn compiles_by() -> CompilesBy {
    ENGINE_COMPILES_BY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_else(own_compiles_by)
}

/// The index digest of the release this server compiles by; `None` when it
/// compiles from a raw components directory.
fn current_component_release() -> Option<&'static str> {
    crate::config::compile_component_release().map(|release| release.index.as_str())
}

/// Approved trusted built-in versions installed on this server, as
/// `runtara:trusted-artifacts/*` import names. Set once at boot from the
/// operator bundle; empty when no component bundle is loaded.
static INSTALLED_TRUSTED_PINS: std::sync::RwLock<std::collections::BTreeSet<String>> =
    std::sync::RwLock::new(std::collections::BTreeSet::new());

/// Serializes unit tests that change the process-wide installed set.
#[cfg(test)]
pub(crate) static INSTALLED_PINS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Record the trusted built-in versions this server can run.
pub fn set_installed_trusted_pins(pins: impl IntoIterator<Item = String>) {
    let pins = pins.into_iter().collect();
    *INSTALLED_TRUSTED_PINS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = pins;
}

pub fn installed_trusted_pins() -> Vec<String> {
    INSTALLED_TRUSTED_PINS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect()
}

/// Whether every trusted built-in version a successful artifact pins is
/// installed here. Checked beside [`compiler_provenance_matches`] wherever a
/// success is treated as ready: after a trusted-agent upgrade the old
/// artifact's trusted calls cannot run, so the workflow recompiles instead.
/// `None` is a row written before pins were recorded; like other missing
/// provenance it misses and recompiles once.
fn trusted_pins_installed(recorded: Option<&[String]>) -> bool {
    all_pins_installed(
        recorded,
        &INSTALLED_TRUSTED_PINS
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn all_pins_installed(
    recorded: Option<&[String]>,
    installed: &std::collections::BTreeSet<String>,
) -> bool {
    recorded.is_some_and(|recorded| recorded.iter().all(|pin| installed.contains(pin)))
}

/// The pins in `pins` this server does not run, in their given order. A
/// fresh compile that still pins one of them can never become ready, so the
/// compile path records it as a failure rather than a success that every
/// launch would recompile.
pub fn uninstalled_trusted_pins(pins: &[String]) -> Vec<String> {
    let installed = INSTALLED_TRUSTED_PINS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pins.iter()
        .filter(|pin| !installed.contains(*pin))
        .cloned()
        .collect()
}

/// Why a raw `success` row is not ready, for the compile-status APIs. Only a
/// trusted-dependency upgrade is named; every other cause is a change to the
/// definition, tracking mode or compiler.
pub fn stale_artifact_message(recorded_pins: Option<&[String]>) -> &'static str {
    stale_artifact_message_for(
        recorded_pins,
        &INSTALLED_TRUSTED_PINS
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn stale_artifact_message_for(
    recorded_pins: Option<&[String]>,
    installed: &std::collections::BTreeSet<String>,
) -> &'static str {
    match recorded_pins {
        Some(pins) if !all_pins_installed(Some(pins), installed) => {
            "Compilation artifact pins a trusted built-in version this server no longer runs (the trusted agent was upgraded); retry compilation"
        }
        _ => {
            "Compilation artifact is stale: the workflow definition, event tracking or compiler changed since it was built; retry compilation"
        }
    }
}

/// Identity of the compiler binary itself, used to decide whether a recorded
/// compilation FAILURE is still authoritative.
///
/// Deliberately distinct from [`compiler_provenance_matches`]. That describes
/// the artifact shape and stays stable across releases so a deploy does not
/// invalidate every successful build. A failure has the opposite requirement:
/// which graphs compile is a property of the binary, so a failure recorded by
/// one build says nothing about the next. The commit is the discriminator
/// because `BUILD_VERSION` falls back to the crate version, which a fix
/// released without a version bump does not change.
pub fn compiler_build_id() -> &'static str {
    concat!(env!("BUILD_VERSION"), "+", env!("BUILD_COMMIT"))
}

/// Whether a recorded failure came from the compiler now running. `None` is a
/// row written before the build was recorded: unknown provenance is never
/// terminal, so it retries once and re-records under this build.
fn failure_build_is_current(compiled_build: Option<&str>) -> bool {
    compiled_build == Some(compiler_build_id())
}

pub struct CompilationSuccessRecord<'a> {
    pub tenant_id: &'a str,
    pub workflow_id: &'a str,
    pub version: i32,
    pub build_dir: &'a std::path::Path,
    pub binary_size: i32,
    /// Size of the generated workflow-logic crate source files (lib.rs,
    /// Cargo.toml, world.wit, workflow.wac). Distinct from `binary_size`,
    /// which is the composed `.wasm` output.
    pub package_size: i32,
    pub binary_checksum: &'a str,
    /// The exact definition handed to the compiler. It is compared while the
    /// definition row is locked before this completion may change state.
    pub definition: &'a Value,
    pub source_checksum: &'a str,
    /// Stable compiler-mode metadata value stored with the compilation row.
    pub compiler_mode: &'a str,
    /// Whether the compiled artifact emits step-debug events.
    ///
    /// This is part of the artifact identity: changing it changes generated
    /// code even when the workflow definition itself has not changed.
    pub track_events: bool,
    /// Trusted built-in versions the artifact pins; see
    /// `NativeCompilationResult::trusted_pins`.
    pub trusted_pins: &'a [String],
    /// Linear memory the artifact allocates when instantiated, if known.
    pub memory_floor_bytes: Option<i64>,
}

/// The exact artifact identity to attach after Environment has accepted it.
///
/// Keeping the definition snapshot with the image ID makes it impossible for a
/// caller to attach an image without also proving that the source it compiled
/// is still current.
pub struct RegisteredImageRecord<'a> {
    pub tenant_id: &'a str,
    pub workflow_id: &'a str,
    pub version: i32,
    pub image_id: &'a str,
    pub definition: &'a Value,
    pub source_checksum: &'a str,
    pub compiler_mode: Option<&'a str>,
    pub track_events: bool,
    pub trusted_pins: &'a [String],
}

/// Outcome of [`WorkflowRepository::delete_workflow`].
#[derive(Debug)]
pub struct DeletedWorkflow {
    /// Number of workflow definitions (versions) marked as deleted.
    pub definitions_deleted: u64,
    /// Triggers that were active and are now deactivated, as they read after
    /// the update (`active = false`).
    pub deactivated_triggers: Vec<InvocationTrigger>,
}

/// Repository for workflow CRUD operations
#[allow(dead_code)]
pub struct WorkflowRepository {
    pool: PgPool,
}

/// A lock on the workflow definition whose source was compiled.
///
/// The transaction deliberately remains open through Environment registration.
/// Image registration replaces the artifact for a stable `(tenant, name)`, so
/// checking that a source is current before registration and attaching its ID
/// afterward in separate transactions would still let an old artifact replace
/// a newer one between those operations.
pub(crate) struct CompilationWriteGuard<'a> {
    transaction: Transaction<'a, Postgres>,
}

impl CompilationWriteGuard<'_> {
    pub(crate) async fn record_success(
        &mut self,
        record: &CompilationSuccessRecord<'_>,
    ) -> Result<(), sqlx::Error> {
        let lowering_mode = crate::config::workflow_lowering_tag();
        sqlx::query(
            r#"
            INSERT INTO workflow_compilations
                (tenant_id, workflow_id, version, compiled_at, translated_path, compilation_status, wasm_size, wasm_checksum, runtara_version, source_checksum, package_size, compiler_mode, track_events, template_major, lowering_mode, trusted_pins, memory_floor_bytes, component_release)
            VALUES ($1, $2, $3, NOW(), $4, 'success', $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
            ON CONFLICT (tenant_id, workflow_id, version)
            DO UPDATE SET
                compiled_at = NOW(),
                translated_path = $4,
                compilation_status = 'success',
                error_message = NULL,
                -- This row describes a newly built artifact. Keeping the
                -- prior image here would briefly make that old artifact look
                -- ready under the new compilation metadata before step 8
                -- registers the replacement.
                registered_image_id = NULL,
                wasm_size = $5,
                wasm_checksum = $6,
                runtara_version = $7,
                source_checksum = $8,
                package_size = $9,
                compiler_mode = $10,
                track_events = $11,
                template_major = $12,
                lowering_mode = $13,
                trusted_pins = $14,
                memory_floor_bytes = $15,
                component_release = $16
            "#,
        )
        .bind(record.tenant_id)
        .bind(record.workflow_id)
        .bind(record.version)
        .bind(record.build_dir.to_string_lossy().to_string())
        .bind(record.binary_size)
        .bind(record.binary_checksum)
        .bind(env!("BUILD_VERSION"))
        .bind(record.source_checksum)
        .bind(record.package_size)
        .bind(record.compiler_mode)
        .bind(record.track_events)
        .bind(runtara_workflows::TEMPLATE_MAJOR_VERSION)
        .bind(&lowering_mode)
        .bind(record.trusted_pins)
        .bind(record.memory_floor_bytes)
        .bind(current_component_release())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    pub(crate) async fn record_registered_image_id(
        &mut self,
        record: &RegisteredImageRecord<'_>,
    ) -> Result<(), sqlx::Error> {
        let lowering_mode = crate::config::workflow_lowering_tag();
        sqlx::query(
            r#"
            INSERT INTO workflow_compilations
                (tenant_id, workflow_id, version, compiled_at, translated_path, compilation_status, registered_image_id, runtara_version, source_checksum, compiler_mode, track_events, template_major, lowering_mode, trusted_pins, component_release)
            VALUES ($1, $2, $3, NOW(), '', 'success', $4, $5, $6, $7, $8, $9, $10, $11, $12)
            ON CONFLICT (tenant_id, workflow_id, version)
            DO UPDATE SET
                registered_image_id = $4,
                compilation_status = 'success',
                error_message = NULL,
                runtara_version = $5,
                source_checksum = $6,
                compiler_mode = COALESCE($7, workflow_compilations.compiler_mode),
                track_events = $8,
                template_major = $9,
                lowering_mode = $10,
                trusted_pins = $11,
                component_release = $12
            "#,
        )
        .bind(record.tenant_id)
        .bind(record.workflow_id)
        .bind(record.version)
        .bind(record.image_id)
        .bind(env!("BUILD_VERSION"))
        .bind(record.source_checksum)
        .bind(record.compiler_mode)
        .bind(record.track_events)
        .bind(runtara_workflows::TEMPLATE_MAJOR_VERSION)
        .bind(&lowering_mode)
        .bind(record.trusted_pins)
        .bind(current_component_release())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_failure(
        &mut self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        error_message: &str,
        source_checksum: &str,
        track_events: bool,
        trusted_pins: Option<&[String]>,
    ) -> Result<bool, sqlx::Error> {
        let lowering_mode = crate::config::workflow_lowering_tag();
        let result = sqlx::query(
            r#"
            INSERT INTO workflow_compilations
                (tenant_id, workflow_id, version, compilation_status, translated_path, compiled_at, error_message, runtara_version, source_checksum, track_events, template_major, lowering_mode, compiler_build, trusted_pins, component_release)
            VALUES ($1, $2, $3, 'failed', '', NOW(), $4, $5, $6, $7, $8, $9, $10, $12, $13)
            ON CONFLICT (tenant_id, workflow_id, version)
            DO UPDATE SET
                compilation_status = 'failed',
                translated_path = '',
                compiled_at = NOW(),
                error_message = $4,
                runtara_version = $5,
                source_checksum = $6,
                compiler_mode = NULL,
                track_events = $7,
                template_major = $8,
                lowering_mode = $9,
                compiler_build = $10,
                -- Set only for a failure caused by depending on trusted
                -- versions this server does not run; readiness retries it
                -- once they are all installed (a restart onto the matching
                -- bundle), or after a workflow-agent republish releases it.
                trusted_pins = $12,
                component_release = $13,
                -- A failed row never attests that a previously registered
                -- image remains executable.
                registered_image_id = NULL,
                wasm_size = NULL,
                wasm_checksum = NULL,
                package_size = NULL
            -- Keep a still-valid successful artifact when a forced rebuild of
            -- the same current source and event-tracking mode fails. A
            -- success written before registration has no usable image,
            -- though, and must become the failure that registration just
            -- reported. Likewise, an old registered artifact whose
            -- provenance no longer matches the current source must not mask
            -- the current failure.
            WHERE workflow_compilations.compilation_status <> 'success'
               OR workflow_compilations.registered_image_id IS NULL
               OR workflow_compilations.source_checksum
                    IS DISTINCT FROM EXCLUDED.source_checksum
               OR workflow_compilations.track_events
                    IS DISTINCT FROM EXCLUDED.track_events
               OR workflow_compilations.template_major
                    IS DISTINCT FROM EXCLUDED.template_major
               OR workflow_compilations.lowering_mode
                    IS DISTINCT FROM EXCLUDED.lowering_mode
               OR workflow_compilations.component_release
                    IS DISTINCT FROM EXCLUDED.component_release
               -- An artifact pinning a trusted built-in version this server
               -- no longer has is not ready either, so it must not mask the
               -- failure of the rebuild that was meant to replace it.
               OR workflow_compilations.trusted_pins IS NULL
               OR NOT (workflow_compilations.trusted_pins <@ $11::text[])
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .bind(error_message)
        .bind(env!("BUILD_VERSION"))
        .bind(source_checksum)
        .bind(track_events)
        .bind(runtara_workflows::TEMPLATE_MAJOR_VERSION)
        .bind(&lowering_mode)
        .bind(compiler_build_id())
        .bind(installed_trusted_pins())
        .bind(trusted_pins)
        .bind(current_component_release())
        .execute(&mut *self.transaction)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    pub(crate) async fn commit(self) -> Result<(), sqlx::Error> {
        self.transaction.commit().await
    }
}

#[allow(dead_code)]
impl WorkflowRepository {
    /// Create a new WorkflowRepository
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Get a reference to the database pool
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // ============================================================================
    // Workflow Metadata Operations
    // ============================================================================

    /// Create a new workflow metadata entry
    /// Returns (created_at, updated_at) timestamps
    /// Note: name/description are now stored in the execution graph, not in the workflows table
    pub async fn create(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        created_by: Option<&str>,
        slug: &str,
        path: &str,
    ) -> Result<(DateTime<Utc>, DateTime<Utc>), sqlx::Error> {
        self.create_with_placement(tenant_id, workflow_id, created_by, slug, path, None, &[])
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_with_placement(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        created_by: Option<&str>,
        slug: &str,
        path: &str,
        space_id: Option<&str>,
        tags: &[String],
    ) -> Result<(DateTime<Utc>, DateTime<Utc>), sqlx::Error> {
        let tags_json = serde_json::to_value(tags).unwrap_or_else(|_| serde_json::json!([]));
        // Runtime query (not the `query!` macro) so adding `created_by`/`slug`/`path`/`space_id`/`tags`
        // needs no offline sqlx cache regeneration.
        let row: (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            r#"
            INSERT INTO workflows (tenant_id, workflow_id, version_count, latest_version, created_by, slug, path, space_id, tags)
            VALUES ($1, $2, 0, 0, $3, $4, $5, $6, $7)
            ON CONFLICT (tenant_id, workflow_id) DO UPDATE
            SET updated_at = NOW()
            RETURNING created_at, updated_at
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(created_by)
        .bind(slug)
        .bind(path)
        .bind(space_id)
        .bind(tags_json)
        .fetch_one(&self.pool)
        .await?;

        Ok((row.0, row.1))
    }

    /// Whether `slug` is already taken by ANY workflow row in the tenant —
    /// including soft-deleted ones: a deleted workflow reserves its slug (a
    /// published capability id must not be silently reusable).
    /// The workflow holding `slug` in the tenant, and whether it is deleted:
    /// a deleted workflow keeps its slug (docs/workflow-slug-plan.md,
    /// decision 4).
    pub async fn slug_holder(
        &self,
        tenant_id: &str,
        slug: &str,
    ) -> Result<Option<(String, bool)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT workflow_id, deleted_at IS NOT NULL FROM workflows WHERE tenant_id = $1 AND slug = $2",
        )
        .bind(tenant_id)
        .bind(slug)
        .fetch_optional(&self.pool)
        .await
    }

    pub async fn slug_exists(&self, tenant_id: &str, slug: &str) -> Result<bool, sqlx::Error> {
        let row: (bool,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM workflows WHERE tenant_id = $1 AND slug = $2)",
        )
        .bind(tenant_id)
        .bind(slug)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Live workflows whose slug folds (case-insensitive, `_` as `-`) onto one
    /// of `ids`, as `(tenant_id, workflow_id, slug)`.
    pub async fn list_slugs_folding_onto(
        &self,
        ids: &[&str],
    ) -> Result<Vec<(String, String, String)>, sqlx::Error> {
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        sqlx::query_as(
            "SELECT tenant_id, workflow_id, slug FROM workflows \
             WHERE deleted_at IS NULL AND slug IS NOT NULL \
               AND replace(lower(slug), '_', '-') = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
    }

    /// The live workflow that has `slug` in the tenant.
    pub async fn find_by_slug(
        &self,
        tenant_id: &str,
        slug: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT workflow_id FROM workflows \
             WHERE tenant_id = $1 AND slug = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(workflow_id,)| workflow_id))
    }

    /// Read a workflow's slug from the identity row.
    pub async fn get_slug(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT slug FROM workflows WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(slug,)| slug))
    }

    /// Write a workflow's slug (identity-level; never rides the graph-JSON
    /// write path). The unique index `idx_workflows_tenant_slug` enforces
    /// per-tenant uniqueness — a violation surfaces as a database error the
    /// service maps to Conflict.
    pub async fn set_slug(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        slug: &str,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE workflows SET slug = $3, updated_at = NOW() WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(slug)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Rows still missing a slug, with the name from their current-or-latest
    /// definition — the startup backfill's work list. Soft-deleted rows are
    /// left NULL (they never published a capability id).
    pub async fn list_missing_slugs(
        &self,
    ) -> Result<Vec<(String, String, Option<String>)>, sqlx::Error> {
        let query = format!(
            r#"
            SELECT w.tenant_id, w.workflow_id, wd.definition->>'name'
            FROM workflows w
            LEFT JOIN workflow_definitions wd
              ON wd.tenant_id = w.tenant_id
             AND wd.workflow_id = w.workflow_id
             AND wd.version = {}
            WHERE w.slug IS NULL AND w.deleted_at IS NULL
            "#,
            current_version_sql("w")
        );
        let rows: Vec<(String, String, Option<String>)> =
            sqlx::query_as(&query).fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Create an initial version (version 1) for a new workflow with an empty graph
    /// The name and description are embedded in the execution graph
    pub async fn create_initial_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        name: &str,
        description: &str,
        memory_mb: u32,
        track_events: bool,
    ) -> Result<(), sqlx::Error> {
        let initial_definition = serde_json::json!({
            "name": name,
            "description": description,
            "steps": {},
            "executionPlan": [],
            "entryPoint": null
        });
        let definition_bytes = serde_json::to_vec(&initial_definition).unwrap_or_default();
        let file_size = definition_bytes.len();

        sqlx::query(
            r#"
            INSERT INTO workflow_definitions (tenant_id, workflow_id, version, definition, file_size, memory_mb, track_events)
            VALUES ($1, $2, 1, $3, $4, $5, $6)
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(initial_definition)
        .bind(file_size as i32)
        .bind(memory_mb as i32)
        .bind(track_events)
        .execute(&self.pool)
        .await?;

        // Point the workflow row at the version we just inserted. Without this,
        // `workflows.latest_version` stays at 0 (the value `create()` set) and
        // `get_current_or_latest_version` then asks for definition v=0, which
        // doesn't exist — every subsequent read 404s.
        sqlx::query!(
            r#"
            UPDATE workflows
            SET latest_version = 1,
                version_count = 1,
                updated_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2
            "#,
            tenant_id,
            workflow_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// The `created_by` (owner) of a workflow, for `Own`-scoped authorization. `None` when the
    /// workflow does not exist or predates ownership tracking (NULL `created_by`).
    pub async fn owner(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let owner: Option<Option<String>> = sqlx::query_scalar(
            "SELECT created_by FROM workflows WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(owner.flatten())
    }

    /// Get the latest version number for a workflow
    pub async fn get_latest_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<i32>, sqlx::Error> {
        let row = sqlx::query!(
            r#"
            SELECT latest_version
            FROM workflows
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.and_then(|r| r.latest_version))
    }

    /// Get the current (active) version number for a workflow: the one
    /// chosen, else the latest that is not known to fail to compile, else the
    /// latest (see [`current_version_sql`]).
    pub async fn get_current_or_latest_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<i32>, sqlx::Error> {
        let query = format!(
            "SELECT {} FROM workflows w \
             WHERE w.tenant_id = $1 AND w.workflow_id = $2 AND w.deleted_at IS NULL",
            current_version_sql("w")
        );
        let version: Option<Option<i32>> = sqlx::query_scalar(&query)
            .bind(tenant_id)
            .bind(workflow_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(version.flatten())
    }

    /// The latest version of a workflow that is not known to fail to compile,
    /// else the latest: what a run that names no version runs when none was
    /// chosen through the engine.
    pub async fn get_latest_runnable_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<i32>, sqlx::Error> {
        let query = format!(
            "SELECT COALESCE({}, w.latest_version) FROM workflows w \
             WHERE w.tenant_id = $1 AND w.workflow_id = $2 AND w.deleted_at IS NULL",
            latest_runnable_version_sql("w")
        );
        let version: Option<Option<i32>> = sqlx::query_scalar(&query)
            .bind(tenant_id)
            .bind(workflow_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(version.flatten())
    }

    /// Check if a workflow exists (not soft-deleted)
    pub async fn exists(&self, tenant_id: &str, workflow_id: &str) -> Result<bool, sqlx::Error> {
        let row = sqlx::query!(
            r#"
            SELECT 1 as "exists!"
            FROM workflows
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.is_some())
    }

    /// List all workflows (metadata only) with pagination and optional folder filtering
    /// Returns (list of workflows, total count)
    /// Note: name/description are extracted from the execution graph (definition)
    ///
    /// # Arguments
    /// * `page` - 0-based page number; page 0 is the first page.
    /// * `path` - Optional folder path filter. If None, returns all workflows (backward compatible).
    ///   If Some, filters by exact path match (recursive=false) or prefix match (recursive=true).
    /// * `recursive` - If true and path is provided, includes workflows in subfolders.
    #[allow(clippy::type_complexity)]
    pub async fn list(
        &self,
        tenant_id: &str,
        page: i32,
        page_size: i32,
        path: Option<&str>,
        recursive: bool,
        search: Option<&str>,
    ) -> Result<(Vec<WorkflowDto>, i64), sqlx::Error> {
        let offset = page * page_size;

        // Build path filter value
        let (_, _, path_value) = match (path, recursive) {
            (None, _) => ("".to_string(), "".to_string(), None),
            (Some(p), false) => (
                " AND s.path = $2".to_string(),
                " AND s.path = $4".to_string(),
                Some(p.to_string()),
            ),
            (Some(p), true) => (
                " AND s.path LIKE $2".to_string(),
                " AND s.path LIKE $4".to_string(),
                Some(format!("{}%", p)),
            ),
        };

        // Build search filter — searches workflow name in the definition JSON
        let search_value = search
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("%{}%", s.to_lowercase()));

        // Collect all bind values in order for dynamic query building
        // Count query always starts with $1 = tenant_id
        let mut count_conditions = String::new();
        let mut main_conditions = String::new();
        let mut count_bind_idx = 2u32; // next available param for count
        let mut main_bind_idx = 4u32; // next available param for main (after $1=tenant, $2=limit, $3=offset)

        // Both queries need the definition join when search is used
        let count_join = if search_value.is_some() {
            format!(
                " LEFT JOIN workflow_definitions sd ON s.tenant_id = sd.tenant_id AND s.workflow_id = sd.workflow_id AND {} = sd.version",
                current_version_sql("s")
            )
        } else {
            String::new()
        };

        if path_value.is_some() {
            count_conditions.push_str(&format!(
                " AND s.path {} ${}",
                if recursive { "LIKE" } else { "=" },
                count_bind_idx
            ));
            count_bind_idx += 1;
            main_conditions.push_str(&format!(
                " AND s.path {} ${}",
                if recursive { "LIKE" } else { "=" },
                main_bind_idx
            ));
            main_bind_idx += 1;
        }
        if search_value.is_some() {
            count_conditions.push_str(&format!(
                " AND LOWER(sd.definition->>'name') LIKE ${}",
                count_bind_idx
            ));
            // count_bind_idx += 1; // last param
            main_conditions.push_str(&format!(
                " AND LOWER(sd.definition->>'name') LIKE ${}",
                main_bind_idx
            ));
            // main_bind_idx += 1; // last param
        }

        // Get total count
        let count_start = std::time::Instant::now();
        tracing::debug!("repo.list: starting count query");

        let count_query = format!(
            r#"
            SELECT COUNT(*) as count
            FROM workflows s{}
            WHERE s.tenant_id = $1 AND s.deleted_at IS NULL{}
            "#,
            count_join, count_conditions
        );

        let mut count_q = sqlx::query_scalar(&count_query).bind(tenant_id);
        if let Some(ref pv) = path_value {
            count_q = count_q.bind(pv);
        }
        if let Some(ref sv) = search_value {
            count_q = count_q.bind(sv);
        }
        let total_count: i64 = count_q.fetch_one(&self.pool).await?;

        tracing::debug!(
            duration_ms = count_start.elapsed().as_millis(),
            "repo.list: count query completed"
        );

        // Get paginated results
        let main_query_start = std::time::Instant::now();
        tracing::debug!("repo.list: starting main query");

        let main_query = format!(
            r#"
            SELECT s.workflow_id, s.latest_version, {current} AS current_version, s.created_at, s.updated_at,
                   sd.memory_mb, sd.track_events,
                   sd.definition,
                   s.path, s.slug,
                   sd.lisp_source,
                   s.space_id, COALESCE(s.tags, '[]'::jsonb)
            FROM workflows s
            LEFT JOIN workflow_definitions sd ON s.tenant_id = sd.tenant_id
                AND s.workflow_id = sd.workflow_id
                AND {current} = sd.version
            WHERE s.tenant_id = $1 AND s.deleted_at IS NULL{}
            ORDER BY s.updated_at DESC
            LIMIT $2 OFFSET $3
            "#,
            main_conditions,
            current = current_version_sql("s"),
        );

        let mut main_q = sqlx::query_as(&main_query)
            .bind(tenant_id)
            .bind(page_size as i64)
            .bind(offset as i64);
        if let Some(ref pv) = path_value {
            main_q = main_q.bind(pv);
        }
        if let Some(ref sv) = search_value {
            main_q = main_q.bind(sv);
        }

        let rows: Vec<(
            String,         // workflow_id
            Option<i32>,    // latest_version
            Option<i32>,    // current_version
            DateTime<Utc>,  // created_at
            DateTime<Utc>,  // updated_at
            Option<i32>,    // memory_mb
            Option<bool>,   // track_events
            Option<Value>,  // definition (execution_graph)
            String,         // path
            Option<String>, // slug
            Option<String>, // lisp_source
            Option<String>, // space_id
            Value,          // tags
        )> = main_q.fetch_all(&self.pool).await?;

        tracing::debug!(
            duration_ms = main_query_start.elapsed().as_millis(),
            row_count = rows.len(),
            "repo.list: main query completed"
        );

        let workflows = rows
            .iter()
            .map(|row| {
                let memory_mb = row.5.map_or(DEFAULT_MEMORY_MB, |mb| mb as u32);
                let current_version = row.2.unwrap_or_else(|| row.1.unwrap_or(0));

                // Extract name, description, schemas, variables, and execution_timeout from execution_graph
                let execution_graph = row.7.clone().unwrap_or(serde_json::json!({}));
                let name = execution_graph
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let description = execution_graph
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let input_schema = execution_graph
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or(serde_json::json!({}));
                let output_schema = execution_graph
                    .get("outputSchema")
                    .cloned()
                    .unwrap_or(serde_json::json!({}));
                let state_schema = state_schema_from_definition(&execution_graph);
                let variables = execution_graph
                    .get("variables")
                    .cloned()
                    .unwrap_or(serde_json::json!([]));
                let execution_timeout = execution_timeout_from_definition(&execution_graph)
                    .ok()
                    .flatten()
                    .map(|timeout| i64::from(timeout.as_secs()));

                WorkflowDto {
                    id: row.0.clone(),
                    created: row.3.to_rfc3339(),
                    updated: row.4.to_rfc3339(),
                    started: None,
                    finished: None,
                    execution_time: None,
                    execution_timeout,
                    name,
                    description,
                    execution_graph: serde_json::json!({}),
                    lisp_source: None,
                    layout_sidecar: None,
                    input_schema,
                    output_schema,
                    state_schema,
                    variables,
                    current_version_number: current_version,
                    last_version_number: row.1.unwrap_or(0),
                    memory_mb,
                    track_events: row.6.unwrap_or(false),
                    notes: Vec::new(), // Empty for list view (no execution graph loaded)
                    path: row.8.clone(),
                    slug: row.9.clone(),
                    supports_chat: row
                        .10
                        .as_deref()
                        .and_then(|src| runtara_dsl::lisp_steps::parse_workflow(src).ok())
                        .map_or_else(
                            || graph_supports_chat(&execution_graph),
                            |wf| runtara_dsl::lisp_steps::summary::supports_chat(&wf),
                        ),
                    space_id: row.11.clone(),
                    tags: serde_json::from_value(row.12.clone()).unwrap_or_default(),
                }
            })
            .collect();

        Ok((workflows, total_count))
    }

    /// Get a specific workflow by ID and optional version
    /// If version is None, returns the current version (or latest if current is not set)
    /// Note: name/description are extracted from the execution graph (definition)
    #[allow(clippy::type_complexity)]
    pub async fn get_by_id(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<Option<WorkflowDto>, sqlx::Error> {
        // Determine which version to fetch
        let version_to_fetch = if let Some(v) = version {
            v
        } else {
            // Get current version (falls back to latest if not set)
            match self
                .get_current_or_latest_version(tenant_id, workflow_id)
                .await?
            {
                Some(v) => v,
                None => return Ok(None), // Workflow not found
            }
        };

        // Query workflow definition and metadata
        // The definition column in workflow_definitions IS the execution_graph
        // name/description are now extracted from the definition JSON
        let row: Option<(
            Value,          // definition (execution_graph)
            DateTime<Utc>,  // created_at
            DateTime<Utc>,  // updated_at
            i32,            // memory_mb
            bool,           // track_events
            Option<i32>,    // latest_version
            Option<i32>,    // current_version
            String,         // path
            Option<String>, // slug
            Option<String>, // lisp_source
            Option<Value>,  // layout_sidecar
            Option<String>, // space_id
            Value,          // tags
        )> = sqlx::query_as(&format!(
            r#"
            SELECT sd.definition, sd.created_at, sd.updated_at, sd.memory_mb, sd.track_events,
                   s.latest_version, {} AS current_version, s.path, s.slug,
                   sd.lisp_source, sd.layout_sidecar,
                   s.space_id, COALESCE(s.tags, '[]'::jsonb)
            FROM workflow_definitions sd
            JOIN workflows s ON sd.tenant_id = s.tenant_id AND sd.workflow_id = s.workflow_id
            WHERE sd.tenant_id = $1 AND sd.workflow_id = $2 AND sd.version = $3
            AND sd.deleted_at IS NULL AND s.deleted_at IS NULL
            "#,
            current_version_sql("s")
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version_to_fetch)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| {
            let memory_mb = r.3 as u32;
            let current_version = r.6.unwrap_or_else(|| r.5.unwrap_or(0));

            // Extract name, description, schemas, variables, and execution_timeout from the definition (which is the execution_graph)
            let execution_graph = &r.0;
            let name = execution_graph
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let description = execution_graph
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let input_schema = execution_graph
                .get("inputSchema")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let output_schema = execution_graph
                .get("outputSchema")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let state_schema = state_schema_from_definition(execution_graph);
            let variables = execution_graph
                .get("variables")
                .cloned()
                .unwrap_or(serde_json::json!([]));
            let execution_timeout = execution_timeout_from_definition(execution_graph)
                .ok()
                .flatten()
                .map(|timeout| i64::from(timeout.as_secs()));

            WorkflowDto {
                id: workflow_id.to_string(),
                created: r.1.to_rfc3339(),
                updated: r.2.to_rfc3339(),
                started: None,
                finished: None,
                execution_time: None,
                execution_timeout,
                name,
                description,
                execution_graph: r.0.clone(),
                lisp_source: r.9.clone(),
                layout_sidecar: r.10.clone(),
                input_schema,
                output_schema,
                state_schema,
                variables,
                current_version_number: current_version,
                last_version_number: r.5.unwrap_or(0),
                memory_mb,
                track_events: r.4,
                notes: Note::extract_from_execution_graph(&r.0),
                path: r.7.clone(),
                slug: r.8.clone(),
                supports_chat: r
                    .9
                    .as_deref()
                    .and_then(|src| runtara_dsl::lisp_steps::parse_workflow(src).ok())
                    .map_or_else(
                        || graph_supports_chat(execution_graph),
                        |wf| runtara_dsl::lisp_steps::summary::supports_chat(&wf),
                    ),
                space_id: r.11.clone(),
                tags: serde_json::from_value(r.12.clone()).unwrap_or_default(),
            }
        }))
    }

    // ============================================================================
    // Workflow Definition (Version) Operations
    // ============================================================================

    /// Create a new version of a workflow
    /// Returns the new version number
    pub async fn create_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        definition: &Value,
    ) -> Result<i32, sqlx::Error> {
        // Calculate file size from JSON definition
        let definition_bytes = serde_json::to_vec(definition).unwrap_or_default();
        let file_size = definition_bytes.len();

        // Get the next version number
        let next_version_row = sqlx::query!(
            r#"
            SELECT COALESCE(MAX(version), 0) + 1 as "next_version!"
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2
            "#,
            tenant_id,
            workflow_id
        )
        .fetch_one(&self.pool)
        .await?;

        let version_num = next_version_row.next_version;

        // Insert workflow definition
        sqlx::query!(
            r#"
            INSERT INTO workflow_definitions (tenant_id, workflow_id, version, definition, file_size)
            VALUES ($1, $2, $3, $4, $5)
            "#,
            tenant_id,
            workflow_id,
            version_num,
            definition,
            file_size as i32
        )
        .execute(&self.pool)
        .await?;

        Ok(version_num)
    }

    /// Get a specific version of a workflow definition
    pub async fn get_definition(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<Value>, sqlx::Error> {
        let row = sqlx::query!(
            r#"
            SELECT definition
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id,
            version
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| r.definition))
    }

    /// Get workflow definition and track-events mode.
    pub async fn get_definition_with_track_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<(Value, bool)>, sqlx::Error> {
        let row: Option<(Value, bool)> = sqlx::query_as(
            r#"
            SELECT definition, track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Get workflow definition, memory (MiB), and track-events mode.
    pub async fn get_definition_with_memory(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<(Value, u32, bool)>, sqlx::Error> {
        let row: Option<(Value, i32, bool)> = sqlx::query_as(
            r#"
            SELECT definition, memory_mb, track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| (r.0, r.1 as u32, r.2)))
    }

    /// Get workflow definition JSON, optional native Lisp source, memory (MiB), and track-events.
    pub async fn get_definition_with_lisp_and_memory(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<(Value, Option<String>, u32, bool)>, sqlx::Error> {
        let row: Option<(Value, Option<String>, i32, bool)> = sqlx::query_as(
            r#"
            SELECT definition, lisp_source, memory_mb, track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| (r.0, r.1, r.2 as u32, r.3)))
    }

    /// Get workflow definition JSON and optional native Lisp source.
    pub async fn get_definition_with_lisp(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<(Value, Option<String>)>, sqlx::Error> {
        sqlx::query_as(
            r#"
            SELECT definition, lisp_source
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await
    }

    /// Check if a specific version exists
    pub async fn version_exists(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<bool, sqlx::Error> {
        let row = sqlx::query!(
            r#"
            SELECT 1 as "exists!"
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id,
            version
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.is_some())
    }

    /// List all versions of a workflow with compilation status
    pub async fn list_versions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Vec<WorkflowVersionInfoDto>, sqlx::Error> {
        // JOIN to workflow_compilations is unconditional now (previously
        // filtered to `compilation_status = 'success'`, which collapsed
        // failed and never-attempted into the same shape and stranded the
        // user with no way to retry a failed row from the UI). We expose
        // the raw status + error_message so the frontend can distinguish.
        // `compilation_status` remains raw diagnostic state. `compiled`, on
        // the other hand, is an execution-facing promise and must only be set
        // for an image whose source and instrumentation mode still match the
        // definition shown on this row.
        let rows: Vec<WorkflowVersionRow> = sqlx::query_as(&format!(
            r#"
            SELECT
                sd.version,
                sd.created_at,
                sd.updated_at,
                sd.track_events,
                sc.compiled_at,
                {current} AS current_version,
                s.latest_version,
                sc.wasm_size,
                sc.package_size,
                sc.compilation_status,
                sc.error_message,
                sc.registered_image_id,
                sc.source_checksum,
                sc.track_events AS compiled_track_events,
                sc.template_major AS compiled_template_major,
                sc.lowering_mode AS compiled_lowering_mode,
                sc.trusted_pins AS compiled_trusted_pins,
                sc.component_release AS compiled_component_release,
                sc.memory_floor_bytes,
                sd.definition,
                sd.lisp_source
            FROM workflow_definitions sd
            LEFT JOIN workflow_compilations sc
                ON sd.tenant_id = sc.tenant_id
                AND sd.workflow_id = sc.workflow_id
                AND sd.version = sc.version
            JOIN workflows s
                ON sd.tenant_id = s.tenant_id
                AND sd.workflow_id = s.workflow_id
            WHERE sd.tenant_id = $1
                AND sd.workflow_id = $2
                AND sd.deleted_at IS NULL
            ORDER BY sd.version ASC
            "#,
            current = current_version_sql("s")
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_all(&self.pool)
        .await?;

        let versions = rows
            .iter()
            .map(|row| {
                // The current version: the one chosen, else the latest not known
                // to fail to compile (`current_version_sql`), else the latest.
                let current_version = row
                    .current_version
                    .unwrap_or_else(|| row.latest_version.unwrap_or(0));
                let is_active = row.version == current_version;
                let compilation_status = row.compilation_status.clone();
                let current_checksum =
                    workflow_source_checksum(&row.definition, row.lisp_source.as_deref());
                let is_compiled = compilation_status.as_deref() == Some("success")
                    && row.registered_image_id.is_some()
                    && row.source_checksum.as_deref() == Some(current_checksum.as_str())
                    && row.compiled_track_events == Some(row.track_events)
                    && compiler_provenance_matches(
                        row.compiled_template_major.as_deref(),
                        row.compiled_lowering_mode.as_deref(),
                        row.compiled_component_release.as_deref(),
                    )
                    && trusted_pins_installed(row.compiled_trusted_pins.as_deref());

                WorkflowVersionInfoDto {
                    workflow_id: workflow_id.to_string(),
                    version_id: format!("{}-v{}", workflow_id, row.version),
                    version_number: row.version,
                    created_at: row.created_at.to_rfc3339(),
                    updated_at: row.updated_at.to_rfc3339(),
                    track_events: row.track_events,
                    is_active,
                    compiled: is_compiled,
                    // compiled_at is also stamped on failure, so only emit
                    // it when the row genuinely compiled to avoid mislabeling.
                    compiled_at: if is_compiled {
                        row.compiled_at.map(|t| t.to_rfc3339())
                    } else {
                        None
                    },
                    wasm_size: if is_compiled { row.wasm_size } else { None },
                    package_size: if is_compiled { row.package_size } else { None },
                    memory_floor_bytes: if is_compiled {
                        row.memory_floor_bytes
                    } else {
                        None
                    },
                    compilation_status,
                    error_message: row.error_message.clone(),
                }
            })
            .collect();

        Ok(versions)
    }

    // ============================================================================
    // Folder Operations
    // ============================================================================

    /// Update the path (folder) of a workflow
    /// Set a workflow's space and/or tags; `None` leaves each as it is. `false` when there is
    /// no such workflow.
    pub async fn update_placement(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        space_id: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<bool, sqlx::Error> {
        let tags = tags.map(|tags| serde_json::json!(tags));
        let updated = sqlx::query(
            "UPDATE workflows \
             SET space_id = COALESCE($3, space_id), tags = COALESCE($4, tags), updated_at = NOW() \
             WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(space_id)
        .bind(tags)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    pub async fn update_path(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        path: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE workflows
            SET path = $3, updated_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id,
            path
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// List every distinct folder path for a tenant with the number of
    /// workflows sitting directly at each, in alphabetical order.
    ///
    /// The count rides along with the path because callers invariably want
    /// both, and this is already a full scan of the tenant's workflows —
    /// grouping is free next to fetching the workflows themselves.
    pub async fn list_folders(&self, tenant_id: &str) -> Result<Vec<(String, i64)>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT path, COUNT(*) AS "workflow_count!"
            FROM workflows
            WHERE tenant_id = $1 AND deleted_at IS NULL
            GROUP BY path
            ORDER BY path
            "#,
            tenant_id
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| (r.path, r.workflow_count))
            .collect())
    }

    /// Rename a folder by updating all workflow paths that start with the old path
    /// Returns the number of workflows updated
    pub async fn rename_folder(
        &self,
        tenant_id: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<u64, sqlx::Error> {
        // Update all paths that start with old_path
        // For example: renaming /Sales/ to /Revenue/ will update:
        // - /Sales/ -> /Revenue/
        // - /Sales/Shopify/ -> /Revenue/Shopify/
        let result = sqlx::query!(
            r#"
            UPDATE workflows
            SET path = $3 || SUBSTRING(path FROM LENGTH($2) + 1),
                updated_at = NOW()
            WHERE tenant_id = $1 AND path LIKE $2 || '%' AND deleted_at IS NULL
            "#,
            tenant_id,
            old_path,
            new_path
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    // ============================================================================
    // Workflow Cloning
    // ============================================================================

    /// Clone a workflow with all its versions to a new workflow ID
    /// The new name is embedded in the cloned execution graphs
    /// Returns the number of versions copied
    pub async fn clone(
        &self,
        tenant_id: &str,
        source_id: &str,
        new_id: &str,
        new_name: &str,
    ) -> Result<usize, sqlx::Error> {
        // Fetch all versions of the source workflow
        let source_versions = sqlx::query!(
            r#"
            SELECT version, definition, file_size
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            ORDER BY version ASC
            "#,
            tenant_id,
            source_id
        )
        .fetch_all(&self.pool)
        .await?;

        if source_versions.is_empty() {
            return Ok(0);
        }

        // Create the new workflow metadata
        let latest_version = source_versions.last().map(|v| v.version).unwrap_or(0);
        sqlx::query!(
            r#"
            INSERT INTO workflows (tenant_id, workflow_id, version_count, latest_version)
            VALUES ($1, $2, $3, $4)
            "#,
            tenant_id,
            new_id,
            source_versions.len() as i32,
            latest_version
        )
        .execute(&self.pool)
        .await?;

        // Clone all versions, updating the name in each execution graph
        let mut versions_copied = 0;
        for version_data in &source_versions {
            // Update name in the cloned execution graph
            let mut cloned_definition = version_data.definition.clone();
            if let Some(obj) = cloned_definition.as_object_mut() {
                obj.insert("name".to_string(), serde_json::json!(new_name));
            }
            let cloned_bytes = serde_json::to_vec(&cloned_definition).unwrap_or_default();
            let cloned_size = cloned_bytes.len() as i32;

            sqlx::query!(
                r#"
                INSERT INTO workflow_definitions (tenant_id, workflow_id, version, definition, file_size)
                VALUES ($1, $2, $3, $4, $5)
                "#,
                tenant_id,
                new_id,
                version_data.version,
                &cloned_definition,
                cloned_size
            )
            .execute(&self.pool)
            .await?;

            versions_copied += 1;
        }

        Ok(versions_copied)
    }

    // ============================================================================
    // Compilation Operations
    // ============================================================================

    /// Lock the current definition only when it is exactly the source this
    /// compilation attempt consumed.
    ///
    /// Callers that register a runtime image keep the returned transaction open
    /// through registration and image-ID attachment. Environment replaces an
    /// image in place by name, so releasing this lock before registration would
    /// still permit an older source to overwrite a newer artifact's bytes.
    pub(crate) async fn lock_current_compilation_source(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        definition: &Value,
        track_events: bool,
    ) -> Result<Option<CompilationWriteGuard<'_>>, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        let current: Option<i32> = sqlx::query_scalar(
            r#"
            SELECT 1
            FROM workflow_definitions
            WHERE tenant_id = $1
              AND workflow_id = $2
              AND version = $3
              AND deleted_at IS NULL
              AND definition = $4
              AND track_events = $5
            FOR UPDATE
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .bind(definition)
        .bind(track_events)
        .fetch_optional(&mut *transaction)
        .await?;

        if current.is_some() {
            Ok(Some(CompilationWriteGuard { transaction }))
        } else {
            transaction.rollback().await?;
            Ok(None)
        }
    }

    /// Record successful compilation in the database
    ///
    /// Stores binary path, checksum, and metadata in workflow_compilations table.
    /// The binary itself is stored on filesystem, not in the database. Returns
    /// `false` when the source was superseded before completion.
    pub async fn record_compilation_success(
        &self,
        record: CompilationSuccessRecord<'_>,
    ) -> Result<bool, sqlx::Error> {
        let Some(mut guard) = self
            .lock_current_compilation_source(
                record.tenant_id,
                record.workflow_id,
                record.version,
                record.definition,
                record.track_events,
            )
            .await?
        else {
            return Ok(false);
        };

        guard.record_success(&record).await?;
        guard.commit().await?;
        Ok(true)
    }

    /// Record the registered image ID from runtara-environment
    ///
    /// Upserts the workflow_compilations table with the image_id returned
    /// from runtara-environment registration. Returns `false` when the source
    /// was superseded before the attachment could be persisted.
    pub async fn record_registered_image_id(
        &self,
        record: RegisteredImageRecord<'_>,
    ) -> Result<bool, sqlx::Error> {
        let Some(mut guard) = self
            .lock_current_compilation_source(
                record.tenant_id,
                record.workflow_id,
                record.version,
                record.definition,
                record.track_events,
            )
            .await?
        else {
            return Ok(false);
        };

        guard.record_registered_image_id(&record).await?;
        guard.commit().await?;
        Ok(true)
    }

    /// Persist a compile failure only if the definition and instrumentation
    /// mode that failed are still current. Returns `false` for a superseded
    /// attempt or when a valid registered success is intentionally retained.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_compilation_failure(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        definition: &Value,
        source_checksum: &str,
        track_events: bool,
        error_message: &str,
    ) -> Result<bool, sqlx::Error> {
        self.record_compilation_failure_with_trusted_pins(
            tenant_id,
            workflow_id,
            version,
            definition,
            source_checksum,
            track_events,
            error_message,
            None,
        )
        .await
    }

    /// Make every recorded failure in `tenant_id` that depends on a trusted
    /// built-in version this server does not run retry once on its next
    /// launch, by clearing the compiler build that makes it authoritative.
    ///
    /// Called after a workflow-agent is republished: a parent refused for
    /// composing a workflow-agent built against an older trusted version
    /// records that stale pin, which no restart installs, so without this it
    /// would stay terminal until a forced recompile. A failure that still
    /// fails is recorded again under the current build and is terminal again.
    /// Returns how many failures were released.
    pub async fn release_stale_trusted_dependency_failures(
        &self,
        tenant_id: &str,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE workflow_compilations
            SET compiler_build = NULL
            WHERE tenant_id = $1
              AND compilation_status = 'failed'
              AND compiler_build IS NOT NULL
              AND trusted_pins IS NOT NULL
              AND NOT (trusted_pins <@ $2::text[])
            "#,
        )
        .bind(tenant_id)
        .bind(installed_trusted_pins())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// [`Self::record_compilation_failure`] for a compile that depends on
    /// trusted built-in versions this server does not run. The failure is
    /// terminal while any of `trusted_pins` stays uninstalled and retries
    /// once they all are, or once
    /// [`Self::release_stale_trusted_dependency_failures`] releases it.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_compilation_failure_with_trusted_pins(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        definition: &Value,
        source_checksum: &str,
        track_events: bool,
        error_message: &str,
        trusted_pins: Option<&[String]>,
    ) -> Result<bool, sqlx::Error> {
        let Some(mut guard) = self
            .lock_current_compilation_source(
                tenant_id,
                workflow_id,
                version,
                definition,
                track_events,
            )
            .await?
        else {
            return Ok(false);
        };

        let recorded = guard
            .record_failure(
                tenant_id,
                workflow_id,
                version,
                error_message,
                source_checksum,
                track_events,
                trusted_pins,
            )
            .await?;
        guard.commit().await?;
        Ok(recorded)
    }

    /// Get the registered image ID for a compiled workflow
    ///
    /// Returns the UUID image_id that was assigned by runtara-environment
    /// during image registration. This is the ID that must be used for
    /// start_instance calls.
    pub async fn get_registered_image_id(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<String>, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            SELECT registered_image_id
            FROM workflow_compilations
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3
                AND compilation_status = 'success'
            "#,
            tenant_id,
            workflow_id,
            version
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(result.and_then(|r| r.registered_image_id))
    }

    /// Every successfully compiled live workflow version of the tenant with
    /// its registered image: `(workflow_id, version, image_id)`.
    pub async fn registered_images(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<(String, i32, String)>, sqlx::Error> {
        sqlx::query_as(
            r#"
            SELECT sc.workflow_id, sc.version, sc.registered_image_id
            FROM workflow_compilations sc
            JOIN workflow_definitions wd
              ON wd.tenant_id = sc.tenant_id
             AND wd.workflow_id = sc.workflow_id
             AND wd.version = sc.version
             AND wd.deleted_at IS NULL
            WHERE sc.tenant_id = $1
              AND sc.compilation_status = 'success'
              AND sc.registered_image_id IS NOT NULL
            ORDER BY sc.workflow_id, sc.version
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn get_fresh_registered_image_id(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<String>, sqlx::Error> {
        let row = sqlx::query(
            r#"
            SELECT sc.registered_image_id,
                   sc.source_checksum,
                   sc.track_events AS compiled_track_events,
                   sc.template_major AS compiled_template_major,
                   sc.lowering_mode AS compiled_lowering_mode,
                   sc.trusted_pins AS compiled_trusted_pins,
                   sc.component_release AS compiled_component_release,
                   wd.definition,
                   wd.lisp_source,
                   wd.track_events AS definition_track_events
            FROM workflow_definitions wd
            LEFT JOIN workflow_compilations sc
              ON sc.tenant_id = wd.tenant_id
             AND sc.workflow_id = wd.workflow_id
             AND sc.version = wd.version
             AND sc.compilation_status = 'success'
            WHERE wd.tenant_id = $1
              AND wd.workflow_id = $2
              AND wd.version = $3
              AND wd.deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let image_id: Option<String> = row.try_get("registered_image_id")?;
        let stored_checksum: Option<String> = row.try_get("source_checksum")?;
        let compiled_track_events: Option<bool> = row.try_get("compiled_track_events")?;
        let compiled_template_major: Option<String> = row.try_get("compiled_template_major")?;
        let compiled_lowering_mode: Option<String> = row.try_get("compiled_lowering_mode")?;
        let compiled_trusted_pins: Option<Vec<String>> = row.try_get("compiled_trusted_pins")?;
        let compiled_component_release: Option<String> =
            row.try_get("compiled_component_release")?;
        let definition: Value = row.try_get("definition")?;
        let lisp_source: Option<String> = row.try_get("lisp_source")?;
        let definition_track_events: bool = row.try_get("definition_track_events")?;
        let current_checksum = workflow_source_checksum(&definition, lisp_source.as_deref());

        Ok(match (image_id, stored_checksum, compiled_track_events) {
            (Some(image_id), Some(stored), Some(compiled_track_events))
                if stored == current_checksum
                    && compiled_track_events == definition_track_events
                    && compiler_provenance_matches(
                        compiled_template_major.as_deref(),
                        compiled_lowering_mode.as_deref(),
                        compiled_component_release.as_deref(),
                    )
                    && trusted_pins_installed(compiled_trusted_pins.as_deref()) =>
            {
                Some(image_id)
            }
            _ => None,
        })
    }

    pub async fn get_fresh_registered_image_id_for_compiler(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        compiler_mode: &str,
        track_events: bool,
    ) -> Result<Option<String>, sqlx::Error> {
        let row = sqlx::query(
            r#"
            SELECT sc.registered_image_id,
                   sc.source_checksum,
                   sc.compiler_mode,
                   sc.track_events AS compiled_track_events,
                   sc.template_major AS compiled_template_major,
                   sc.lowering_mode AS compiled_lowering_mode,
                   sc.trusted_pins AS compiled_trusted_pins,
                   sc.component_release AS compiled_component_release,
                   wd.definition,
                   wd.lisp_source,
                   wd.track_events AS definition_track_events
            FROM workflow_definitions wd
            LEFT JOIN workflow_compilations sc
              ON sc.tenant_id = wd.tenant_id
             AND sc.workflow_id = wd.workflow_id
             AND sc.version = wd.version
             AND sc.compilation_status = 'success'
            WHERE wd.tenant_id = $1
              AND wd.workflow_id = $2
              AND wd.version = $3
              AND wd.deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let image_id: Option<String> = row.try_get("registered_image_id")?;
        let stored_checksum: Option<String> = row.try_get("source_checksum")?;
        let stored_compiler_mode: Option<String> = row.try_get("compiler_mode")?;
        let compiled_track_events: Option<bool> = row.try_get("compiled_track_events")?;
        let compiled_template_major: Option<String> = row.try_get("compiled_template_major")?;
        let compiled_lowering_mode: Option<String> = row.try_get("compiled_lowering_mode")?;
        let compiled_trusted_pins: Option<Vec<String>> = row.try_get("compiled_trusted_pins")?;
        let compiled_component_release: Option<String> =
            row.try_get("compiled_component_release")?;
        let definition: Value = row.try_get("definition")?;
        let lisp_source: Option<String> = row.try_get("lisp_source")?;
        let definition_track_events: bool = row.try_get("definition_track_events")?;
        let current_checksum = workflow_source_checksum(&definition, lisp_source.as_deref());

        Ok(
            match (
                image_id,
                stored_checksum,
                stored_compiler_mode,
                compiled_track_events,
            ) {
                (
                    Some(image_id),
                    Some(stored_checksum),
                    Some(stored_compiler_mode),
                    Some(compiled_track_events),
                ) if stored_checksum == current_checksum
                    && stored_compiler_mode == compiler_mode
                    && compiled_track_events == definition_track_events
                    && compiled_track_events == track_events
                    && compiler_provenance_matches(
                        compiled_template_major.as_deref(),
                        compiled_lowering_mode.as_deref(),
                        compiled_component_release.as_deref(),
                    )
                    && trusted_pins_installed(compiled_trusted_pins.as_deref()) =>
                {
                    Some(image_id)
                }
                _ => None,
            },
        )
    }

    /// Update workflow by creating a new version
    ///
    /// Creates a new version of the workflow.
    /// Note: name/description are now stored in the execution graph (definition), not in the workflows table.
    /// Returns the new version number.
    pub async fn update_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        definition: &Value,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
    ) -> Result<i32, sqlx::Error> {
        let definition_bytes = serde_json::to_vec(definition).unwrap_or_default();
        let file_size = definition_bytes.len() as i32;

        // Get the next version number, current memory, and track-events value if not provided
        let current: (i32, Option<i32>, Option<bool>) = sqlx::query_as(
            r#"
            SELECT (COALESCE(MAX(version), 0) + 1)::INT as next_version,
                   (SELECT memory_mb FROM workflow_definitions
                    WHERE tenant_id = $1 AND workflow_id = $2
                    ORDER BY version DESC LIMIT 1) as current_memory_mb,
                   (SELECT track_events FROM workflow_definitions
                    WHERE tenant_id = $1 AND workflow_id = $2
                    ORDER BY version DESC LIMIT 1) as current_track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_one(&self.pool)
        .await?;

        let next_version = current.0;
        // Use provided memory or fall back to the current version's or the default
        let memory_mb = memory_mb
            .or(current.1.map(|mb| mb as u32))
            .unwrap_or(DEFAULT_MEMORY_MB);

        // Use provided track_events or fall back to current value or default (true)
        let track_events_value = track_events.or(current.2).unwrap_or(true);

        // Insert new version
        sqlx::query(
            r#"
            INSERT INTO workflow_definitions (tenant_id, workflow_id, version, definition, file_size, memory_mb, track_events)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(next_version)
        .bind(definition)
        .bind(file_size)
        .bind(memory_mb as i32)
        .bind(track_events_value)
        .execute(&self.pool)
        .await?;

        // Update workflows table metadata (only version info, name/description are in execution graph)
        sqlx::query!(
            r#"
            UPDATE workflows
            SET latest_version = $1,
                version_count = version_count + 1,
                updated_at = NOW()
            WHERE tenant_id = $2 AND workflow_id = $3
            "#,
            next_version,
            tenant_id,
            workflow_id
        )
        .execute(&self.pool)
        .await?;

        Ok(next_version)
    }

    /// Create a new version of a workflow authored in native DSL 4.0 Lisp.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_workflow_with_lisp(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        metadata_definition: &Value,
        lisp_source: &str,
        layout_sidecar: Option<&Value>,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
    ) -> Result<i32, sqlx::Error> {
        let file_size = lisp_source.len() as i32;

        let current: (i32, Option<i32>, Option<bool>) = sqlx::query_as(
            r#"
            SELECT (COALESCE(MAX(version), 0) + 1)::INT as next_version,
                   (SELECT memory_mb FROM workflow_definitions
                    WHERE tenant_id = $1 AND workflow_id = $2
                    ORDER BY version DESC LIMIT 1) as current_memory_mb,
                   (SELECT track_events FROM workflow_definitions
                    WHERE tenant_id = $1 AND workflow_id = $2
                    ORDER BY version DESC LIMIT 1) as current_track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_one(&self.pool)
        .await?;

        let next_version = current.0;
        let memory_mb = memory_mb
            .or(current.1.map(|mb| mb as u32))
            .unwrap_or(DEFAULT_MEMORY_MB);
        let track_events_value = track_events.or(current.2).unwrap_or(true);

        sqlx::query(
            r#"
            INSERT INTO workflow_definitions
                (tenant_id, workflow_id, version, definition, lisp_source, layout_sidecar, file_size, memory_mb, track_events)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(next_version)
        .bind(metadata_definition)
        .bind(lisp_source)
        .bind(layout_sidecar)
        .bind(file_size)
        .bind(memory_mb as i32)
        .bind(track_events_value)
        .execute(&self.pool)
        .await?;

        sqlx::query!(
            r#"
            UPDATE workflows
            SET latest_version = $1,
                version_count = version_count + 1,
                updated_at = NOW()
            WHERE tenant_id = $2 AND workflow_id = $3
            "#,
            next_version,
            tenant_id,
            workflow_id
        )
        .execute(&self.pool)
        .await?;

        Ok(next_version)
    }

    /// Save Lisp source with the version rules and the optimistic-concurrency
    /// check of source editing, in one transaction.
    ///
    /// The workflow row is locked (`FOR UPDATE`), so two writers to one
    /// workflow are serialized. The version written is `target`'s; `base`,
    /// when given, must name that version (the latest, for a new version) and
    /// match its checksum (`workflow_source_checksum`), else nothing is
    /// written and the version's current source is returned.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_lisp_checked(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        target: LispSaveTarget,
        base: Option<&SourceBase>,
        metadata_definition: &Value,
        lisp_source: &str,
        layout_sidecar: Option<&Value>,
        memory_mb: Option<u32>,
        track_events: Option<bool>,
    ) -> Result<LispSaveOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let query = format!(
            "SELECT w.latest_version, {} AS current_version FROM workflows w \
             WHERE w.tenant_id = $1 AND w.workflow_id = $2 AND w.deleted_at IS NULL \
             FOR UPDATE OF w",
            current_version_sql("w")
        );
        let row: Option<(Option<i32>, Option<i32>)> = sqlx::query_as(&query)
            .bind(tenant_id)
            .bind(workflow_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((latest, current)) = row else {
            return Ok(LispSaveOutcome::NotFound);
        };
        let latest = latest.unwrap_or(0);
        let current = current.unwrap_or(latest);
        let in_place = match target {
            LispSaveTarget::NewVersion => None,
            LispSaveTarget::InPlace(version) => Some(version),
            LispSaveTarget::Edit if latest == 0 || latest == current => None,
            LispSaveTarget::Edit => Some(latest),
        };
        let compared = in_place.unwrap_or(latest);

        if let Some(base) = base {
            let stored: Option<(Value, Option<String>)> = sqlx::query_as(
                "SELECT definition, lisp_source FROM workflow_definitions \
                 WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .bind(workflow_id)
            .bind(compared)
            .fetch_optional(&mut *tx)
            .await?;
            let (stored_checksum, stored_source) = match &stored {
                Some((definition, source)) => (
                    workflow_source_checksum(definition, source.as_deref()),
                    source.clone().unwrap_or_default(),
                ),
                None => (String::new(), String::new()),
            };
            if base.version != compared || base.checksum != stored_checksum {
                return Ok(LispSaveOutcome::Conflict {
                    version: compared,
                    checksum: stored_checksum,
                    source: stored_source,
                });
            }
        }

        let file_size = lisp_source.len() as i32;
        let (version, created) = match in_place {
            Some(version) => {
                let result = sqlx::query(
                    r#"
                    UPDATE workflow_definitions
                    SET definition = $1,
                        lisp_source = $2,
                        layout_sidecar = COALESCE($3, layout_sidecar),
                        file_size = $4,
                        updated_at = NOW()
                    WHERE tenant_id = $5 AND workflow_id = $6 AND version = $7 AND deleted_at IS NULL
                    "#,
                )
                .bind(metadata_definition)
                .bind(lisp_source)
                .bind(layout_sidecar)
                .bind(file_size)
                .bind(tenant_id)
                .bind(workflow_id)
                .bind(version)
                .execute(&mut *tx)
                .await?;
                if result.rows_affected() == 0 {
                    return Ok(LispSaveOutcome::NotFound);
                }
                (version, false)
            }
            None => {
                let previous: Option<(Option<i32>, Option<bool>)> = sqlx::query_as(
                    "SELECT memory_mb, track_events FROM workflow_definitions \
                     WHERE tenant_id = $1 AND workflow_id = $2 ORDER BY version DESC LIMIT 1",
                )
                .bind(tenant_id)
                .bind(workflow_id)
                .fetch_optional(&mut *tx)
                .await?;
                let next: i32 = sqlx::query_scalar(
                    "SELECT (COALESCE(MAX(version), 0) + 1)::INT FROM workflow_definitions \
                     WHERE tenant_id = $1 AND workflow_id = $2",
                )
                .bind(tenant_id)
                .bind(workflow_id)
                .fetch_one(&mut *tx)
                .await?;
                let (prev_memory, prev_track) = previous.unwrap_or((None, None));
                let memory_mb = memory_mb
                    .or(prev_memory.map(|mb| mb as u32))
                    .unwrap_or(DEFAULT_MEMORY_MB);
                let track_events = track_events.or(prev_track).unwrap_or(true);
                sqlx::query(
                    r#"
                    INSERT INTO workflow_definitions
                        (tenant_id, workflow_id, version, definition, lisp_source, layout_sidecar, file_size, memory_mb, track_events)
                    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                    "#,
                )
                .bind(tenant_id)
                .bind(workflow_id)
                .bind(next)
                .bind(metadata_definition)
                .bind(lisp_source)
                .bind(layout_sidecar)
                .bind(file_size)
                .bind(memory_mb as i32)
                .bind(track_events)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE workflows SET latest_version = $1, version_count = version_count + 1, \
                     updated_at = NOW() WHERE tenant_id = $2 AND workflow_id = $3",
                )
                .bind(next)
                .bind(tenant_id)
                .bind(workflow_id)
                .execute(&mut *tx)
                .await?;
                (next, true)
            }
        };
        tx.commit().await?;
        Ok(LispSaveOutcome::Saved {
            version,
            created,
            checksum: workflow_source_checksum(metadata_definition, Some(lisp_source)),
        })
    }

    /// The tenant's workflow sources that contain `pattern` (literal, or a
    /// Postgres regular expression with `regex`), in the latest or current
    /// version of each, optionally only the workflows named or those in a
    /// folder (`path` prefix). The statement's time is bounded.
    #[allow(clippy::too_many_arguments)]
    pub async fn search_lisp_sources(
        &self,
        tenant_id: &str,
        pattern: &str,
        regex: bool,
        workflow_ids: Option<&[String]>,
        folder: Option<&str>,
        current: bool,
        limit: i64,
    ) -> Result<Vec<(String, String, i32, String)>, sqlx::Error> {
        let version = if current {
            current_version_sql("w")
        } else {
            "w.latest_version".to_string()
        };
        let matcher = if regex {
            "d.lisp_source ~ $2"
        } else {
            "strpos(d.lisp_source, $2) > 0"
        };
        let query = format!(
            "SELECT w.workflow_id, COALESCE(d.definition->>'name', w.workflow_id), d.version, d.lisp_source \
             FROM workflows w \
             JOIN workflow_definitions d \
               ON d.tenant_id = w.tenant_id AND d.workflow_id = w.workflow_id \
              AND d.version = {version} AND d.deleted_at IS NULL \
             WHERE w.tenant_id = $1 AND w.deleted_at IS NULL AND d.lisp_source IS NOT NULL \
               AND {matcher} \
               AND ($3::TEXT[] IS NULL OR w.workflow_id = ANY($3)) \
               AND ($4::TEXT IS NULL OR w.path = $4 OR w.path LIKE $4 || '/%') \
             ORDER BY w.workflow_id LIMIT $5"
        );
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL statement_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        let rows: Vec<(String, String, i32, String)> = sqlx::query_as(&query)
            .bind(tenant_id)
            .bind(pattern)
            .bind(workflow_ids)
            .bind(folder)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// A version's Lisp source, its checksum, and where it stands: the
    /// latest version when `version` is `None`.
    pub async fn get_lisp_source(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<Option<StoredLispSource>, sqlx::Error> {
        let query = format!(
            "SELECT d.version, d.definition, d.lisp_source, d.layout_sidecar IS NOT NULL, \
                    w.latest_version, {} AS current_version, \
                    EXISTS (SELECT 1 FROM workflow_compilations c \
                            WHERE c.tenant_id = d.tenant_id AND c.workflow_id = d.workflow_id \
                              AND c.version = d.version AND c.compilation_status = 'success') \
             FROM workflows w \
             JOIN workflow_definitions d \
               ON d.tenant_id = w.tenant_id AND d.workflow_id = w.workflow_id \
              AND d.version = COALESCE($3, w.latest_version) AND d.deleted_at IS NULL \
             WHERE w.tenant_id = $1 AND w.workflow_id = $2 AND w.deleted_at IS NULL",
            current_version_sql("w")
        );
        let row: Option<StoredSourceRow> = sqlx::query_as(&query)
            .bind(tenant_id)
            .bind(workflow_id)
            .bind(version)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(
            |(version, definition, source, has_sidecar, latest, current, compiled)| {
                let latest = latest.unwrap_or(version);
                StoredLispSource {
                    checksum: workflow_source_checksum(&definition, source.as_deref()),
                    source: source.unwrap_or_default(),
                    version,
                    is_latest: version == latest,
                    is_current: Some(version) == current,
                    latest_version: latest,
                    current_version: current,
                    compiled,
                    has_layout_sidecar: has_sidecar,
                }
            },
        ))
    }

    /// Update an existing version's Lisp source and optional layout sidecar in place.
    pub async fn update_version_lisp(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        metadata_definition: &Value,
        lisp_source: &str,
        layout_sidecar: Option<&Value>,
    ) -> Result<u64, sqlx::Error> {
        let file_size = lisp_source.len() as i32;
        let result = sqlx::query(
            r#"
            UPDATE workflow_definitions
            SET definition = $1,
                lisp_source = $2,
                layout_sidecar = COALESCE($3, layout_sidecar),
                file_size = $4,
                updated_at = NOW()
            WHERE tenant_id = $5 AND workflow_id = $6 AND version = $7 AND deleted_at IS NULL
            "#,
        )
        .bind(metadata_definition)
        .bind(lisp_source)
        .bind(layout_sidecar)
        .bind(file_size)
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Update track-events mode for a specific workflow version.
    /// Uses the legacy `track_events` column for compatibility.
    /// Compilation is only invalidated if the value actually changed.
    pub async fn update_track_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        track_events: bool,
    ) -> Result<bool, sqlx::Error> {
        // The definition update and its invalidation form one state change.
        // Readers must never observe the new compilation input alongside a
        // still-ready record from the old artifact, even though the readiness
        // provenance check would reject that combination defensively.
        let mut transaction = self.pool.begin().await?;
        let update = sqlx::query(
            r#"
            UPDATE workflow_definitions
            SET track_events = $4, updated_at = NOW()
            WHERE tenant_id = $1
              AND workflow_id = $2
              AND version = $3
              AND deleted_at IS NULL
              AND track_events IS DISTINCT FROM $4
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .bind(track_events)
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        // Whether it changed: calling this with the same value (e.g. from UI
        // post-compile refresh) must not have the freshly compiled record
        // forgotten.
        Ok(update.rows_affected() > 0)
    }

    /// Update a version's execution graph in-place (no new version created).
    /// Invalidates any existing compilation for this version.
    /// Returns the number of rows affected (0 if version not found).
    pub async fn update_version_graph(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        definition: &Value,
    ) -> Result<u64, sqlx::Error> {
        let definition_bytes = serde_json::to_vec(definition).unwrap_or_default();
        let file_size = definition_bytes.len() as i32;

        // What the version was compiled to is the engine's record, which the
        // caller has the engine forget. Until it has, the record is stale by
        // its checksum and is not run from.
        let mut transaction = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            UPDATE workflow_definitions
            SET definition = $4, file_size = $5, updated_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .bind(definition)
        .bind(file_size)
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        Ok(result.rows_affected())
    }

    /// Invalidate (delete) the compiled binary for a workflow version
    /// This forces recompilation on next execution
    pub async fn invalidate_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            DELETE FROM workflow_compilations
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3
            "#,
            tenant_id,
            workflow_id,
            version
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Invalidate all compilations for a tenant
    /// This forces recompilation of all workflows on next execution
    /// Useful on server startup when code changes may require recompilation
    pub async fn invalidate_all_compilations(
        pool: &PgPool,
        tenant_id: &str,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM workflow_compilations
            WHERE tenant_id = $1
            "#,
            tenant_id
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// Get track-events mode for a specific workflow version.
    pub async fn get_track_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<bool>, sqlx::Error> {
        let row = sqlx::query_scalar::<_, bool>(
            r#"
            SELECT track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Soft delete a workflow and all its versions
    ///
    /// Marks the workflow and all its definitions as deleted and deactivates
    /// the workflow's invocation triggers, all in one transaction. Triggers
    /// have no foreign key to `workflows`, so without this they would keep
    /// firing against a workflow that can never run again. They are
    /// deactivated rather than deleted so they stay auditable.
    pub async fn delete_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<DeletedWorkflow, sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        // Delete all definitions
        let definitions_result = sqlx::query!(
            r#"
            UPDATE workflow_definitions
            SET deleted_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id
        )
        .execute(&mut *tx)
        .await?;

        // Delete workflow metadata
        sqlx::query!(
            r#"
            UPDATE workflows
            SET deleted_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id
        )
        .execute(&mut *tx)
        .await?;

        // Same orphan rule as `TriggerRepository::deactivate_orphaned`: this
        // tenant's triggers go with its workflow.
        let deactivated_triggers = sqlx::query_as::<_, InvocationTrigger>(
            r#"
            UPDATE invocation_trigger t
            SET active = false, updated_at = NOW()
            WHERE t.workflow_id = $2
              AND t.active = true
              AND t.tenant_id = $1
            RETURNING t.id, t.tenant_id, t.workflow_id, t.trigger_type, t.active, t.configuration,
                      t.created_at, t.last_run, t.updated_at, t.remote_tenant_id, t.single_instance,
                      t.space_id, COALESCE(t.tags, '[]'::jsonb) AS tags, t.name, t.app,
                      t.start_source, t.sample_status, t.sample_payload, t.received_via
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(DeletedWorkflow {
            definitions_deleted: definitions_result.rows_affected(),
            deactivated_triggers,
        })
    }

    /// Clone a workflow to a new workflow ID with a new name
    ///
    /// Copies only the current version (or latest if current not set) to a new workflow.
    /// The cloned workflow starts at version 1.
    /// The new name is embedded in the cloned execution graph.
    /// Returns 1 on success, 0 if source not found.
    pub async fn clone_workflow(
        &self,
        tenant_id: &str,
        source_workflow_id: &str,
        new_workflow_id: &str,
        new_name: &str,
        created_by: Option<&str>,
    ) -> Result<i32, sqlx::Error> {
        // Get the current or latest version number
        let version_to_clone = match self
            .get_current_or_latest_version(tenant_id, source_workflow_id)
            .await?
        {
            Some(v) => v,
            None => return Ok(0), // Source workflow not found
        };

        // Fetch the version definition to clone
        let source_version: Option<(Value, i32, i32, bool)> = sqlx::query_as(
            r#"
            SELECT definition, file_size, memory_mb, track_events
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(source_workflow_id)
        .bind(version_to_clone)
        .fetch_optional(&self.pool)
        .await?;

        let source_version = match source_version {
            Some(v) => v,
            None => return Ok(0), // Version not found
        };

        // Update name in the cloned execution graph
        let mut cloned_definition = source_version.0.clone();
        if let Some(obj) = cloned_definition.as_object_mut() {
            obj.insert("name".to_string(), serde_json::json!(new_name));
        }
        let cloned_bytes = serde_json::to_vec(&cloned_definition).unwrap_or_default();
        let cloned_size = cloned_bytes.len() as i32;

        // Use a transaction to ensure atomicity - all three operations must succeed together
        let mut tx = self.pool.begin().await?;

        // Create new workflow metadata WITHOUT current_version first
        // (FK constraint requires versions to exist before setting current_version)
        // Clone starts at version 1
        sqlx::query(
            r#"
            INSERT INTO workflows (
                tenant_id, workflow_id,
                latest_version, version_count, created_at, updated_at, created_by
            )
            VALUES ($1, $2, 1, 1, NOW(), NOW(), $3)
            "#,
        )
        .bind(tenant_id)
        .bind(new_workflow_id)
        .bind(created_by)
        .execute(&mut *tx)
        .await?;

        // Clone the current version as version 1 with updated name
        sqlx::query(
            r#"
            INSERT INTO workflow_definitions (
                tenant_id, workflow_id, version, definition, file_size, memory_mb, track_events, created_at
            )
            VALUES ($1, $2, 1, $3, $4, $5, $6, NOW())
            "#,
        )
        .bind(tenant_id)
        .bind(new_workflow_id)
        .bind(&cloned_definition)
        .bind(cloned_size)
        .bind(source_version.2)
        .bind(source_version.3)
        .execute(&mut *tx)
        .await?;

        // Set current_version to 1 (after version exists due to FK constraint)
        sqlx::query!(
            r#"
            UPDATE workflows
            SET current_version = 1, updated_at = NOW()
            WHERE tenant_id = $1 AND workflow_id = $2
            "#,
            tenant_id,
            new_workflow_id
        )
        .execute(&mut *tx)
        .await?;

        // Commit the transaction
        tx.commit().await?;

        Ok(1)
    }

    /// Set the current version for a workflow
    ///
    /// Updates which version is marked as "current" for execution.
    /// Note: Requires database migration to add current_version column.
    pub async fn set_current_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version_number: i32,
    ) -> Result<(), sqlx::Error> {
        // Verify version exists
        let version_exists = sqlx::query!(
            r#"
            SELECT 1 as "exists!"
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id,
            version_number
        )
        .fetch_optional(&self.pool)
        .await?;

        if version_exists.is_none() {
            return Err(sqlx::Error::RowNotFound);
        }

        // Update current version (this will fail if migration hasn't been run)
        sqlx::query!(
            r#"
            UPDATE workflows
            SET current_version = $1,
                updated_at = NOW()
            WHERE tenant_id = $2 AND workflow_id = $3 AND deleted_at IS NULL
            "#,
            version_number,
            tenant_id,
            workflow_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    // ============================================================================
    // Workflow Dependency Operations
    // ============================================================================

    /// Record a dependency between parent and child workflows
    #[allow(clippy::too_many_arguments)]
    pub async fn create_dependency(
        &self,
        tenant_id: &str,
        parent_workflow_id: &str,
        parent_version: i32,
        child_workflow_id: &str,
        child_version_requested: &str,
        child_version_resolved: i32,
        step_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            INSERT INTO workflow_dependencies (
                parent_tenant_id,
                parent_workflow_id,
                parent_version,
                child_workflow_id,
                child_version_requested,
                child_version_resolved,
                step_id
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (parent_tenant_id, parent_workflow_id, parent_version, step_id)
            DO UPDATE SET
                child_workflow_id = $4,
                child_version_requested = $5,
                child_version_resolved = $6,
                created_at = NOW()
            "#,
            tenant_id,
            parent_workflow_id,
            parent_version,
            child_workflow_id,
            child_version_requested,
            child_version_resolved,
            step_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Delete all dependencies for a specific parent version
    pub async fn delete_dependencies_for_version(
        &self,
        tenant_id: &str,
        parent_workflow_id: &str,
        parent_version: i32,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            DELETE FROM workflow_dependencies
            WHERE parent_tenant_id = $1
                AND parent_workflow_id = $2
                AND parent_version = $3
            "#,
            tenant_id,
            parent_workflow_id,
            parent_version
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Get all dependencies for a parent workflow (all versions or specific version)
    pub async fn get_dependencies(
        &self,
        tenant_id: &str,
        parent_workflow_id: &str,
        parent_version: Option<i32>,
    ) -> Result<Vec<(i32, String, String, i32, String)>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT parent_version, child_workflow_id, child_version_requested, child_version_resolved, step_id
            FROM workflow_dependencies
            WHERE parent_tenant_id = $1
                AND parent_workflow_id = $2
                AND ($3::INTEGER IS NULL OR parent_version = $3)
            ORDER BY CASE WHEN $3 IS NULL THEN parent_version ELSE 0 END DESC, step_id
            "#,
            tenant_id,
            parent_workflow_id,
            parent_version
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.parent_version,
                    row.child_workflow_id,
                    row.child_version_requested,
                    row.child_version_resolved,
                    row.step_id,
                )
            })
            .collect())
    }

    /// Get all parent workflows that depend on a child workflow
    pub async fn get_dependents(
        &self,
        tenant_id: &str,
        child_workflow_id: &str,
        child_version: Option<i32>,
    ) -> Result<Vec<(String, i32, i32, String)>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT parent_workflow_id, parent_version, child_version_resolved, step_id
            FROM workflow_dependencies
            WHERE parent_tenant_id = $1
                AND child_workflow_id = $2
                AND ($3::INTEGER IS NULL OR child_version_resolved = $3)
            ORDER BY parent_workflow_id, parent_version DESC
            "#,
            tenant_id,
            child_workflow_id,
            child_version
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.parent_workflow_id,
                    row.parent_version,
                    row.child_version_resolved,
                    row.step_id,
                )
            })
            .collect())
    }

    // ============================================================================
    // Workflow Schema Operations
    // ============================================================================

    /// Get schemas and variables from a specific workflow version's execution graph
    ///
    /// Returns the input, output and state schemas and the variables
    /// extracted from the execution_graph JSON.
    pub async fn get_version_schemas(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<VersionSchemasResponse>, sqlx::Error> {
        let row: Option<(Value,)> = sqlx::query_as(
            r#"
            SELECT sd.definition
            FROM workflow_definitions sd
            JOIN workflows s ON s.tenant_id = sd.tenant_id AND s.workflow_id = sd.workflow_id
            WHERE sd.tenant_id = $1 AND sd.workflow_id = $2 AND sd.version = $3
            AND sd.deleted_at IS NULL AND s.deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|(execution_graph,)| VersionSchemasResponse::from_definition(&execution_graph)))
    }

    /// Get execution timeout for a workflow version from the executionGraph
    pub async fn get_execution_timeout(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<Option<ExecutionTimeoutSeconds>, sqlx::Error> {
        let row = sqlx::query!(
            r#"
            SELECT definition
            FROM workflow_definitions
            WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL
            "#,
            tenant_id,
            workflow_id,
            version
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row
            .map(|r| execution_timeout_from_definition(&r.definition))
            .transpose()
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))?
            .flatten())
    }

    /// Resolve name matches before the runtime database applies pagination.
    pub async fn workflow_ids_matching_execution_search(
        &self,
        tenant_id: &str,
        search: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let pattern = format!(
            "%{}%",
            search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        sqlx::query_scalar(
            "SELECT DISTINCT workflow_id FROM workflow_definitions
             WHERE tenant_id = $1 AND deleted_at IS NULL AND definition->>'name' ILIKE $2",
        )
        .bind(tenant_id)
        .bind(pattern)
        .fetch_all(&self.pool)
        .await
    }

    /// Get workflow names for multiple workflow IDs in bulk
    ///
    /// Returns a HashMap mapping workflow_id -> (name, current_version).
    /// This is used to enrich execution listings with workflow metadata.
    /// The name is extracted from the execution graph of the current (or latest) version.
    #[allow(clippy::type_complexity)]
    pub async fn get_workflow_names_bulk(
        &self,
        tenant_id: &str,
        workflow_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, i32)>, sqlx::Error> {
        if workflow_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        // Query workflow names from the execution graph (definition)
        // Join with workflow_definitions to get the name from current/latest version
        let rows: Vec<(String, Option<Value>, Option<i32>, Option<i32>)> =
            sqlx::query_as(&format!(
                r#"
            SELECT s.workflow_id, sd.definition, {current} AS current_version, s.latest_version
            FROM workflows s
            LEFT JOIN workflow_definitions sd ON s.tenant_id = sd.tenant_id
                AND s.workflow_id = sd.workflow_id
                AND {current} = sd.version
                AND sd.deleted_at IS NULL
            WHERE s.tenant_id = $1 AND s.workflow_id = ANY($2) AND s.deleted_at IS NULL
            "#,
                current = current_version_sql("s")
            ))
            .bind(tenant_id)
            .bind(workflow_ids)
            .fetch_all(&self.pool)
            .await?;

        let mut result = std::collections::HashMap::new();
        for (workflow_id, definition, current_version, latest_version) in rows {
            let name = definition
                .as_ref()
                .and_then(|d| d.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let version = current_version.or(latest_version).unwrap_or(0);
            result.insert(workflow_id, (name, version));
        }

        Ok(result)
    }

    /// Look up workflow info by registered image IDs (UUIDs from runtara-environment)
    ///
    /// Returns a HashMap mapping registered_image_id -> (workflow_id, version, name).
    /// This is used to enrich execution listings when we only have the image UUID from Runtara.
    pub async fn get_workflow_info_by_image_ids(
        &self,
        tenant_id: &str,
        image_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, i32, String)>, sqlx::Error> {
        if image_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        // `workflow_compilations` is in the server database. Environment's
        // image registry is deliberately in the separate runtime database, so
        // historical image names are resolved by the execution layer from the
        // runtime list response rather than by trying to join those databases
        // here.
        let rows: Vec<(String, String, i32, Option<Value>)> = sqlx::query_as(
            r#"
            SELECT sc.registered_image_id,
                   sc.workflow_id,
                   sc.version,
                   sd.definition
            FROM workflow_compilations sc
            LEFT JOIN workflow_definitions sd
              ON sd.tenant_id = $1
             AND sd.workflow_id = sc.workflow_id
             AND sd.version = sc.version
             AND sd.deleted_at IS NULL
            WHERE sc.tenant_id = $1
              AND sc.registered_image_id = ANY($2)
              AND sc.compilation_status = 'success'
            "#,
        )
        .bind(tenant_id)
        .bind(image_ids)
        .fetch_all(&self.pool)
        .await?;

        let mut result = std::collections::HashMap::new();
        for (image_id, workflow_id, version, definition) in rows {
            let name = definition
                .as_ref()
                .and_then(|d| d.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            result.insert(image_id, (workflow_id, version, name));
        }

        Ok(result)
    }

    /// Check the compilation readiness state for a workflow version.
    ///
    /// This consolidates the logic that both the async `ExecutionEngine` and the
    /// synchronous execution path used to duplicate. Behaviour:
    /// - If the compilation row is `success` AND has a registered image id, returns
    ///   `CompilationStatus::Ready { translated_path, registered_image_id }`.
    /// - If the row is `failed`, logs the stored error message at `error` and
    ///   returns `CompilationStatus::Failed`. When the recorded
    ///   `source_checksum` still matches the stored definition the failure is
    ///   `terminal` and the record is kept; otherwise the stale record is
    ///   deleted so the next request can retry.
    /// - Otherwise (no row, `pending`, or `success` without a registered image)
    ///   returns `CompilationStatus::NotReady`.
    pub async fn ensure_compilation_ready(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<(Option<i32>, CompilationStatus), sqlx::Error> {
        // `version = NULL` means "whichever version would run now", resolved in
        // this statement rather than by a separate read of `workflows` first.
        // The launch path wants both the version and this status, and they are
        // one join apart in the same database.
        let compilation_record = sqlx::query(&format!(
            r#"
            SELECT sc.compilation_status,
                   sc.translated_path,
                   sc.registered_image_id,
                   sc.error_message,
                   sc.source_checksum,
                   sc.track_events AS compiled_track_events,
                   sc.template_major AS compiled_template_major,
                   sc.lowering_mode AS compiled_lowering_mode,
                   sc.compiler_build AS compiled_build,
                   sc.trusted_pins AS compiled_trusted_pins,
                   sc.component_release AS compiled_component_release,
                   wd.definition,
                   wd.lisp_source,
                   wd.track_events AS definition_track_events,
                   wd.version AS resolved_version
            FROM workflow_definitions wd
            LEFT JOIN workflow_compilations sc
              ON sc.tenant_id = wd.tenant_id
             AND sc.workflow_id = wd.workflow_id
             AND sc.version = wd.version
            WHERE wd.tenant_id = $1
              AND wd.workflow_id = $2
              AND wd.version = COALESCE(
                    $3,
                    (SELECT {current}
                     FROM workflows w
                     WHERE w.tenant_id = wd.tenant_id
                       AND w.workflow_id = wd.workflow_id
                       AND w.deleted_at IS NULL)
                  )
              AND wd.deleted_at IS NULL
            "#,
            current = current_version_sql("w")
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        let resolved_version = compilation_record
            .as_ref()
            .and_then(|r| r.try_get::<i32, _>("resolved_version").ok())
            .or(version);

        match compilation_record {
            Some(record) => {
                let compilation_status: Option<String> = record.try_get("compilation_status")?;
                let translated_path: Option<String> = record.try_get("translated_path")?;
                let registered_image_id: Option<String> = record.try_get("registered_image_id")?;
                let error_message: Option<String> = record.try_get("error_message")?;
                let source_checksum: Option<String> = record.try_get("source_checksum")?;
                let compiled_track_events: Option<bool> =
                    record.try_get("compiled_track_events")?;
                let compiled_template_major: Option<String> =
                    record.try_get("compiled_template_major")?;
                let compiled_lowering_mode: Option<String> =
                    record.try_get("compiled_lowering_mode")?;
                let compiled_build: Option<String> = record.try_get("compiled_build")?;
                let compiled_trusted_pins: Option<Vec<String>> =
                    record.try_get("compiled_trusted_pins")?;
                let compiled_component_release: Option<String> =
                    record.try_get("compiled_component_release")?;
                let definition: Value = record.try_get("definition")?;
                let lisp_source: Option<String> = record.try_get("lisp_source")?;
                let definition_track_events: bool = record.try_get("definition_track_events")?;
                let execution_timeout = match execution_timeout_from_definition(&definition) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        return Ok((
                            resolved_version,
                            CompilationStatus::Failed {
                                error: format!("Invalid executionTimeoutSeconds: {error}"),
                                terminal: true,
                                authoring: true,
                            },
                        ));
                    }
                };
                let label_policy = match label_policy_from_definition(&definition) {
                    Ok(policy) => policy,
                    Err(error) => {
                        return Ok((
                            resolved_version,
                            CompilationStatus::Failed {
                                error,
                                terminal: true,
                                authoring: true,
                            },
                        ));
                    }
                };
                let current_checksum =
                    workflow_source_checksum(&definition, lisp_source.as_deref());
                let artifact_matches_current_compiler = compiler_provenance_matches(
                    compiled_template_major.as_deref(),
                    compiled_lowering_mode.as_deref(),
                    compiled_component_release.as_deref(),
                );
                let artifact_matches_tracking_mode = compiled_track_events
                    == Some(definition_track_events)
                    && artifact_matches_current_compiler;

                if compilation_status.as_deref() == Some("success")
                    && registered_image_id.is_some()
                    && source_checksum.as_deref() == Some(current_checksum.as_str())
                    && artifact_matches_tracking_mode
                    && trusted_pins_installed(compiled_trusted_pins.as_deref())
                {
                    return Ok((
                        resolved_version,
                        CompilationStatus::Ready {
                            translated_path: translated_path.unwrap_or_default(),
                            registered_image_id: registered_image_id.unwrap_or_default(),
                            execution_timeout,
                            track_events: definition_track_events,
                            label_policy,
                        },
                    ));
                }

                if compilation_status.as_deref() == Some("failed") {
                    let error_msg =
                        error_message.unwrap_or_else(|| "Unknown compilation error".to_string());

                    // The failure was recorded against the definition and
                    // instrumentation mode still stored, so recompiling it
                    // would fail identically. Keep the record and report the
                    // failure as terminal; a changed mode may emit different
                    // guest code, so it must retry just like a changed graph.
                    //
                    // It must also have come from the compiler now running.
                    // Which graphs compile is a property of the binary, and
                    // the artifact-shape provenance above deliberately does
                    // not move between releases, so without this a build that
                    // widens what the compiler accepts would keep replaying
                    // the stored error and never run the new compiler at all.
                    // A failure caused by depending on trusted versions this
                    // server did not run stops being authoritative once they
                    // are all installed, e.g. after a restart onto the bundle
                    // the compiler read. (A stale workflow-agent's pins are
                    // never installed; its republish clears compiler_build
                    // instead.) Other failures record no pins.
                    let trusted_pins_now_installed = compiled_trusted_pins.is_some()
                        && trusted_pins_installed(compiled_trusted_pins.as_deref());
                    if source_checksum.as_deref() == Some(current_checksum.as_str())
                        && artifact_matches_tracking_mode
                        && failure_build_is_current(compiled_build.as_deref())
                        && !trusted_pins_now_installed
                    {
                        let authoring = is_workflow_authoring_error(&error_msg);
                        // An unrunnable graph is reported to its author, not
                        // alerted on, and this is read on every attempt to run
                        // it - logging at ERROR would be a standing false alarm.
                        if authoring {
                            tracing::warn!(
                                tenant_id = %tenant_id,
                                workflow_id = %workflow_id,
                                version = version,
                                compilation_error = %error_msg,
                                "Workflow cannot be compiled as authored, not retrying"
                            );
                        } else {
                            tracing::error!(
                                tenant_id = %tenant_id,
                                workflow_id = %workflow_id,
                                version = version,
                                compilation_error = %error_msg,
                                "COMPILATION FAILED - definition unchanged, not retrying"
                            );
                        }
                        return Ok((
                            resolved_version,
                            CompilationStatus::Failed {
                                error: error_msg,
                                terminal: true,
                                authoring,
                            },
                        ));
                    }

                    // Log at ERROR level so it's visible in logs
                    tracing::error!(
                        tenant_id = %tenant_id,
                        workflow_id = %workflow_id,
                        version = version,
                        compilation_error = %error_msg,
                        recorded_build = compiled_build.as_deref().unwrap_or("unknown"),
                        current_build = compiler_build_id(),
                        "COMPILATION FAILED - deleting record for retry"
                    );
                    // Delete only the exact stale failure that this read
                    // observed. A current build may have completed between
                    // the read above and this cleanup; an unconditional
                    // delete would erase that new terminal state. Use the
                    // version resolved by the joined read rather than the
                    // optional request input (`None` means current version).
                    if let Some(resolved_version) = resolved_version {
                        let _ = sqlx::query(
                            r#"
                            DELETE FROM workflow_compilations
                            WHERE tenant_id = $1
                              AND workflow_id = $2
                              AND version = $3
                              AND compilation_status = 'failed'
                              AND source_checksum IS NOT DISTINCT FROM $4
                              AND track_events IS NOT DISTINCT FROM $5
                              AND template_major IS NOT DISTINCT FROM $6
                              AND lowering_mode IS NOT DISTINCT FROM $7
                              AND compiler_build IS NOT DISTINCT FROM $8
                              AND trusted_pins IS NOT DISTINCT FROM $9
                              AND component_release IS NOT DISTINCT FROM $10
                            "#,
                        )
                        .bind(tenant_id)
                        .bind(workflow_id)
                        .bind(resolved_version)
                        .bind(source_checksum.as_deref())
                        .bind(compiled_track_events)
                        .bind(compiled_template_major.as_deref())
                        .bind(compiled_lowering_mode.as_deref())
                        .bind(compiled_build.as_deref())
                        .bind(compiled_trusted_pins.as_deref())
                        .bind(compiled_component_release.as_deref())
                        .execute(&self.pool)
                        .await;
                    }
                    let authoring = is_workflow_authoring_error(&error_msg);
                    return Ok((
                        resolved_version,
                        CompilationStatus::Failed {
                            error: error_msg,
                            terminal: false,
                            authoring,
                        },
                    ));
                }

                Ok((resolved_version, CompilationStatus::NotReady))
            }
            _ => Ok((resolved_version, CompilationStatus::NotReady)),
        }
    }
}

/// Whether a recorded compilation error describes a graph that cannot compile
/// as authored, rather than a fault in the system compiling it.
///
/// Only the message survives in `workflow_compilations`, so the classification
/// keys on the `[Ennn]` code that `ValidationError` renders — an empty graph,
/// an unreachable entry point, and the rest of the authoring diagnostics all
/// carry one. Anything without a code (a panic, an I/O failure, a toolchain
/// error) stays a system failure and keeps alerting.
pub fn is_workflow_authoring_error(error_message: &str) -> bool {
    let Some(rest) = error_message.strip_prefix("[E") else {
        return false;
    };
    match rest.split_once(']') {
        Some((code, _)) => !code.is_empty() && code.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// Read `executionTimeoutSeconds` out of a stored workflow definition.
///
/// Shared by `get_execution_timeout` and the compilation check so the two
/// cannot disagree about how the field is spelled or coerced.
/// What a workflow's runs do with a run label another of its runs holds
/// (`labelConcurrency`), and whether they need one (`labelRequired`), as its
/// definition declares them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LabelPolicy {
    pub concurrency: runtara_dsl::LabelConcurrency,
    pub required: bool,
    /// `keepLatestPerLabel`: each label's latest run outlives retention.
    pub keep_latest: bool,
    /// `carryStateForward`: a run starts with its label's latest state.
    pub carry_state: bool,
    /// `maxLifetimeSeconds` (`:max-lifetime`): how long a run may live, parks included. Not
    /// a label setting, but read from the same approved definition for the same start.
    pub max_lifetime_seconds: Option<u64>,
}

/// The [`LabelPolicy`] a definition declares; an error for a value that is
/// not one of the settings.
fn label_policy_from_definition(definition: &Value) -> Result<LabelPolicy, String> {
    let concurrency = match definition.get("labelConcurrency") {
        None | Some(Value::Null) => runtara_dsl::LabelConcurrency::Allow,
        Some(Value::String(text)) => {
            runtara_dsl::LabelConcurrency::parse(text).ok_or_else(|| {
                format!("labelConcurrency is allow, queue, refuse or once, not '{text}'")
            })?
        }
        Some(other) => return Err(format!("labelConcurrency is a string, not {other}")),
    };
    let required = match definition.get("labelRequired") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(required)) => *required,
        Some(other) => return Err(format!("labelRequired is a boolean, not {other}")),
    };
    let keep_latest = match definition.get("keepLatestPerLabel") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(keep)) => *keep,
        Some(other) => return Err(format!("keepLatestPerLabel is a boolean, not {other}")),
    };
    let carry_state = match definition.get("carryStateForward") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(carry)) => *carry,
        Some(other) => return Err(format!("carryStateForward is a boolean, not {other}")),
    };
    let max_lifetime_seconds = match definition.get("maxLifetimeSeconds") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) if n.as_u64().is_some_and(|secs| secs > 0) => n.as_u64(),
        Some(other) => {
            return Err(format!(
                "maxLifetimeSeconds is a positive whole number, not {other}"
            ));
        }
    };
    Ok(LabelPolicy {
        concurrency,
        required,
        keep_latest,
        carry_state,
        max_lifetime_seconds,
    })
}

fn execution_timeout_from_definition(
    definition: &Value,
) -> Result<Option<ExecutionTimeoutSeconds>, ExecutionTimeoutError> {
    crate::config::execution_timeout_policy().timeout_from_definition(definition)
}

/// Compilation readiness status returned by
/// [`WorkflowRepository::ensure_compilation_ready`].
#[derive(Debug, Clone)]
pub enum CompilationStatus {
    /// Compilation succeeded and is registered with runtara-environment.
    Ready {
        /// Filesystem path of the translated workflow build directory.
        translated_path: String,
        /// Image id registered in runtara-environment.
        registered_image_id: String,
        /// `executionTimeoutSeconds` from the definition this check already
        /// read, so a launch does not fetch the same definition again just to
        /// look at one field. `None` when the graph does not set one.
        execution_timeout: Option<ExecutionTimeoutSeconds>,
        /// Whether this ready artifact emits step-debug events. Changing this
        /// setting invalidates the compilation, so this is the tracking mode
        /// of the artifact about to be launched rather than a stale request
        /// flag from the trigger queue.
        track_events: bool,
        /// `labelConcurrency` and `labelRequired` from the same definition,
        /// which the engine approved: what a start does with its run label.
        label_policy: LabelPolicy,
    },
    /// Previous compilation attempt recorded a failure.
    Failed {
        error: String,
        /// `true` when the failure belongs to the definition currently stored,
        /// so a retry would fail the same way and the record has been kept.
        /// `false` when the definition changed since — the stale record has
        /// been deleted and the caller may queue a fresh compilation.
        terminal: bool,
        /// `true` when the graph cannot compile as authored (see
        /// [`is_workflow_authoring_error`]). Such failures are surfaced to the
        /// author rather than logged as system faults.
        authoring: bool,
    },
    /// No successful compilation is available yet (no record, pending, or
    /// partially recorded).
    NotReady,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_definition_declares_its_label_policy() {
        use runtara_dsl::LabelConcurrency;
        let policy = |definition: serde_json::Value| label_policy_from_definition(&definition);
        assert_eq!(
            policy(serde_json::json!({})).unwrap(),
            LabelPolicy::default()
        );
        assert_eq!(
            policy(serde_json::json!({"labelConcurrency": "queue", "labelRequired": true}))
                .unwrap(),
            LabelPolicy {
                concurrency: LabelConcurrency::Queue,
                required: true,
                keep_latest: false,
                carry_state: false,
                max_lifetime_seconds: None,
            }
        );
        assert_eq!(
            policy(serde_json::json!({"maxLifetimeSeconds": 600}))
                .unwrap()
                .max_lifetime_seconds,
            Some(600)
        );
        assert!(policy(serde_json::json!({"maxLifetimeSeconds": 0})).is_err());
        assert!(policy(serde_json::json!({"maxLifetimeSeconds": "1d"})).is_err());
        assert_eq!(
            policy(serde_json::json!({"labelConcurrency": "once"}))
                .unwrap()
                .concurrency,
            LabelConcurrency::Once
        );
        assert!(policy(serde_json::json!({"labelConcurrency": "serial"})).is_err());
        assert!(policy(serde_json::json!({"labelConcurrency": 1})).is_err());
        assert!(policy(serde_json::json!({"labelRequired": "yes"})).is_err());
        assert!(
            policy(serde_json::json!({"keepLatestPerLabel": true}))
                .unwrap()
                .keep_latest
        );
        assert!(policy(serde_json::json!({"keepLatestPerLabel": 1})).is_err());
        assert!(
            policy(serde_json::json!({"carryStateForward": true}))
                .unwrap()
                .carry_state
        );
    }

    use super::*;

    #[test]
    fn readiness_requires_every_recorded_trusted_pin_to_be_installed() {
        let pins = |names: &[&str]| -> Vec<String> {
            names.iter().map(|name| (*name).to_owned()).collect()
        };
        let installed: std::collections::BTreeSet<String> = pins(&["a", "b"]).into_iter().collect();
        assert!(!all_pins_installed(None, &installed), "unknown pins");
        assert!(
            all_pins_installed(Some(&[]), &installed),
            "no trusted dependency"
        );
        assert!(all_pins_installed(Some(&[]), &Default::default()));
        assert!(all_pins_installed(Some(&pins(&["a"])), &installed));
        assert!(all_pins_installed(Some(&pins(&["b", "a"])), &installed));
        assert!(
            !all_pins_installed(Some(&pins(&["a", "c"])), &installed),
            "one uninstalled pin is enough to recompile"
        );
        assert!(!all_pins_installed(
            Some(&pins(&["a"])),
            &Default::default()
        ));
    }

    #[test]
    fn stale_artifact_message_names_a_trusted_upgrade_only_when_one_caused_it() {
        let installed: std::collections::BTreeSet<String> =
            ["new".to_owned()].into_iter().collect();
        let upgraded = stale_artifact_message_for(Some(&["old".to_owned()]), &installed);
        assert!(upgraded.contains("trusted built-in"), "{upgraded}");
        assert!(upgraded.contains("retry compilation"), "{upgraded}");
        for recorded in [None, Some(&[][..]), Some(&["new".to_owned()][..])] {
            let other = stale_artifact_message_for(recorded, &installed);
            assert!(!other.contains("trusted"), "{recorded:?}: {other}");
            assert!(other.contains("retry compilation"), "{other}");
        }
    }

    #[test]
    fn installing_trusted_pins_replaces_the_previous_set() {
        let _installed = INSTALLED_PINS_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = installed_trusted_pins();
        set_installed_trusted_pins(["unit-a".to_owned(), "unit-b".to_owned()]);
        assert!(trusted_pins_installed(Some(&["unit-a".to_owned()])));
        set_installed_trusted_pins(["unit-c".to_owned()]);
        assert!(!trusted_pins_installed(Some(&["unit-a".to_owned()])));
        assert!(trusted_pins_installed(Some(&["unit-c".to_owned()])));
        assert_eq!(installed_trusted_pins(), vec!["unit-c".to_owned()]);
        assert_eq!(
            uninstalled_trusted_pins(&["unit-c".to_owned(), "unit-a".to_owned()]),
            vec!["unit-a".to_owned()],
            "a fresh compile pinning an uninstalled version must not record a success"
        );
        assert!(uninstalled_trusted_pins(&[]).is_empty());
        set_installed_trusted_pins(previous);
    }

    /// An artifact built before control became an ordinary composed agent
    /// records a control pin that no server installs any more, so it is never
    /// ready and recompiles.
    #[test]
    fn a_legacy_control_pin_makes_the_artifact_not_ready() {
        let _installed = INSTALLED_PINS_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = installed_trusted_pins();
        let control = runtara_dsl::agent_meta::builtin_artifact_import(
            runtara_dsl::agent_meta::CONTROL_AGENT_ID,
            &"a".repeat(64),
            &"b".repeat(64),
        );
        set_installed_trusted_pins(["trusted".to_owned()]);
        assert!(trusted_pins_installed(Some(&[])));
        assert!(!trusted_pins_installed(Some(std::slice::from_ref(
            &control
        ))));
        assert_eq!(
            uninstalled_trusted_pins(std::slice::from_ref(&control)),
            vec![control]
        );
        set_installed_trusted_pins(previous);
    }

    #[test]
    fn stepless_workflow_diagnostic_is_an_authoring_error() {
        // What a user running an unfinished workflow produces. It describes the
        // graph, not a fault in the system, so it must not raise alerts.
        assert!(is_workflow_authoring_error(
            "[E004] Workflow has no steps defined"
        ));
    }

    #[test]
    fn other_validation_codes_are_authoring_errors_too() {
        // The classification follows the code convention, not one hardcoded
        // message, so new diagnostics are covered as they are added.
        assert!(is_workflow_authoring_error(
            "[E003] Finish step 'x' is defined but not reachable from entry point 'y'"
        ));
        assert!(is_workflow_authoring_error(
            "[E117] Finish step 'x' has an output with no name"
        ));
    }

    #[test]
    fn system_failures_keep_alerting() {
        for message in [
            "Failed to parse execution graph: invalid type: null, expected a string",
            "wasm component build failed: linker exited with status 1",
            "Database error: connection reset by peer",
            "Unknown compilation error",
            "",
        ] {
            assert!(
                !is_workflow_authoring_error(message),
                "{message:?} must stay a system failure"
            );
        }
    }

    #[test]
    fn a_malformed_code_is_not_mistaken_for_one() {
        // Guards the prefix check against swallowing real failures whose text
        // happens to start with a bracket.
        for message in [
            "[E] missing code",
            "[Exyz] not a numeric code",
            "[E004 no closing bracket",
            "[E-1] negative",
            "prefixed [E004] not at the start",
        ] {
            assert!(
                !is_workflow_authoring_error(message),
                "{message:?} must not be read as a validation code"
            );
        }
    }
}
