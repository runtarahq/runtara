// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compile Runtara Lisp workflows against hierarchical `<ns>/<id>.wasm` + `.meta.json`
//! agent directories into self-contained composed `workflow.wasm` components.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtara_dsl::agent_meta::{AgentCatalog, AgentInfo, canonical_agent_id};
use sha2::{Digest, Sha256};

use crate::compile::{ChildDependency, NativeCompilationResult, WorkflowCompilerMode};
use crate::direct_wasm::{
    DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME, DirectLispCompilationInput, DirectStdlibMode,
    WorkflowRole, compile_direct_lisp_workflow, compose_direct_workflow_with_extra_dirs,
    default_lisp_variables, resolve_lisp_child_workflows, trusted_artifact_pins,
};

/// One discovered agent component under a hierarchical agents directory.
#[derive(Debug, Clone)]
pub struct DiscoveredLispAgent {
    /// Dot-separated Lisp namespace (e.g. `common.utils`, `premium.shopify`, `my-agent`).
    pub namespace: String,
    /// Underlying canonical component ID matching the WIT export (e.g. `utils`, `shopify`).
    pub component_id: String,
    /// Path to the `.wasm` binary.
    pub wasm_path: PathBuf,
    /// Path to the sibling `.meta.json` file.
    pub meta_path: PathBuf,
    /// Parsed agent metadata with `id` normalized to `component_id`.
    pub component_info: AgentInfo,
    /// Parsed agent metadata with `id` normalized to `namespace`.
    pub namespace_info: AgentInfo,
}

/// Options for compiling a Runtara Lisp workflow into a composed `workflow.wasm`.
#[derive(Debug, Clone)]
pub struct LispCompileOptions {
    /// Directory where build artifacts and the composed `workflow.wasm` are written.
    pub output_dir: PathBuf,
    /// Directory containing shared runtime components (`runtara_workflow_stdlib.wasm`,
    /// `runtara_api_component.wasm`, and their `.meta.json` sidecars).
    pub runtime_components_dir: PathBuf,
    /// One or more hierarchical agent directories (`<id>.wasm` or `<ns>/<id>.wasm` + `.meta.json`).
    pub agents_dirs: Vec<PathBuf>,
    /// Workflow identifier used in artifact metadata.
    pub workflow_id: String,
    /// Tenant identifier used in build layout.
    pub tenant_id: String,
    /// Workflow version number.
    pub version: u32,
    /// Enable debug step-event tracking.
    pub track_events: bool,
    /// Stdlib linking mode (`Fused` for self-contained artifacts, `Linked` for host-linked stdlib).
    pub stdlib: Option<DirectStdlibMode>,
}

/// Discover all `<id>.wasm` + `<id>.meta.json` and `<ns>/<id>.wasm` + `<ns>/<id>.meta.json`
/// pairs recursively across `dirs` (later dirs override earlier dirs on the same namespace).
pub fn discover_lisp_agents(dirs: &[PathBuf]) -> Result<Vec<DiscoveredLispAgent>, String> {
    let mut by_ns: BTreeMap<String, DiscoveredLispAgent> = BTreeMap::new();
    for dir in dirs {
        let mut seen = HashSet::new();
        walk_agents_dir(dir, dir, &mut seen, &mut by_ns)?;
    }
    Ok(by_ns.into_values().collect())
}

fn walk_agents_dir(
    root: &Path,
    cur: &Path,
    seen: &mut HashSet<String>,
    out: &mut BTreeMap<String, DiscoveredLispAgent>,
) -> Result<(), String> {
    let entries =
        fs::read_dir(cur).map_err(|e| format!("failed to read {}: {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error in {}: {e}", cur.display()))?;
        let path = entry.path();
        if path.is_dir() {
            walk_agents_dir(root, &path, seen, out)?;
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("wasm") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.starts_with("runtara_workflow_")
            || stem.starts_with("runtara_api_")
            || stem.starts_with("runtara_lisp_")
        {
            continue;
        }
        let leaf_raw = stem.strip_prefix("runtara_agent_").unwrap_or(stem);
        let component_id = canonical_agent_id(leaf_raw);

        let rel = path.strip_prefix(root).unwrap_or(&path);
        let mut segs: Vec<String> = rel
            .parent()
            .into_iter()
            .flat_map(|p| p.components())
            .filter_map(|c| match c {
                std::path::Component::Normal(os) => os.to_str().map(canonical_agent_id),
                _ => None,
            })
            .collect();
        segs.push(component_id.clone());
        let namespace = segs.join(".");

        if !seen.insert(namespace.clone()) {
            return Err(format!(
                "duplicate agent namespace `{namespace}` inside {}",
                root.display()
            ));
        }

        let meta_path = path.with_extension("meta.json");
        let meta_bytes = fs::read(&meta_path).map_err(|e| {
            format!(
                "agent `{namespace}`: missing sidecar metadata at {}: {e}",
                meta_path.display()
            )
        })?;
        let raw_info: AgentInfo = serde_json::from_slice(&meta_bytes).map_err(|e| {
            format!(
                "agent `{namespace}`: invalid metadata at {}: {e}",
                meta_path.display()
            )
        })?;
        let meta_canonical = canonical_agent_id(&raw_info.id);
        if meta_canonical != component_id && meta_canonical != namespace {
            return Err(format!(
                "agent `{namespace}`: meta.id `{}` does not match `{component_id}` or `{namespace}`",
                raw_info.id
            ));
        }

        let mut component_info = raw_info.clone();
        component_info.id = component_id.clone();
        let mut namespace_info = raw_info;
        namespace_info.id = namespace.clone();

        out.insert(
            namespace.clone(),
            DiscoveredLispAgent {
                namespace,
                component_id,
                wasm_path: path,
                meta_path,
                component_info,
                namespace_info,
            },
        );
    }
    Ok(())
}

/// Parse, validate, lower, and compile a Runtara Lisp workflow (plus optional embedded
/// child `.rt` workflows) into a composed `workflow.wasm` artifact.
pub fn compile_lisp_workflow(
    source: &str,
    child_lisp_sources: &HashMap<String, String>,
    options: LispCompileOptions,
) -> Result<NativeCompilationResult, String> {
    let discovered = discover_lisp_agents(&options.agents_dirs)?;
    if crate::lisp_module::LispLowering::current() == crate::lisp_module::LispLowering::Module {
        return compile_as_component(source, child_lisp_sources, &discovered, options);
    }

    let lisp_catalog = AgentCatalog::from_agents(
        discovered
            .iter()
            .map(|a| a.namespace_info.clone())
            .collect(),
    );
    let compiler_catalog = Arc::new(AgentCatalog::from_agents(
        discovered
            .iter()
            .map(|a| a.component_info.clone())
            .collect(),
    ));
    let agent_id_map: HashMap<String, String> = discovered
        .iter()
        .map(|a| (a.namespace.clone(), a.component_id.clone()))
        .collect();

    // Parse and check the root workflow.
    let root_wf = runtara_lisp::parse_workflow(source).map_err(|d| format!("parse error: {d}"))?;
    let root_errors = crate::lisp_check::lisp_workflow_errors(&root_wf, &lisp_catalog);
    if !root_errors.is_empty() {
        return Err(format!(
            "workflow validation failed:\n{}",
            root_errors.join("\n")
        ));
    }

    // Parse and check any provided child `.rt` workflows.
    let mut provided_children = HashMap::new();
    for (child_id, child_src) in child_lisp_sources {
        let cwf = runtara_lisp::parse_workflow(child_src)
            .map_err(|d| format!("child workflow `{child_id}` parse error: {d}"))?;
        let cerrors = crate::lisp_check::lisp_workflow_errors(&cwf, &lisp_catalog);
        if !cerrors.is_empty() {
            return Err(format!(
                "child workflow `{child_id}` validation failed:\n{}",
                cerrors.join("\n")
            ));
        }
        provided_children.insert(child_id.clone(), cwf);
    }

    let child_workflows = resolve_lisp_child_workflows(&root_wf, &provided_children)?;

    // Stage shared runtime components + discovered hierarchical agents using the
    // `runtara_agent_<snake>.wasm` naming expected by `direct_wasm` composition.
    let stage_dir = options.output_dir.join("_lisp_component_stage");
    fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("failed to create stage dir {}: {e}", stage_dir.display()))?;

    stage_shared_runtime(&options.runtime_components_dir, &stage_dir)?;
    for agent in &discovered {
        let snake = agent.component_id.replace('-', "_");
        let staged_wasm = stage_dir.join(format!("runtara_agent_{snake}.wasm"));
        let staged_meta = stage_dir.join(format!("runtara_agent_{snake}.meta.json"));
        stage_file(&agent.wasm_path, &staged_wasm)?;
        stage_file(&agent.meta_path, &staged_meta)?;
    }

    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    let checksum = format!("{:x}", hasher.finalize());

    let default_variables = default_lisp_variables(&root_wf);
    let stdlib_mode = options.stdlib.unwrap_or_else(DirectStdlibMode::current);
    let direct_input = DirectLispCompilationInput {
        workflow_id: options.workflow_id,
        version: options.version,
        source_checksum: Some(checksum),
        workflow: root_wf,
        child_workflows,
        agent_id_map,
        output_dir: options.output_dir,
        track_events: options.track_events,
        agent_catalog: Some(compiler_catalog),
        agent_slug: None,
    };

    stdlib_mode.scope(|| {
        let mut direct_result =
            compile_direct_lisp_workflow(direct_input, WorkflowRole::Root, false)
                .map_err(|e| format!("compilation failed: {e}"))?;
        compose_direct_workflow_with_extra_dirs(&mut direct_result, &stage_dir, &[])
            .map_err(|e| format!("composition failed: {e}"))?;

        let child_dependencies = direct_result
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
        let package_size = [
            "workflow-logic.wasm",
            "manifest.json",
            "support-report.json",
            DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME,
            "wit/world.wit",
            "workflow.wac",
        ]
        .iter()
        .filter_map(|rel| fs::metadata(direct_result.build_dir.join(rel)).ok())
        .map(|m| m.len() as usize)
        .sum();
        let wasm_bytes = fs::read(&direct_result.wasm_path)
            .map_err(|e| format!("failed to read composed wasm: {e}"))?;
        let trusted_pins = trusted_artifact_pins(&wasm_bytes)
            .map_err(|e| format!("failed to inspect trusted pins: {e}"))?
            .into_iter()
            .collect();

        Ok(NativeCompilationResult {
            binary_path: direct_result.wasm_path,
            binary_size: direct_result.wasm_size,
            binary_checksum: direct_result.wasm_checksum,
            build_dir: direct_result.build_dir,
            package_size,
            child_dependencies,
            default_variables,
            compiler_mode: WorkflowCompilerMode::DirectWasm,
            trusted_pins,
        })
    })
}

fn stage_shared_runtime(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    for base in [
        "runtara_workflow_stdlib",
        "runtara_api_component",
        "runtara_workflow_api_run",
    ] {
        for ext in ["wasm", "meta.json"] {
            let src = src_dir.join(format!("{base}.{ext}"));
            if src.exists() {
                let dst = dst_dir.join(format!("{base}.{ext}"));
                stage_file(&src, &dst)?;
            }
        }
    }
    Ok(())
}

fn stage_file(src: &Path, dst: &Path) -> Result<(), String> {
    if dst.exists() || dst.symlink_metadata().is_ok() {
        let _ = fs::remove_file(dst);
    }
    #[cfg(unix)]
    {
        if std::os::unix::fs::symlink(src, dst).is_ok() {
            return Ok(());
        }
    }
    fs::copy(src, dst).map(|_| ()).map_err(|e| {
        format!(
            "failed to stage {} -> {}: {e}",
            src.display(),
            dst.display()
        )
    })
}

/// Compile a workflow with the Runtara Lisp compiler into a component of the
/// workflow's world (`crate::lisp_component`), composed as any workflow is and
/// written as the build directory's `workflow.wasm`. What that route cannot
/// compile yet is refused.
fn compile_as_component(
    source: &str,
    child_lisp_sources: &HashMap<String, String>,
    discovered: &[DiscoveredLispAgent],
    options: LispCompileOptions,
) -> Result<NativeCompilationResult, String> {
    use crate::lisp_component::{RUNTIME_MODULE_FILE, compile_lisp_component_module};

    let catalog = AgentCatalog::from_agents(
        discovered
            .iter()
            .map(|a| a.namespace_info.clone())
            .collect(),
    );
    // Checked as a workflow compiled the way in use is.
    let root = runtara_lisp::parse_workflow(source).map_err(|d| format!("parse error: {d}"))?;
    let errors = crate::lisp_check::lisp_workflow_errors(&root, &catalog);
    if !errors.is_empty() {
        return Err(format!(
            "workflow validation failed:\n{}",
            errors.join("\n")
        ));
    }
    for (child_id, child_source) in child_lisp_sources {
        let child = runtara_lisp::parse_workflow(child_source)
            .map_err(|d| format!("child workflow `{child_id}` parse error: {d}"))?;
        let errors = crate::lisp_check::lisp_workflow_errors(&child, &catalog);
        if !errors.is_empty() {
            return Err(format!(
                "child workflow `{child_id}` validation failed:\n{}",
                errors.join("\n")
            ));
        }
    }

    let runtime_module = read_runtime_module(&options, RUNTIME_MODULE_FILE)?;
    let component_ids: HashMap<String, String> = discovered
        .iter()
        .map(|agent| (agent.namespace.clone(), agent.component_id.clone()))
        .collect();
    let component = compile_lisp_component_module(
        source,
        child_lisp_sources,
        &catalog,
        &component_ids,
        &runtime_module,
        crate::lisp_component::ComponentSettings {
            track_events: options.track_events,
        },
        None,
    )
    .map_err(|e| format!("compilation failed: {e}"))?;
    let build_dir = options.output_dir.join(format!(
        "{}-v{}-module",
        options.workflow_id, options.version
    ));
    // The shared components and the agents, under the names composition
    // looks them up by.
    let components_dir = if component.agents.is_empty() {
        options.runtime_components_dir.clone()
    } else {
        let stage_dir = options.output_dir.join("_lisp_component_stage");
        fs::create_dir_all(&stage_dir)
            .map_err(|e| format!("failed to create stage dir {}: {e}", stage_dir.display()))?;
        stage_shared_runtime(&options.runtime_components_dir, &stage_dir)?;
        for agent in discovered
            .iter()
            .filter(|agent| component.agents.contains(&agent.component_id))
        {
            let snake = agent.component_id.replace('-', "_");
            stage_file(
                &agent.wasm_path,
                &stage_dir.join(format!("runtara_agent_{snake}.wasm")),
            )?;
            stage_file(
                &agent.meta_path,
                &stage_dir.join(format!("runtara_agent_{snake}.meta.json")),
            )?;
        }
        stage_dir
    };
    let description = component.compiled.description.to_string();
    let composed =
        crate::direct_wasm::compose_lisp_component(crate::direct_wasm::LispComponentInput {
            core_module: &component.compiled.module,
            description: description.as_bytes(),
            workflow_id: &options.workflow_id,
            version: options.version,
            source_checksum: &format!("{:x}", Sha256::digest(source.as_bytes())),
            build_dir: &build_dir,
            components_dir: &components_dir,
            agents: &component.agents,
            workflow_agents: &component.workflow_agents,
            extra_component_dirs: &options.agents_dirs,
            mocked: &component.mocked,
            suspends_at: &component.suspends_at,
            child_workflows: &[],
        })
        .map_err(|e| format!("composition failed: {e}"))?;
    Ok(NativeCompilationResult {
        binary_path: composed.wasm_path,
        binary_size: composed.wasm_size,
        binary_checksum: composed.wasm_checksum,
        build_dir,
        package_size: composed.package_size,
        // A child is compiled into the module: nothing depends on it once
        // the module is made.
        child_dependencies: Vec::new(),
        default_variables: default_lisp_variables(&root),
        compiler_mode: WorkflowCompilerMode::DirectWasm,
        trusted_pins: composed.trusted_pins,
    })
}

fn read_runtime_module(options: &LispCompileOptions, file: &str) -> Result<Vec<u8>, String> {
    let path = options.runtime_components_dir.join(file);
    fs::read(&path).map_err(|e| {
        format!(
            "Runtara's runtime module {} is not readable ({e}): run scripts/build-agent-components.sh",
            path.display()
        )
    })
}

/// Compile a workflow with the Runtara Lisp compiler to a bare core module
/// (`crate::lisp_module`), written as the build directory's `workflow.wasm`:
/// what `WorkflowExecutor::execute_lisp_module` runs, with a host answering
/// its imports. It is how the module lowering is tested, kinds a component
/// cannot have yet included; [`compile_lisp_workflow`] under that lowering
/// makes a component.
pub fn compile_lisp_workflow_to_module(
    source: &str,
    child_lisp_sources: &HashMap<String, String>,
    options: LispCompileOptions,
) -> Result<NativeCompilationResult, String> {
    let discovered = discover_lisp_agents(&options.agents_dirs)?;
    compile_as_module(source, child_lisp_sources, &discovered, options)
}

fn compile_as_module(
    source: &str,
    child_lisp_sources: &HashMap<String, String>,
    discovered: &[DiscoveredLispAgent],
    options: LispCompileOptions,
) -> Result<NativeCompilationResult, String> {
    use crate::lisp_module::{RUNTIME_MODULE_FILE, compile_lisp_module};

    let catalog = AgentCatalog::from_agents(
        discovered
            .iter()
            .map(|a| a.namespace_info.clone())
            .collect(),
    );
    let runtime_module = read_runtime_module(&options, RUNTIME_MODULE_FILE)?;
    let compiled = compile_lisp_module(source, child_lisp_sources, &catalog, &runtime_module)
        .map_err(|e| format!("compilation failed: {e}"))?;
    let build_dir = options.output_dir.join(format!(
        "{}-v{}-module",
        options.workflow_id, options.version
    ));
    fs::create_dir_all(&build_dir)
        .map_err(|e| format!("failed to create {}: {e}", build_dir.display()))?;
    let binary_path = build_dir.join("workflow.wasm");
    fs::write(&binary_path, &compiled.module)
        .map_err(|e| format!("failed to write {}: {e}", binary_path.display()))?;
    let description_path = build_dir.join("description.json");
    fs::write(&description_path, compiled.description.to_string())
        .map_err(|e| format!("failed to write {}: {e}", description_path.display()))?;
    let default_variables = runtara_lisp::parse_workflow(source)
        .map(|workflow| {
            serde_json::Value::Object(
                workflow
                    .variables
                    .iter()
                    .map(|(name, variable)| (name.clone(), variable.value.clone()))
                    .collect(),
            )
        })
        .map_err(|d| format!("parse error: {d}"))?;
    Ok(NativeCompilationResult {
        binary_size: compiled.module.len(),
        binary_checksum: format!("{:x}", Sha256::digest(&compiled.module)),
        package_size: compiled.module.len(),
        binary_path,
        build_dir,
        // A child is compiled into the module: nothing depends on it once
        // the module is made.
        child_dependencies: Vec::new(),
        default_variables,
        compiler_mode: WorkflowCompilerMode::DirectWasm,
        trusted_pins: Vec::new(),
    })
}
