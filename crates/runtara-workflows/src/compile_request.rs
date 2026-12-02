// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A compile handed to a compiler elsewhere: a WASI command in a VM that
//! grants it no filesystem, say, so a tenant's workflow is never compiled in
//! a process that serves tenants.
//!
//! The host turns a [`CompilationInput`] into a [`CompileRequest`] with
//! [`request`]: the workflow and its children, and every component the
//! compile may read, by file name and SHA-256 rather than bytes. The compiler
//! runs it with [`compile`], fetching each component by its SHA-256 only when
//! the compile first reads it, and hands back a [`CompileOutcome`] and the
//! composed `workflow.wasm`. The host writes them into its build directory
//! with [`apply`], answering as [`compile_workflow_direct`] would have.

use crate::direct_wasm::compile::compile_direct_lisp_workflow;
use crate::direct_wasm::compile::compile_direct_lisp_workflow_with;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use runtara_dsl::agent_meta::AgentCatalog;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::compile::{
    ChildDependency, DirectWorkflowCompileOptions, NativeCompilationResult, WorkflowCompilerMode,
};
use crate::compile_fs::{MemoryFs, in_memory};
use crate::direct_wasm::{DirectCompileError, DirectStdlibMode};
use crate::lisp_module::LispLowering;

/// Where the compiler sees the shared and agent components.
const COMPONENTS: &str = "/components";
/// Where it sees the `n`th extra components directory: `/extra/{n}`.
const EXTRA: &str = "/extra";
/// Where it builds.
const BUILD: &str = "/build";
/// The composed component, handed back on its own.
const WORKFLOW_WASM: &str = "workflow.wasm";

/// What a compile is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompileRole {
    /// A workflow, as [`compile_workflow_direct`] compiles it.
    #[default]
    Workflow,
    /// A workflow published as an agent, as its publish compiles it
    /// ([`crate::direct_wasm::WorkflowRole::PublishedAgent`], the runtime
    /// omitted where the graph allows).
    PublishedAgent,
}

/// A Lisp child workflow embedded by a Lisp workflow compile request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestLispChild {
    /// The step in the parent that embeds it.
    pub step_id: String,
    /// Its workflow id.
    pub workflow_id: String,
    /// The version the parent asked for.
    pub version_requested: String,
    /// The version that was resolved.
    pub version_resolved: i32,
    /// Its Lisp source.
    pub lisp_source: String,
}

/// Input for compiling a Lisp DSL 4.0 workflow natively (in-process or via sandbox).
#[derive(Clone)]
pub struct LispCompilationInput {
    /// The tenant the workflow belongs to.
    pub tenant_id: String,
    /// Unique workflow identifier.
    pub workflow_id: String,
    /// Workflow version number.
    pub version: u32,
    /// Root Lisp workflow source.
    pub lisp_source: String,
    /// Whether step-event tracking is enabled.
    pub track_events: bool,
    /// Preloaded embedded child Lisp workflows (at any depth).
    pub child_workflows: Vec<RequestLispChild>,
    /// Runtime agent catalog.
    pub agent_catalog: Option<Arc<AgentCatalog>>,
    /// Workflow slug for `PublishedAgent` role.
    pub agent_slug: Option<String>,
    /// Build it for a dry run: every agent not in
    /// [`DryRunCompile::real_agents`] is composed as the mock agent. The
    /// artifact imports `runtara:dry-run/mocks`, which only a dry run links,
    /// so it never runs as a normal run. `None` for every other compile.
    pub dry_run: Option<DryRunCompile>,
}

pub use crate::direct_wasm::DryRunCompile;

/// A compile, for a compiler elsewhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileRequest {
    /// What it is for.
    #[serde(default)]
    pub role: CompileRole,
    /// The tenant the workflow is.
    pub tenant_id: String,
    /// The workflow.
    pub workflow_id: String,
    /// Its version.
    pub version: u32,
    /// Native Lisp DSL 4.0 source; when set, compiled directly via `compile_direct_lisp_workflow`
    /// with zero DSL 3.9 `ExecutionGraph` involvement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lisp_source: Option<String>,
    /// Whether it records step events.
    pub track_events: bool,
    /// The Lisp child workflows it embeds (when `lisp_source` is set).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lisp_child_workflows: Vec<RequestLispChild>,
    /// The agent catalog it compiles against.
    pub agent_catalog: Option<AgentCatalog>,
    /// The agent catalog by its SHA-256, when it is not inline: the compiler
    /// fetches it as it fetches a component, so one that compiles one
    /// request after another fetches it once ([`catalog_by_digest`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_catalog_sha256: Option<String>,
    /// Its slug, for an agent-shaped compile.
    pub agent_slug: Option<String>,
    /// The checksum of its source.
    pub source_checksum: Option<String>,
    /// The shared and agent components, by file name: each file's SHA-256.
    pub components: BTreeMap<String, String>,
    /// The extra component directories, in order (a tenant's staged
    /// workflow-agents), each by file name: each file's SHA-256.
    pub extra_components: Vec<BTreeMap<String, String>>,
    /// How the workflow reaches the stdlib: the mode its runner runs the
    /// artifact in. A request without one compiles in the compiler's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdlib: Option<DirectStdlibMode>,
    /// Whether the outcome may name a file that lies in the composed
    /// component as it is by where it lies ([`CompileOutcome::files_in_artifact`]),
    /// rather than carry it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_in_artifact: bool,
    /// A dry-run build of a Lisp workflow ([`LispCompilationInput::dry_run`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<DryRunCompile>,
    /// How the workflow becomes wasm, where it is not the way in use: the
    /// lowering of the process that made the request
    /// ([`LispLowering::current`]). A compiler elsewhere has no environment
    /// to read the switch from. A request without one compiles in the
    /// compiler's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lisp_lowering: Option<LispLowering>,
}

/// The lowering a request carries: none for the way in use, so that a
/// request for it is what it was before there was another.
fn requested_lowering() -> Option<LispLowering> {
    Some(LispLowering::current()).filter(|lowering| *lowering != LispLowering::Manifest)
}

/// A child dependency the compile recorded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeChild {
    /// The step that embeds it.
    pub step_id: String,
    /// Its workflow id.
    pub child_workflow_id: String,
    /// The version asked for.
    pub child_version_requested: String,
    /// The version resolved.
    pub child_version_resolved: i32,
}

/// What a compile made, but its composed component.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileOutcome {
    /// The build directory's other files, by path relative to it, base64.
    pub files: BTreeMap<String, String>,
    /// The composed component's size.
    pub binary_size: usize,
    /// The composed component's SHA-256.
    pub binary_checksum: String,
    /// See [`NativeCompilationResult::package_size`].
    pub package_size: usize,
    /// The child workflows it depends on.
    pub child_dependencies: Vec<OutcomeChild>,
    /// Its variables' defaults.
    pub default_variables: Value,
    /// The trusted built-ins it pins.
    pub trusted_pins: Vec<String>,
    /// The build directory's files that lie in the composed component as
    /// they are, by path: their offset and length there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files_in_artifact: BTreeMap<String, (u64, u64)>,
}

/// What a compiler elsewhere posts as its run's outcome.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestOutcome {
    /// It compiled: what it made, and the SHA-256 of the composed component
    /// it handed back.
    Compiled {
        /// What the compile made, but the composed component.
        outcome: Box<CompileOutcome>,
        /// The SHA-256 the host answered for the handed-back component.
        workflow_wasm: String,
    },
    /// It did not.
    Failed(CompileFailure),
}

/// A compile that failed: what [`apply_failure`] turns back into the error
/// the compile would have returned in process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileFailure {
    /// The error's kind, as [`io::ErrorKind`]'s debug name.
    pub kind: String,
    /// Its message.
    pub message: String,
    /// A published workflow-agent built against a built-in no longer
    /// installed.
    pub stale: Option<Box<StaleDependency>>,
}

/// A published workflow-agent built against a built-in no longer installed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaleDependency {
    /// The workflow-agent to republish.
    pub dependency: String,
    /// The built-in it pins.
    pub agent: String,
    /// Its stale pins.
    pub pins: Vec<String>,
    /// The staged file, named as the compiler saw it.
    pub wasm_path: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The regular files directly in `dir`, each by name: its SHA-256, and where
/// it is.
fn listed(
    dir: &Path,
    paths: &mut BTreeMap<String, PathBuf>,
) -> io::Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // An extra directory that does not exist yet holds nothing.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let digest = digest_of(&entry.path())?;
        paths.insert(digest.clone(), entry.path());
        files.insert(name, digest);
    }
    Ok(files)
}

/// The SHA-256 of the file at `path`, read again only when the file is
/// another or changed (SYN-930): a compile names every component, and
/// hashing them all each time cost a remote compile much of its budget. A
/// file replaced or rewritten has another inode, size, modification or
/// change time.
fn digest_of(path: &Path) -> io::Result<String> {
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    };
    #[cfg(not(unix))]
    return Ok(sha256_hex(&std::fs::read(path)?));
    #[cfg(unix)]
    {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        type Identity = (u64, u64, u64, i64, i64, i64, i64);
        static KNOWN: OnceLock<Mutex<HashMap<PathBuf, (Identity, String)>>> = OnceLock::new();
        let known = KNOWN.get_or_init(Mutex::default);
        if let Some((seen, digest)) = known.lock().expect("digests").get(path)
            && *seen == identity
        {
            return Ok(digest.clone());
        }
        let digest = sha256_hex(&std::fs::read(path)?);
        known
            .lock()
            .expect("digests")
            .insert(path.to_path_buf(), (identity, digest.clone()));
        Ok(digest)
    }
}

/// Build a [`CompileRequest`] for a native Lisp DSL 4.0 workflow (zero DSL 3.9 `ExecutionGraph`).
pub fn request_lisp(
    input: &LispCompilationInput,
    options: &DirectWorkflowCompileOptions,
) -> io::Result<(CompileRequest, BTreeMap<String, PathBuf>)> {
    let mut paths = BTreeMap::new();
    let components = listed(&options.components_dir, &mut paths)?;
    let extra_components = options
        .extra_component_dirs
        .iter()
        .map(|dir| listed(dir, &mut paths))
        .collect::<io::Result<_>>()?;
    Ok((
        CompileRequest {
            role: CompileRole::Workflow,
            tenant_id: input.tenant_id.clone(),
            workflow_id: input.workflow_id.clone(),
            version: input.version,
            lisp_source: Some(input.lisp_source.clone()),
            track_events: input.track_events,
            lisp_child_workflows: input.child_workflows.clone(),
            agent_catalog: input.agent_catalog.as_deref().cloned(),
            agent_slug: input.agent_slug.clone(),
            source_checksum: options.source_checksum.clone(),
            components,
            extra_components,
            stdlib: Some(options.stdlib.unwrap_or_else(DirectStdlibMode::current)),
            agent_catalog_sha256: None,
            files_in_artifact: false,
            dry_run: input.dry_run.clone(),
            lisp_lowering: requested_lowering(),
        },
        paths,
    ))
}

/// Build a [`CompileRequest`] for publishing a native Lisp DSL 4.0 workflow as an agent.
pub fn request_lisp_published_agent(
    input: &LispCompilationInput,
    components_dir: &Path,
    extra_component_dirs: &[PathBuf],
    source_checksum: Option<String>,
    stdlib: DirectStdlibMode,
) -> io::Result<(CompileRequest, BTreeMap<String, PathBuf>)> {
    let mut paths = BTreeMap::new();
    let components = listed(components_dir, &mut paths)?;
    let extra_components = extra_component_dirs
        .iter()
        .map(|dir| listed(dir, &mut paths))
        .collect::<io::Result<_>>()?;
    Ok((
        CompileRequest {
            role: CompileRole::PublishedAgent,
            tenant_id: input.tenant_id.clone(),
            workflow_id: input.workflow_id.clone(),
            version: input.version,
            lisp_source: Some(input.lisp_source.clone()),
            track_events: input.track_events,
            lisp_child_workflows: input.child_workflows.clone(),
            agent_catalog: input.agent_catalog.as_deref().cloned(),
            agent_slug: input.agent_slug.clone(),
            source_checksum,
            components,
            extra_components,
            stdlib: Some(stdlib),
            agent_catalog_sha256: None,
            files_in_artifact: false,
            dry_run: None,
            lisp_lowering: requested_lowering(),
        },
        paths,
    ))
}

/// Compile a native Lisp DSL 4.0 workflow directly into a composed `workflow.wasm`
/// with zero DSL 3.9 `ExecutionGraph` involvement.
pub fn compile_lisp_workflow_direct(
    input: LispCompilationInput,
    options: DirectWorkflowCompileOptions,
) -> io::Result<NativeCompilationResult> {
    use crate::direct_wasm::{
        DirectLispChildWorkflowInput, DirectLispCompilationInput, WorkflowRole,
        compose_direct_workflow_with_extra_dirs, default_lisp_variables, trusted_artifact_pins,
    };

    if LispLowering::current() == LispLowering::Module {
        return compile_lisp_workflow_as_component(input, options);
    }

    let root_wf = runtara_lisp::parse_workflow(&input.lisp_source).map_err(|d| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Lisp parse error: {d}"),
        )
    })?;
    let mut parsed_children = Vec::with_capacity(input.child_workflows.len());
    for child in &input.child_workflows {
        let cwf = runtara_lisp::parse_workflow(&child.lisp_source).map_err(|d| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "child workflow '{}' Lisp parse error: {d}",
                    child.workflow_id
                ),
            )
        })?;
        parsed_children.push(DirectLispChildWorkflowInput {
            step_id: Some(child.step_id.clone()),
            workflow_id: child.workflow_id.clone(),
            version_requested: child.version_requested.clone(),
            version_resolved: child.version_resolved,
            workflow: cwf,
        });
    }
    let default_variables = default_lisp_variables(&root_wf);
    let stdlib_mode = options.stdlib.unwrap_or_else(DirectStdlibMode::current);
    let mut compiled = stdlib_mode
        .scope(|| {
            let mut res = compile_direct_lisp_workflow_with(
                DirectLispCompilationInput {
                    workflow_id: input.workflow_id.clone(),
                    version: input.version,
                    source_checksum: options.source_checksum.clone(),
                    workflow: root_wf,
                    child_workflows: parsed_children,
                    agent_id_map: std::collections::HashMap::new(),
                    output_dir: options.output_dir.clone(),
                    track_events: input.track_events,
                    agent_catalog: input.agent_catalog.clone(),
                    agent_slug: input.agent_slug.clone(),
                },
                WorkflowRole::Root,
                false,
                input.dry_run.as_ref(),
            )?;
            compose_direct_workflow_with_extra_dirs(
                &mut res,
                &options.components_dir,
                &options.extra_component_dirs,
            )?;
            Ok::<_, DirectCompileError>(res)
        })
        .map_err(crate::compile::direct_compile_error_to_io)?;

    let composed_path = compiled.composed_wasm_path.take().ok_or_else(|| {
        io::Error::other("direct Lisp composition produced no composed workflow.wasm")
    })?;
    let composed_bytes = crate::compile_fs::read(&composed_path)?;
    let trusted_pins = trusted_artifact_pins(&composed_bytes)
        .map_err(|e| io::Error::other(format!("trusted pin inspection failed: {e}")))?;
    let binary_checksum = sha256_hex(&composed_bytes);
    let binary_size = composed_bytes.len();
    let child_dependencies = compiled
        .artifact_metadata
        .child_workflows
        .iter()
        .map(|c| ChildDependency {
            step_id: c.step_id.clone(),
            child_workflow_id: c.workflow_id.clone(),
            child_version_requested: c.version_requested.clone(),
            child_version_resolved: c.version_resolved,
        })
        .collect();

    Ok(NativeCompilationResult {
        binary_path: composed_path,
        build_dir: compiled.build_dir,
        binary_size,
        binary_checksum,
        package_size: 0,
        child_dependencies,
        default_variables,
        compiler_mode: WorkflowCompilerMode::DirectWasm,
        trusted_pins: trusted_pins.into_iter().collect(),
    })
}

/// [`compile_lisp_workflow_direct`] under the module lowering
/// ([`LispLowering::Module`]): the workflow compiled by the Runtara Lisp
/// compiler against the runtime module in the components directory
/// ([`crate::lisp_component`]), and composed with the agents it calls into
/// the artifact any workflow has. The build is where the way in use puts
/// its own, and answers the same.
///
/// What that route cannot compile yet is refused
/// ([`io::ErrorKind::Unsupported`], `docs/lisp-module.md`): a dry-run build
/// among it. Under `track_events` a run reports its steps as events, as one
/// compiled the way in use does: the module carries the setting to the
/// runtime module.
fn compile_lisp_workflow_as_component(
    input: LispCompilationInput,
    options: DirectWorkflowCompileOptions,
) -> io::Result<NativeCompilationResult> {
    // The compiler recurses as deep as the source nests, and a caller's
    // thread may have a small stack: as the way in use does, compile on a
    // thread with room. (On WASI, which has no threads, the compiler's own
    // build gives its main thread the stack.)
    #[cfg(target_os = "wasi")]
    {
        compile_lisp_workflow_as_component_here(input, options)
    }
    #[cfg(not(target_os = "wasi"))]
    {
        let memory = crate::compile_fs::current();
        let handle = std::thread::Builder::new()
            .name("lisp-module-compile".to_string())
            .stack_size(256 * 1024 * 1024)
            .spawn(move || {
                let compile = || compile_lisp_workflow_as_component_here(input, options);
                match memory {
                    Some(memory) => in_memory(memory, compile),
                    None => compile(),
                }
            })?;
        match handle.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

fn compile_lisp_workflow_as_component_here(
    input: LispCompilationInput,
    options: DirectWorkflowCompileOptions,
) -> io::Result<NativeCompilationResult> {
    use crate::direct_wasm::{
        DirectChildWorkflowDependencyMetadata, LispComponentInput, compose_lisp_component,
        default_lisp_variables,
    };
    use crate::lisp_component::{NOT_YET, RUNTIME_MODULE_FILE, compile_lisp_component_module};

    if input.dry_run.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{NOT_YET} be built for a dry run"),
        ));
    }
    let root = runtara_lisp::parse_workflow(&input.lisp_source).map_err(|d| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Lisp parse error: {d}"),
        )
    })?;
    let runtime_path = options.components_dir.join(RUNTIME_MODULE_FILE);
    let runtime_module = crate::compile_fs::read(&runtime_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "the module lowering needs Runtara's runtime module at {}: {error}",
                runtime_path.display()
            ),
        )
    })?;
    let no_agents = AgentCatalog::default();
    let catalog = input.agent_catalog.as_deref().unwrap_or(&no_agents);
    let children: std::collections::HashMap<String, String> = input
        .child_workflows
        .iter()
        .map(|child| (child.workflow_id.clone(), child.lisp_source.clone()))
        .collect();
    let component = compile_lisp_component_module(
        &input.lisp_source,
        &children,
        catalog,
        &Default::default(),
        &runtime_module,
        crate::lisp_component::ComponentSettings {
            track_events: input.track_events,
        },
    )
    .map_err(|error| {
        let kind = match error.starts_with(NOT_YET) {
            true => io::ErrorKind::Unsupported,
            false => io::ErrorKind::InvalidInput,
        };
        io::Error::new(kind, error)
    })?;

    let source_checksum = options
        .source_checksum
        .clone()
        .unwrap_or_else(|| sha256_hex(input.lisp_source.as_bytes()));
    // A child is compiled into the module. What the parent depends on is
    // still each child it was given: when one changes, so does the parent.
    let child_workflows: Vec<DirectChildWorkflowDependencyMetadata> = input
        .child_workflows
        .iter()
        .map(|child| DirectChildWorkflowDependencyMetadata {
            step_id: child.step_id.clone(),
            workflow_id: child.workflow_id.clone(),
            version_requested: child.version_requested.clone(),
            version_resolved: child.version_resolved,
            // A child has no manifest: its source stands where one does.
            manifest_checksum: sha256_hex(child.lisp_source.as_bytes()),
            feature_summary: Default::default(),
        })
        .collect();
    let build_dir = options.output_dir.join(format!(
        "{}-v{}-direct",
        crate::direct_wasm::compile::sanitize_path_segment(&input.workflow_id),
        input.version
    ));
    let description = component.compiled.description.to_string();
    let composed = compose_lisp_component(LispComponentInput {
        core_module: &component.compiled.module,
        description: description.as_bytes(),
        workflow_id: &input.workflow_id,
        version: input.version,
        source_checksum: &source_checksum,
        build_dir: &build_dir,
        components_dir: &options.components_dir,
        agents: &component.agents,
        workflow_agents: &component.workflow_agents,
        extra_component_dirs: &options.extra_component_dirs,
        suspends_at: &component.suspends_at,
        child_workflows: &child_workflows,
    })
    .map_err(crate::compile::direct_compile_error_to_io)?;
    Ok(NativeCompilationResult {
        binary_path: composed.wasm_path,
        binary_size: composed.wasm_size,
        binary_checksum: composed.wasm_checksum,
        build_dir,
        package_size: 0,
        child_dependencies: child_workflows
            .into_iter()
            .map(|child| ChildDependency {
                step_id: child.step_id,
                child_workflow_id: child.workflow_id,
                child_version_requested: child.version_requested,
                child_version_resolved: child.version_resolved,
            })
            .collect(),
        default_variables: default_lisp_variables(&root),
        compiler_mode: WorkflowCompilerMode::DirectWasm,
        trusted_pins: composed.trusted_pins,
    })
}

/// Compiles a workflow to publish as an agent under the module lowering
/// ([`LispLowering::Module`]).
///
/// A workflow compiled that way calls a published workflow as a child run,
/// so no component of the published workflow is composed into a caller, and
/// none is made here that could be. What is published is the artifact a run
/// of the workflow has: a caller's compile reads from it which versions of
/// the trusted built-ins the published workflow was published against. It is
/// compiled without step events, as a workflow published as an agent is.
pub fn compile_lisp_published_agent_as_component(
    mut input: LispCompilationInput,
    options: DirectWorkflowCompileOptions,
) -> io::Result<PublishedAgent> {
    input.track_events = false;
    input.dry_run = None;
    let compiled = compile_lisp_workflow_as_component(input, options)?;
    let metadata = crate::compile_fs::read(
        compiled
            .build_dir
            .join(crate::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME),
    )?;
    Ok(PublishedAgent {
        wasm_path: compiled.binary_path,
        wasm_size: compiled.binary_size,
        artifact_metadata: serde_json::from_slice(&metadata)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    })
}

/// Compiles `request` with no filesystem: each component is fetched by its
/// SHA-256 through `fetch` the first time the compile reads it, and checked
/// against it. Answers what the compile made and the composed component, or
/// why it failed.
pub fn compile(
    request: CompileRequest,
    fetch: impl Fn(&str) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> Result<(CompileOutcome, Vec<u8>), CompileFailure> {
    let stdlib = request.stdlib.unwrap_or_else(DirectStdlibMode::current);
    let lowering = request.lisp_lowering.unwrap_or_else(LispLowering::current);
    lowering.scope(|| stdlib.scope(|| compile_in_mode(request, fetch, false)))
}

/// [`compile`] with a `fetch` that answers only bytes whose SHA-256 is the
/// digest asked for, so the compile does not check them again: a compiler
/// that keeps what it fetched checks each file once, not on every compile.
pub fn compile_verified(
    request: CompileRequest,
    fetch: impl Fn(&str) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> Result<(CompileOutcome, Vec<u8>), CompileFailure> {
    let stdlib = request.stdlib.unwrap_or_else(DirectStdlibMode::current);
    let lowering = request.lisp_lowering.unwrap_or_else(LispLowering::current);
    lowering.scope(|| stdlib.scope(|| compile_in_mode(request, fetch, true)))
}

/// Takes `request`'s inline agent catalog out, to be served as a file by its
/// SHA-256 ([`CompileRequest::agent_catalog_sha256`]): answers that digest
/// and the file's bytes, or nothing when the request has no inline catalog.
pub fn catalog_by_digest(request: &mut CompileRequest) -> io::Result<Option<(String, Vec<u8>)>> {
    let Some(catalog) = request.agent_catalog.take() else {
        return Ok(None);
    };
    let bytes = serde_json::to_vec(&catalog)?;
    let digest = sha256_hex(&bytes);
    request.agent_catalog_sha256 = Some(digest.clone());
    Ok(Some((digest, bytes)))
}

fn compile_in_mode(
    mut request: CompileRequest,
    fetch: impl Fn(&str) -> io::Result<Vec<u8>> + Send + Sync + 'static,
    verified: bool,
) -> Result<(CompileOutcome, Vec<u8>), CompileFailure> {
    if request.agent_catalog.is_none()
        && let Some(digest) = request.agent_catalog_sha256.take()
    {
        let bytes = fetch(&digest).map_err(failure)?;
        if !verified && sha256_hex(&bytes) != digest {
            return Err(failure(io::Error::new(
                io::ErrorKind::InvalidData,
                "the agent catalog is not the file it was named for",
            )));
        }
        request.agent_catalog = Some(
            serde_json::from_slice(&bytes)
                .map_err(|error| failure(io::Error::new(io::ErrorKind::InvalidData, error)))?,
        );
    }
    let by_reference = request.files_in_artifact;
    let mut by_path = BTreeMap::new();
    for (name, digest) in &request.components {
        by_path.insert(Path::new(COMPONENTS).join(name), digest.clone());
    }
    let extra_dirs: Vec<PathBuf> = (0..request.extra_components.len())
        .map(|index| Path::new(EXTRA).join(index.to_string()))
        .collect();
    for (dir, files) in extra_dirs.iter().zip(&request.extra_components) {
        for (name, digest) in files {
            by_path.insert(dir.join(name), digest.clone());
        }
    }
    let known: Vec<PathBuf> = by_path.keys().cloned().collect();
    let memory = MemoryFs::with_loader(
        known,
        Box::new(move |path| {
            let digest = by_path.get(path).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
            })?;
            let bytes = fetch(digest)?;
            if !verified && sha256_hex(&bytes) != *digest {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not the file it was named for", path.display()),
                ));
            }
            Ok(bytes)
        }),
    );
    // Under the module lowering a workflow published as an agent is its own
    // run's artifact ([`compile_lisp_published_agent_as_component`]), which
    // the compile below makes.
    if request.role == CompileRole::PublishedAgent
        && LispLowering::current() != LispLowering::Module
    {
        return compile_published_agent(request, extra_dirs, memory, by_reference);
    }
    if let Some(lisp_source) = request.lisp_source {
        let input = LispCompilationInput {
            tenant_id: request.tenant_id,
            workflow_id: request.workflow_id,
            version: request.version,
            lisp_source,
            track_events: request.track_events,
            child_workflows: request.lisp_child_workflows,
            agent_catalog: request.agent_catalog.map(Arc::new),
            agent_slug: request.agent_slug,
            dry_run: request.dry_run,
        };
        let options = DirectWorkflowCompileOptions {
            output_dir: PathBuf::from(BUILD),
            components_dir: PathBuf::from(COMPONENTS),
            extra_component_dirs: extra_dirs,
            source_checksum: request.source_checksum,
            stdlib: request.stdlib,
        };
        let result = in_memory(memory.clone(), || {
            compile_lisp_workflow_direct(input, options)
        })
        .map_err(failure)?;
        let (files, files_in_artifact, wasm) =
            handed_back(&memory, &result.build_dir, by_reference)?;
        return Ok((
            CompileOutcome {
                files,
                files_in_artifact,
                binary_size: result.binary_size,
                binary_checksum: result.binary_checksum,
                package_size: result.package_size,
                child_dependencies: result
                    .child_dependencies
                    .into_iter()
                    .map(|child| OutcomeChild {
                        step_id: child.step_id,
                        child_workflow_id: child.child_workflow_id,
                        child_version_requested: child.child_version_requested,
                        child_version_resolved: child.child_version_resolved,
                    })
                    .collect(),
                default_variables: result.default_variables,
                trusted_pins: result.trusted_pins,
            },
            wasm,
        ));
    }
    // A workflow is Runtara Lisp: a request that carries no source carries
    // nothing this compiler compiles.
    let _ = (memory, extra_dirs, by_reference);
    Err(failure(io::Error::new(
        io::ErrorKind::InvalidInput,
        "the compile request has no Lisp source: a workflow saved as a graph is no longer compiled",
    )))
}

/// [`compile`] for a workflow published as an agent.
fn compile_published_agent(
    request: CompileRequest,
    extra_dirs: Vec<PathBuf>,
    memory: Arc<MemoryFs>,
    by_reference: bool,
) -> Result<(CompileOutcome, Vec<u8>), CompileFailure> {
    use crate::direct_wasm::{
        DirectLispChildWorkflowInput, DirectLispCompilationInput, WorkflowRole,
        compose_direct_workflow_with_extra_dirs,
    };
    if let Some(lisp_source) = request.lisp_source {
        let root_wf = runtara_lisp::parse_workflow(&lisp_source).map_err(|d| {
            failure(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Lisp parse error: {d}"),
            ))
        })?;
        let mut parsed_children = Vec::with_capacity(request.lisp_child_workflows.len());
        for child in request.lisp_child_workflows {
            let cwf = runtara_lisp::parse_workflow(&child.lisp_source).map_err(|d| {
                failure(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "child workflow '{}' Lisp parse error: {d}",
                        child.workflow_id
                    ),
                ))
            })?;
            parsed_children.push(DirectLispChildWorkflowInput {
                step_id: Some(child.step_id),
                workflow_id: child.workflow_id,
                version_requested: child.version_requested,
                version_resolved: child.version_resolved,
                workflow: cwf,
            });
        }
        let input = DirectLispCompilationInput {
            workflow_id: request.workflow_id,
            version: request.version,
            source_checksum: request.source_checksum,
            workflow: root_wf,
            child_workflows: parsed_children,
            agent_id_map: std::collections::HashMap::new(),
            output_dir: PathBuf::from(BUILD),
            track_events: request.track_events,
            agent_catalog: request.agent_catalog.map(Arc::new),
            agent_slug: request.agent_slug,
        };
        let result = in_memory(memory.clone(), || {
            let mut result =
                compile_direct_lisp_workflow(input, WorkflowRole::PublishedAgent, true)?;
            compose_direct_workflow_with_extra_dirs(
                &mut result,
                Path::new(COMPONENTS),
                &extra_dirs,
            )?;
            Ok::<_, DirectCompileError>(result)
        })
        .map_err(|error| failure(crate::compile::direct_compile_error_to_io(error)))?;
        let (files, files_in_artifact, wasm) =
            handed_back(&memory, &result.build_dir, by_reference)?;
        return Ok((
            CompileOutcome {
                files,
                files_in_artifact,
                binary_size: result.wasm_size,
                binary_checksum: result.wasm_checksum,
                package_size: 0,
                child_dependencies: Vec::new(),
                default_variables: Value::Null,
                trusted_pins: Vec::new(),
            },
            wasm,
        ));
    }
    let _ = (memory, extra_dirs, by_reference);
    Err(failure(io::Error::new(
        io::ErrorKind::InvalidInput,
        "the publish request has no Lisp source: a workflow saved as a graph is no longer compiled",
    )))
}

/// The build in `build_dir`: its files but the composed component, base64,
/// and that component.
fn handed_back(
    memory: &MemoryFs,
    build_dir: &Path,
    by_reference: bool,
) -> Result<HandedBack, CompileFailure> {
    let mut built = BTreeMap::new();
    let mut wasm = None;
    for (relative, bytes) in memory.under(build_dir) {
        if relative == Path::new(WORKFLOW_WASM) {
            wasm = Some(bytes);
        } else {
            built.insert(relative.to_string_lossy().into_owned(), bytes);
        }
    }
    let wasm = wasm.ok_or_else(|| CompileFailure {
        kind: format!("{:?}", io::ErrorKind::Other),
        message: "the compile composed no workflow.wasm".into(),
        stale: None,
    })?;
    let mut files = BTreeMap::new();
    let mut in_artifact = BTreeMap::new();
    for (relative, bytes) in built {
        // A file the composed component holds as it is (the workflow's own
        // logic) goes by where it lies: it would cross twice otherwise.
        let found = (by_reference && bytes.len() >= IN_ARTIFACT_MIN)
            .then(|| memchr::memmem::find(&wasm, &bytes))
            .flatten();
        match found {
            Some(offset) => {
                in_artifact.insert(relative, (offset as u64, bytes.len() as u64));
            }
            None => {
                files.insert(relative, STANDARD.encode(bytes));
            }
        }
    }
    Ok((files, in_artifact, wasm))
}

/// A build's files, base64; those the composed component holds, by where;
/// and the composed component.
type HandedBack = (
    BTreeMap<String, String>,
    BTreeMap<String, (u64, u64)>,
    Vec<u8>,
);

/// The most files an outcome names by where they lie in the composed
/// component: a build has a handful.
const MAX_FILES_IN_ARTIFACT: usize = 16;

/// The least a file is for the outcome to name it by where it lies.
const IN_ARTIFACT_MIN: usize = 1024;

fn failure(error: io::Error) -> CompileFailure {
    let stale = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<DirectCompileError>())
        .and_then(|inner| match inner {
            DirectCompileError::StaleTrustedDependency {
                dependency,
                agent,
                pins,
                wasm_path,
            } => Some(Box::new(StaleDependency {
                dependency: dependency.clone(),
                agent: agent.clone(),
                pins: pins.clone(),
                wasm_path: wasm_path.display().to_string(),
            })),
            _ => None,
        });
    CompileFailure {
        kind: format!("{:?}", error.kind()),
        message: error.to_string(),
        stale,
    }
}

/// The error a failed compile elsewhere would have returned in process: a
/// stale workflow-agent's staged file is named as the host has it, from the
/// `options` the request was made with.
pub fn apply_failure(failure: CompileFailure, options: &DirectWorkflowCompileOptions) -> io::Error {
    if let Some(stale) = failure.stale {
        let StaleDependency {
            dependency,
            agent,
            pins,
            wasm_path: seen,
        } = *stale;
        let seen = PathBuf::from(seen);
        let wasm_path = seen
            .strip_prefix(EXTRA)
            .ok()
            .and_then(|rest| {
                let mut parts = rest.components();
                let index: usize = parts.next()?.as_os_str().to_str()?.parse().ok()?;
                Some(
                    options
                        .extra_component_dirs
                        .get(index)?
                        .join(parts.as_path()),
                )
            })
            .or_else(|| {
                seen.strip_prefix(COMPONENTS)
                    .ok()
                    .map(|rest| options.components_dir.join(rest))
            })
            .unwrap_or(seen);
        return io::Error::other(DirectCompileError::StaleTrustedDependency {
            dependency,
            agent,
            pins,
            wasm_path,
        });
    }
    // Its message names the paths the compiler saw: name the host's.
    let mut message = failure.message;
    for (index, dir) in options.extra_component_dirs.iter().enumerate().rev() {
        message = message.replace(&format!("{EXTRA}/{index}/"), &format!("{}/", dir.display()));
    }
    let message = message.replace(
        &format!("{COMPONENTS}/"),
        &format!("{}/", options.components_dir.display()),
    );
    let kind = match failure.kind.as_str() {
        "Unsupported" => io::ErrorKind::Unsupported,
        "InvalidInput" => io::ErrorKind::InvalidInput,
        "InvalidData" => io::ErrorKind::InvalidData,
        "NotFound" => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, message)
}

/// Writes what a compile elsewhere made into `options.output_dir`, as the
/// compile would have, and answers as [`compile_workflow_direct`] would
/// have. The composed component must be the one the outcome names.
pub fn apply(
    outcome: CompileOutcome,
    workflow_wasm: &[u8],
    workflow_id: &str,
    version: u32,
    options: &DirectWorkflowCompileOptions,
) -> io::Result<NativeCompilationResult> {
    let (build_dir, binary_path) = write_build(
        &outcome,
        workflow_wasm,
        workflow_id,
        version,
        &options.output_dir,
    )?;
    Ok(NativeCompilationResult {
        binary_path,
        binary_size: outcome.binary_size,
        binary_checksum: outcome.binary_checksum,
        build_dir,
        package_size: outcome.package_size,
        child_dependencies: outcome
            .child_dependencies
            .into_iter()
            .map(|child| ChildDependency {
                step_id: child.step_id,
                child_workflow_id: child.child_workflow_id,
                child_version_requested: child.child_version_requested,
                child_version_resolved: child.child_version_resolved,
            })
            .collect(),
        default_variables: outcome.default_variables,
        compiler_mode: WorkflowCompilerMode::DirectWasm,
        trusted_pins: outcome.trusted_pins,
    })
}

/// A workflow-agent compiled for publishing elsewhere: its composed
/// component and its artifact metadata, written where its publish would
/// have written them.
#[derive(Debug)]
pub struct PublishedAgent {
    /// The composed component.
    pub wasm_path: PathBuf,
    /// Its size.
    pub wasm_size: usize,
    /// Its artifact metadata.
    pub artifact_metadata: crate::direct_wasm::DirectArtifactMetadata,
}

/// Writes what a publish compile elsewhere made into `output_dir`, as the
/// compile would have.
pub fn apply_published_agent(
    outcome: CompileOutcome,
    workflow_wasm: &[u8],
    workflow_id: &str,
    version: u32,
    output_dir: &Path,
) -> io::Result<PublishedAgent> {
    let (build_dir, wasm_path) =
        write_build(&outcome, workflow_wasm, workflow_id, version, output_dir)?;
    let metadata = std::fs::read(
        build_dir.join(crate::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME),
    )?;
    let artifact_metadata = serde_json::from_slice(&metadata)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(PublishedAgent {
        wasm_path,
        wasm_size: workflow_wasm.len(),
        artifact_metadata,
    })
}

/// Writes a compile's build into `output_dir`, as the compile would have:
/// answers its directory and composed component.
fn write_build(
    outcome: &CompileOutcome,
    workflow_wasm: &[u8],
    workflow_id: &str,
    version: u32,
    output_dir: &Path,
) -> io::Result<(PathBuf, PathBuf)> {
    if sha256_hex(workflow_wasm) != outcome.binary_checksum
        || workflow_wasm.len() != outcome.binary_size
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the composed component is not the one the compile made",
        ));
    }
    let build_dir = output_dir.join(format!(
        "{}-v{}-direct",
        crate::direct_wasm::compile::sanitize_path_segment(workflow_id),
        version
    ));
    let _ = std::fs::remove_dir_all(&build_dir);
    std::fs::create_dir_all(&build_dir)?;
    // A few files, and no more bytes than the component has: naming its
    // bytes again and again copies nothing more.
    let named: u64 = outcome
        .files_in_artifact
        .values()
        .map(|&(_, length)| length)
        .fold(0, u64::saturating_add);
    if outcome.files_in_artifact.len() > MAX_FILES_IN_ARTIFACT || named > workflow_wasm.len() as u64
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the outcome names more of the composed component than it holds",
        ));
    }
    let in_artifact = outcome
        .files_in_artifact
        .iter()
        .map(|(relative, &(offset, length))| {
            let bytes = usize::try_from(offset)
                .ok()
                .zip(usize::try_from(length).ok())
                .and_then(|(offset, length)| workflow_wasm.get(offset..offset.checked_add(length)?))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{relative} is not within the composed component"),
                    )
                })?;
            Ok((relative, std::borrow::Cow::Borrowed(bytes)))
        });
    let inline = outcome.files.iter().map(|(relative, encoded)| {
        STANDARD
            .decode(encoded)
            .map(|bytes| (relative, std::borrow::Cow::Owned(bytes)))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    });
    for file in inline.chain(in_artifact) {
        let (relative, bytes) = file?;
        let relative = Path::new(relative);
        // Only paths beneath the build directory.
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not within the build", relative.display()),
            ));
        }
        let path = build_dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &*bytes)?;
    }
    let binary_path = build_dir.join(WORKFLOW_WASM);
    std::fs::write(&binary_path, workflow_wasm)?;
    Ok((build_dir, binary_path))
}

#[cfg(test)]
mod digest_tests {
    use super::*;
    use runtara_dsl::ExecutionGraph;

    /// A component's digest is read again once the file is rewritten, even
    /// to the same size, and not otherwise.
    #[test]
    fn a_rewritten_component_is_hashed_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.wasm");
        std::fs::write(&path, b"first").unwrap();
        assert_eq!(digest_of(&path).unwrap(), sha256_hex(b"first"));
        assert_eq!(digest_of(&path).unwrap(), sha256_hex(b"first"));
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, b"other").unwrap();
        assert_eq!(digest_of(&path).unwrap(), sha256_hex(b"other"));
        let replacement = dir.path().join("agent.new");
        std::fs::write(&replacement, b"third").unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(digest_of(&path).unwrap(), sha256_hex(b"third"));
    }

    #[test]
    fn lisp_closure_validation_and_sandboxed_compile_request_work_without_dsl39() {
        use crate::validation::{
            ClosureValidationRequest, LispClosureChild, LispClosureValidationInput,
            validate_closure_request,
        };

        let child_src = r#"(ns workflow.doubler)
(def config {:name "Doubler" :inputs {:n {:type :integer :required true}}})
(defn run [data] {:out (* (:n data) 2)})"#;

        let parent_src = r#"(ns demo.parent
  (:require [workflow.doubler :as doubler]))
(def config {:name "Parent" :inputs {:x {:type :integer :required true}}})
(defn run [data]
  (let [r (doubler/run {:n (:x data)})]
    {:res (:out r)}))"#;

        // 1. Valid Lisp closure passes via `validate_closure_request`
        let ok_req = ClosureValidationRequest {
            root_workflow_id: "parent".to_string(),
            root: ExecutionGraph::default(),
            catalog: AgentCatalog::default(),
            children: Vec::new(),
            lisp: Some(LispClosureValidationInput {
                root_source: parent_src.to_string(),
                children: vec![LispClosureChild {
                    workflow_id: "doubler".to_string(),
                    version: 1,
                    lisp_source: child_src.to_string(),
                }],
            }),
        };
        let ok_report = validate_closure_request(&ok_req);
        assert!(ok_report.is_ok(), "{ok_report:?}");

        // 2. Missing child surfaces E124
        let missing_req = ClosureValidationRequest {
            root_workflow_id: "parent".to_string(),
            root: ExecutionGraph::default(),
            catalog: AgentCatalog::default(),
            children: Vec::new(),
            lisp: Some(LispClosureValidationInput {
                root_source: parent_src.to_string(),
                children: Vec::new(),
            }),
        };
        let missing_report = validate_closure_request(&missing_req);
        assert!(!missing_report.is_ok());

        // 3. Cycle A -> B -> A surfaces E090
        let cyclic_child = r#"(ns workflow.doubler
  (:require [workflow.parent :as parent]))
(def config {:name "Cyclic"})
(defn run [data] (parent/run {:x 1}))"#;
        let cycle_req = ClosureValidationRequest {
            root_workflow_id: "parent".to_string(),
            root: ExecutionGraph::default(),
            catalog: AgentCatalog::default(),
            children: Vec::new(),
            lisp: Some(LispClosureValidationInput {
                root_source: parent_src.to_string(),
                children: vec![LispClosureChild {
                    workflow_id: "doubler".to_string(),
                    version: 1,
                    lisp_source: cyclic_child.to_string(),
                }],
            }),
        };
        let cycle_report = validate_closure_request(&cycle_req);
        assert!(!cycle_report.is_ok());

        // 4. Sandboxed `compile_request::compile` (MemoryFs) compiles both Workflow & PublishedAgent
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let components_dir = workspace_root.join("target/wasm32-wasip2/release");
        if !components_dir.join("runtara_workflow_stdlib.wasm").exists() {
            return;
        }
        let out_dir = tempfile::tempdir().unwrap();
        let input = LispCompilationInput {
            tenant_id: "t1".to_string(),
            workflow_id: "parent".to_string(),
            version: 1,
            lisp_source: parent_src.to_string(),
            track_events: false,
            child_workflows: vec![RequestLispChild {
                step_id: "r".to_string(),
                workflow_id: "doubler".to_string(),
                version_requested: "latest".to_string(),
                version_resolved: 1,
                lisp_source: child_src.to_string(),
            }],
            agent_catalog: Some(Arc::new(AgentCatalog::default())),
            agent_slug: Some("parent-agent".to_string()),
            dry_run: None,
        };
        let opts = DirectWorkflowCompileOptions {
            output_dir: out_dir.path().to_path_buf(),
            components_dir: components_dir.clone(),
            extra_component_dirs: Vec::new(),
            source_checksum: Some("chk1".to_string()),
            stdlib: Some(DirectStdlibMode::Fused),
        };
        let (req, by_digest) = request_lisp(&input, &opts).unwrap();
        let (outcome, wasm) = compile(req, move |digest| {
            let path = by_digest
                .get(digest)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, digest.to_owned()))?;
            std::fs::read(path)
        })
        .expect("sandboxed Lisp Workflow compile should succeed");
        assert!(!wasm.is_empty());
        assert_eq!(outcome.binary_size, wasm.len());

        let (pub_req, pub_digests) = request_lisp_published_agent(
            &input,
            &components_dir,
            &[],
            Some("chk1".to_string()),
            DirectStdlibMode::Fused,
        )
        .unwrap();
        let (pub_outcome, pub_wasm) = compile(pub_req, move |digest| {
            let path = pub_digests
                .get(digest)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, digest.to_owned()))?;
            std::fs::read(path)
        })
        .expect("sandboxed Lisp PublishedAgent compile should succeed");
        assert!(!pub_wasm.is_empty());
        assert_eq!(pub_outcome.binary_size, pub_wasm.len());
    }

    /// A dry-run build crosses to a compiler elsewhere with its request, and
    /// what it composes imports the dry run's mocks in place of the mocked
    /// agent: it links only where a dry run links them.
    #[test]
    fn a_sandboxed_dry_run_build_composes_the_mock_agent() {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let components_dir = workspace_root.join("target/wasm32-wasip2/release");
        if !components_dir
            .join(crate::direct_wasm::DRY_RUN_MOCK_WASM)
            .exists()
            || !components_dir
                .join("runtara_agent_crypto.meta.json")
                .exists()
        {
            return;
        }
        let catalog = AgentCatalog::from_meta_dir(&components_dir).expect("catalog");
        let out_dir = tempfile::tempdir().unwrap();
        let input = LispCompilationInput {
            tenant_id: "t1".to_string(),
            workflow_id: "dry".to_string(),
            version: 1,
            lisp_source: r#"(ns dry.sandboxed (:require [crypto :as crypto]))
(defn run [data]
  (let [digest (crypto/hash {:data "x" :algorithm "sha256"})] (:hash digest)))"#
                .to_string(),
            track_events: false,
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::new(catalog)),
            agent_slug: None,
            dry_run: Some(DryRunCompile::default()),
        };
        let opts = DirectWorkflowCompileOptions {
            output_dir: out_dir.path().to_path_buf(),
            components_dir: components_dir.clone(),
            extra_component_dirs: Vec::new(),
            source_checksum: None,
            stdlib: Some(DirectStdlibMode::Fused),
        };
        let (req, by_digest) = request_lisp(&input, &opts).unwrap();
        let wire: CompileRequest =
            serde_json::from_slice(&serde_json::to_vec(&req).unwrap()).unwrap();
        assert_eq!(wire.dry_run, Some(DryRunCompile::default()));
        // Compiled by the Runtara Lisp compiler, a dry-run build is refused
        // (`docs/lisp-module.md`): the request carries that lowering, and
        // the compiler elsewhere says so.
        if wire.lisp_lowering == Some(LispLowering::Module) {
            let by_digest = by_digest.clone();
            let failure = compile(wire, move |digest| {
                let path = by_digest
                    .get(digest)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, digest.to_owned()))?;
                std::fs::read(path)
            })
            .expect_err("a dry-run build is refused under the module lowering");
            assert_eq!(failure.kind, "Unsupported");
            assert!(
                failure.message.ends_with("be built for a dry run"),
                "{failure:?}"
            );
            return;
        }
        let (_, wasm) = compile(wire, move |digest| {
            let path = by_digest
                .get(digest)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, digest.to_owned()))?;
            std::fs::read(path)
        })
        .expect("a sandboxed dry-run compile succeeds");
        let mocks = runtara_wit::dry_run::MOCKS.as_bytes();
        assert!(
            wasm.windows(mocks.len()).any(|window| window == mocks),
            "the dry-run build imports the mocks"
        );
        // The crypto agent's own code is not in it: its copy of the mock is.
        let marker = runtara_wit::dry_run::MOCK_AGENT_ID_MAGIC;
        let at = wasm
            .windows(marker.len())
            .position(|window| window == marker)
            .expect("the mock agent's placeholder");
        assert_eq!(
            runtara_wit::dry_run::placeholder_agent_id(
                &wasm[at..at + runtara_wit::dry_run::MOCK_AGENT_ID_PLACEHOLDER]
            ),
            Some("crypto")
        );
    }
}
