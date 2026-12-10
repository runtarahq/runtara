// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compile Runtara Lisp workflows against hierarchical `<ns>/<id>.wasm` + `.meta.json`
//! agent directories into self-contained composed `workflow.wasm` components.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use runtara_dsl::agent_meta::{AgentCatalog, AgentInfo, canonical_agent_id};
use sha2::{Digest, Sha256};

use crate::compile::{NativeCompilationResult, WorkflowCompilerMode};
use crate::direct_wasm::default_lisp_variables;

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
    /// Directory containing the shared components (`runtara_lisp_component.wasm`,
    /// `runtara_api_component.wasm`, `runtara_workflow_api_run.wasm`, and the
    /// `.meta.json` sidecars).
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
    compile_as_component(source, child_lisp_sources, &discovered, options)
}

fn stage_shared_runtime(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    for base in ["runtara_api_component", "runtara_workflow_api_run"] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_agent(dir: &Path, filename_stem: &str, meta_id: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(format!("{filename_stem}.wasm")), b"\0asm").unwrap();
        let meta = json!({
            "id": meta_id,
            "name": meta_id,
            "description": "test agent",
            "hasSideEffects": false,
            "supportsConnections": false,
            "integrationIds": [],
            "capabilities": [],
        });
        fs::write(
            dir.join(format!("{filename_stem}.meta.json")),
            meta.to_string(),
        )
        .unwrap();
    }

    #[test]
    fn discover_lisp_agents_handles_hierarchical_namespaces_overrides_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        write_agent(&dir_a.join("common"), "testkit", "testkit");
        write_agent(&dir_a.join("premium"), "runtara_agent_crypto", "crypto");
        // Shared runtime modules are ignored even without sidecars.
        fs::write(dir_a.join("runtara_lisp_component.wasm"), b"\0asm").unwrap();
        fs::write(dir_a.join("runtara_api_component.wasm"), b"\0asm").unwrap();
        // Later dir overrides earlier dir on the same namespace.
        write_agent(&dir_b.join("common"), "testkit", "common.testkit");
        write_agent(&dir_b, "text", "text");

        let found = discover_lisp_agents(&[dir_a.clone(), dir_b.clone()]).unwrap();
        let by_ns: HashMap<_, _> = found
            .into_iter()
            .map(|a| (a.namespace.clone(), a))
            .collect();
        assert_eq!(by_ns.len(), 3);
        assert_eq!(by_ns["common.testkit"].component_id, "testkit");
        assert!(by_ns["common.testkit"].wasm_path.starts_with(&dir_b));
        assert_eq!(by_ns["premium.crypto"].component_id, "crypto");
        assert_eq!(by_ns["text"].component_id, "text");

        // Missing sidecar fails loudly.
        let bad = tmp.path().join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("orphan.wasm"), b"\0asm").unwrap();
        let err = discover_lisp_agents(&[bad]).unwrap_err();
        assert!(err.contains("missing sidecar metadata"), "{err}");

        // Duplicate namespace inside one root fails loudly.
        let dup = tmp.path().join("dup");
        write_agent(&dup, "testkit", "testkit");
        write_agent(&dup, "runtara_agent_testkit", "testkit");
        let err = discover_lisp_agents(&[dup]).unwrap_err();
        assert!(err.contains("duplicate agent namespace"), "{err}");
    }
}
