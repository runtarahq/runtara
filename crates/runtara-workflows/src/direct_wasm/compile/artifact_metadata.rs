// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct workflow artifact metadata and component dependency sidecars.
//!
//! The composed workflow links independently-built shared + per-agent components,
//! so the artifact carries a verifiable manifest of exactly which component bytes
//! it was built against. These serde structs capture identity, the schema/ABI/
//! manifest/template versions (which drive cache invalidation), source/manifest
//! checksums, and the dependency lists; `resolve_*_component_dependencies` locate
//! each dependency under the components dir, hash it, and cross-check against its
//! `.meta.json`, hard-erroring on any mismatch — catching a drifted or stale
//! pre-staged component at compile time instead of as a mysterious runtime link
//! failure.

use std::path::{Path, PathBuf};

use super::super::child_workflows::DirectChildWorkflowDependencyMetadata;
use super::super::component::{DirectAgentComponentRequirement, DirectSharedComponentRequirement};
use super::super::error::DirectCompileError;
use super::sha256_hex;

/// Metadata sidecar for direct workflow artifacts.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectArtifactMetadata {
    /// Metadata schema version.
    pub schema_version: u32,
    /// Stable artifact kind.
    pub artifact_kind: String,
    /// Workflow id used for compilation.
    pub workflow_id: String,
    /// Workflow version used for compilation.
    pub workflow_version: u32,
    /// Optional checksum of the original workflow DSL source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_checksum: Option<String>,
    /// Direct artifact ABI version.
    pub direct_abi_version: u32,
    /// Top-level execution export ABI (`invoke` or `agent`). Image
    /// registration records this for operator inventory, but execution always
    /// verifies the actual export.
    pub entry_abi: String,
    /// Where the run may suspend.
    #[serde(default)]
    pub workflow_agent_safety: WorkflowAgentSafetyReport,
    /// Major version of the workflow compiler/template.
    pub template_major_version: String,
    /// SHA-256 checksum of the compiler's description of the workflow
    /// (`description.json`).
    pub description_checksum: String,
    /// The workflow's logic component.
    pub workflow_logic_wasm: DirectArtifactFileMetadata,
    /// Final statically composed `workflow.wasm`, when composition has run.
    pub composed_wasm: Option<DirectArtifactFileMetadata>,
    /// Linear memory the composed workflow allocates when it is instantiated,
    /// in bytes: the floor of its memory setting. Absent until composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_floor_bytes: Option<u64>,
    /// Shared components required for static composition.
    pub shared_components: Vec<DirectComponentDependencyMetadata>,
    /// Agent components required for static composition.
    pub agent_components: Vec<DirectComponentDependencyMetadata>,
    /// The child workflows compiled into the module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_workflows: Vec<DirectChildWorkflowDependencyMetadata>,
}

/// Where a workflow's run may suspend. Nothing keeps a workflow from being
/// published as an agent: one is always called as a child run.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgentSafetyReport {
    /// Whether the run may suspend.
    pub may_suspend_or_sleep: bool,
    /// Always empty: kept for the readers of an artifact's metadata.
    pub violations: Vec<WorkflowAgentSafetyViolation>,
    /// Every step at which the run may suspend: what is behind
    /// `may_suspend_or_sleep`.
    #[serde(default)]
    pub parking_sites: Vec<WorkflowAgentSafetyViolation>,
}

/// One step at which a run may suspend.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgentSafetyViolation {
    /// The step's path, rooted at `root`.
    pub path: String,
    /// The step's id.
    pub step_id: String,
    /// The step's kind.
    pub step_type: String,
    /// Short stable classification key.
    pub feature: String,
    /// Why the run may suspend there.
    pub reason: String,
}

/// File identity captured in direct artifact metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectArtifactFileMetadata {
    /// Artifact filename relative to the direct build directory or bundle dir.
    pub filename: String,
    /// SHA-256 checksum of the artifact bytes.
    pub sha256: String,
    /// Artifact size in bytes.
    pub size_bytes: u64,
}

/// One stdlib/runtime/agent component dependency recorded in artifact metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectComponentDependencyMetadata {
    /// `shared` for stdlib/runtime, `agent` for agent components.
    pub kind: String,
    /// Agent id for agent dependencies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// WAC package name used for static composition.
    pub package: String,
    /// Versioned WIT package name imported by the workflow logic.
    pub package_with_version: String,
    /// Expected component bundle filename.
    pub wasm_filename: String,
    /// Resolved Wasm file identity, once known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasm: Option<DirectArtifactFileMetadata>,
    /// Expected metadata bundle filename.
    pub meta_filename: String,
    /// Resolved metadata sidecar identity and version fields, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<DirectComponentSidecarMetadata>,
}

/// Selected metadata from a component bundle `.meta.json` sidecar.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectComponentSidecarMetadata {
    /// Sidecar file identity.
    pub file: DirectArtifactFileMetadata,
    /// Sidecar schema version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u64>,
    /// Sidecar kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Package declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// WIT version declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wit_version: Option<String>,
    /// Crate/package name declared in the sidecar.
    #[serde(rename = "crate", skip_serializing_if = "Option::is_none")]
    pub crate_name: Option<String>,
    /// Crate version declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crate_version: Option<String>,
    /// Wasm filename declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasm: Option<String>,
    /// Wasm SHA-256 declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_sha256: Option<String>,
    /// Wasm size declared in the sidecar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_size_bytes: Option<u64>,
}

pub(super) struct ResolvedComponentDependency {
    pub(super) package: String,
    pub(super) wasm_path: PathBuf,
    pub(super) metadata: DirectComponentDependencyMetadata,
}

pub(super) fn resolve_shared_component_dependencies(
    components_dir: &Path,
    components: &[DirectSharedComponentRequirement],
) -> Result<Vec<ResolvedComponentDependency>, DirectCompileError> {
    components
        .iter()
        .map(|component| {
            let wasm_path = components_dir.join(component.bundle_wasm_filename);
            if !crate::compile_fs::exists(&wasm_path) {
                return Err(DirectCompileError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "direct shared component `{}` missing at {}",
                        component.package,
                        wasm_path.display()
                    ),
                )));
            }
            resolve_component_dependency(
                components_dir,
                "shared",
                None,
                component.package,
                component.package_with_version,
                component.bundle_wasm_filename,
                component.bundle_meta_filename,
            )
        })
        .collect()
}

/// Resolve every agent component a workflow composes from `components_dir`,
/// validating that each `.wasm` is a real component whose root imports stay
/// within `wasi:*` and `runtara:agent/types@*`.
pub(super) fn resolve_agent_component_dependencies(
    components_dir: &Path,
    components: &[DirectAgentComponentRequirement],
) -> Result<Vec<ResolvedComponentDependency>, DirectCompileError> {
    components
        .iter()
        .map(|component| {
            let wasm_path = components_dir.join(&component.bundle_wasm_filename);
            if !crate::compile_fs::exists(&wasm_path) {
                return Err(DirectCompileError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "direct agent component `{}` missing — searched {}",
                        component.agent_id,
                        wasm_path.display()
                    ),
                )));
            }
            let resolved = resolve_component_dependency(
                components_dir,
                "agent",
                Some(component.agent_id.as_str()),
                &component.package,
                &component.package_with_version,
                &component.bundle_wasm_filename,
                &component.bundle_meta_filename,
            )?;
            let wasm_bytes = crate::compile_fs::read(&resolved.wasm_path)?;
            check_agent_component_imports(&component.agent_id, &wasm_bytes)?;
            Ok(resolved)
        })
        .collect()
}

/// The types-only agent vocabulary every agent imports; any version.
const AGENT_TYPES_INTERFACE_PREFIX: &str = "runtara:agent/types@";

fn agent_import_allowed(import: &str) -> bool {
    import.starts_with("wasi:") || import.starts_with(AGENT_TYPES_INTERFACE_PREFIX)
}

/// Reject an agent component whose root imports reach past `wasi:*` and
/// `runtara:agent/types@*`. Only root imports count: nested components are
/// already linked, and composition lifts anything they leave unresolved to the
/// root.
pub fn check_agent_component_imports(
    agent_id: &str,
    wasm: &[u8],
) -> Result<(), DirectCompileError> {
    let imports = component_root_imports(wasm).map_err(|error| {
        DirectCompileError::Component(format!("agent component `{agent_id}`: {error}"))
    })?;
    for import in imports {
        if !agent_import_allowed(&import) {
            return Err(DirectCompileError::Component(format!(
                "agent component `{agent_id}` imports `{import}`, which agents may not import"
            )));
        }
    }
    Ok(())
}

/// Every import name at the component's ROOT, in section order. Imports of
/// nested (already-linked) components and modules are skipped.
///
/// The bytes must be a component: a core module's imports sit in a core
/// import section this scan does not read, so accepting one would report no
/// imports at all and wave any import through the allowlist.
fn component_root_imports(wasm: &[u8]) -> Result<Vec<String>, DirectCompileError> {
    let parse_error = |err: wasmparser::BinaryReaderError| {
        DirectCompileError::Component(format!("failed to parse agent component: {err}"))
    };
    let mut imports = Vec::new();
    let mut depth = 0usize;
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        match payload.map_err(parse_error)? {
            wasmparser::Payload::Version { encoding, .. }
                if depth == 0 && encoding != wasmparser::Encoding::Component =>
            {
                return Err(DirectCompileError::Component(
                    "agent wasm is a core module, not a component; only components compose"
                        .to_string(),
                ));
            }
            wasmparser::Payload::ModuleSection { .. }
            | wasmparser::Payload::ComponentSection { .. } => depth += 1,
            wasmparser::Payload::End(_) => depth = depth.saturating_sub(1),
            wasmparser::Payload::ComponentImportSection(reader) if depth == 0 => {
                for import in reader {
                    imports.push(import.map_err(parse_error)?.name.0.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(imports)
}

fn resolve_component_dependency(
    components_dir: &Path,
    kind: &str,
    agent_id: Option<&str>,
    package: &str,
    package_with_version: &str,
    wasm_filename: &str,
    meta_filename: &str,
) -> Result<ResolvedComponentDependency, DirectCompileError> {
    let wasm_path = components_dir.join(wasm_filename);
    let wasm_bytes = crate::compile_fs::read(&wasm_path)?;
    let wasm = DirectArtifactFileMetadata {
        filename: wasm_filename.to_string(),
        sha256: sha256_hex(&wasm_bytes),
        size_bytes: wasm_bytes.len() as u64,
    };
    let meta = read_component_sidecar_metadata(
        &components_dir.join(meta_filename),
        meta_filename,
        wasm_filename,
        &wasm,
    )?;

    Ok(ResolvedComponentDependency {
        package: package.to_string(),
        wasm_path,
        metadata: DirectComponentDependencyMetadata {
            kind: kind.to_string(),
            agent_id: agent_id.map(str::to_string),
            package: package.to_string(),
            package_with_version: package_with_version.to_string(),
            wasm_filename: wasm_filename.to_string(),
            wasm: Some(wasm),
            meta_filename: meta_filename.to_string(),
            meta,
        },
    })
}

fn read_component_sidecar_metadata(
    path: &Path,
    filename: &str,
    expected_wasm_filename: &str,
    actual_wasm: &DirectArtifactFileMetadata,
) -> Result<Option<DirectComponentSidecarMetadata>, DirectCompileError> {
    if !crate::compile_fs::exists(path) {
        return Ok(None);
    }

    let bytes = crate::compile_fs::read(path)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let declared_wasm = json_string_field(&value, "wasm");
    if declared_wasm
        .as_deref()
        .is_some_and(|wasm| wasm != expected_wasm_filename)
    {
        return Err(DirectCompileError::Component(format!(
            "direct component metadata `{}` declares wasm `{}` but expected `{}`",
            path.display(),
            declared_wasm.unwrap_or_default(),
            expected_wasm_filename
        )));
    }

    let declared_sha256 = json_string_field(&value, "sha256");
    if declared_sha256
        .as_deref()
        .is_some_and(|sha256| sha256 != actual_wasm.sha256)
    {
        return Err(DirectCompileError::Component(format!(
            "direct component metadata `{}` declares sha256 `{}` but actual `{}`",
            path.display(),
            declared_sha256.unwrap_or_default(),
            actual_wasm.sha256
        )));
    }

    let declared_size_bytes = json_u64_field(&value, "sizeBytes");
    if declared_size_bytes.is_some_and(|size| size != actual_wasm.size_bytes) {
        return Err(DirectCompileError::Component(format!(
            "direct component metadata `{}` declares sizeBytes `{}` but actual `{}`",
            path.display(),
            declared_size_bytes.unwrap_or_default(),
            actual_wasm.size_bytes
        )));
    }

    Ok(Some(DirectComponentSidecarMetadata {
        file: DirectArtifactFileMetadata {
            filename: filename.to_string(),
            sha256: sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
        },
        schema_version: json_u64_field(&value, "schemaVersion"),
        kind: json_string_field(&value, "kind"),
        package: json_string_field(&value, "package"),
        wit_version: json_string_field(&value, "witVersion"),
        crate_name: json_string_field(&value, "crate"),
        crate_version: json_string_field(&value, "crateVersion"),
        wasm: declared_wasm,
        declared_sha256,
        declared_size_bytes,
    }))
}

fn json_string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn json_u64_field(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(serde_json::Value::as_u64)
}

pub(super) fn write_artifact_metadata(
    path: &Path,
    metadata: &DirectArtifactMetadata,
) -> Result<(), DirectCompileError> {
    crate::compile_fs::write(path, serde_json::to_vec_pretty(metadata)?)?;
    Ok(())
}

/// Linear memory a component allocates when it is instantiated, in bytes: the
/// initial size of every memory of every core instance it creates, through
/// nested components too. A module or component instantiated twice (a parallel
/// Split's pooled agents) counts twice; imported memories are not counted.
pub(crate) fn initial_memory_bytes(wasm: &[u8]) -> Result<u64, DirectCompileError> {
    use wasmparser::{
        ComponentAlias, ComponentExternalKind, ComponentInstance, ComponentOuterAliasKind,
        ComponentTypeRef, Encoding, Instance, Payload,
    };

    /// A module or component being read. `modules` and `components` hold
    /// what instantiating each index allocates; `bytes` is what instantiating
    /// this one allocates.
    #[derive(Default)]
    struct Frame {
        component: bool,
        modules: Vec<u64>,
        components: Vec<u64>,
        bytes: u64,
    }
    fn at(space: &[u64], index: u32) -> u64 {
        space.get(index as usize).copied().unwrap_or(0)
    }
    let read = |error: wasmparser::BinaryReaderError| {
        DirectCompileError::Component(format!("failed to read composed workflow: {error}"))
    };

    let mut stack: Vec<Frame> = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        match payload.map_err(read)? {
            Payload::Version { encoding, .. } => stack.push(Frame {
                component: encoding == Encoding::Component,
                ..Frame::default()
            }),
            Payload::End(_) => {
                let done = stack.pop().unwrap_or_default();
                let Some(parent) = stack.last_mut() else {
                    return Ok(done.bytes);
                };
                if done.component {
                    parent.components.push(done.bytes);
                } else {
                    parent.modules.push(done.bytes);
                }
            }
            Payload::MemorySection(memories) => {
                let frame = stack.last_mut().expect("inside a module");
                for memory in memories {
                    let memory = memory.map_err(read)?;
                    let page = 1u64 << memory.page_size_log2.unwrap_or(16);
                    frame.bytes = frame
                        .bytes
                        .saturating_add(memory.initial.saturating_mul(page));
                }
            }
            Payload::InstanceSection(instances) => {
                let frame = stack.last_mut().expect("inside a component");
                for instance in instances {
                    if let Instance::Instantiate { module_index, .. } = instance.map_err(read)? {
                        frame.bytes = frame.bytes.saturating_add(at(&frame.modules, module_index));
                    }
                }
            }
            Payload::ComponentInstanceSection(instances) => {
                let frame = stack.last_mut().expect("inside a component");
                for instance in instances {
                    if let ComponentInstance::Instantiate {
                        component_index, ..
                    } = instance.map_err(read)?
                    {
                        frame.bytes = frame
                            .bytes
                            .saturating_add(at(&frame.components, component_index));
                    }
                }
            }
            Payload::ComponentAliasSection(aliases) => {
                for alias in aliases {
                    let (kind, value) = match alias.map_err(read)? {
                        ComponentAlias::Outer { kind, count, index } => {
                            let outer = stack
                                .len()
                                .checked_sub(1 + count as usize)
                                .map(|depth| &stack[depth]);
                            match kind {
                                ComponentOuterAliasKind::CoreModule => {
                                    (Some(false), outer.map_or(0, |f| at(&f.modules, index)))
                                }
                                ComponentOuterAliasKind::Component => {
                                    (Some(true), outer.map_or(0, |f| at(&f.components, index)))
                                }
                                _ => (None, 0),
                            }
                        }
                        ComponentAlias::InstanceExport { kind, .. } => match kind {
                            ComponentExternalKind::Module => (Some(false), 0),
                            ComponentExternalKind::Component => (Some(true), 0),
                            _ => (None, 0),
                        },
                        ComponentAlias::CoreInstanceExport { .. } => (None, 0),
                    };
                    let frame = stack.last_mut().expect("inside a component");
                    match kind {
                        Some(false) => frame.modules.push(value),
                        Some(true) => frame.components.push(value),
                        None => {}
                    }
                }
            }
            Payload::ComponentImportSection(imports) => {
                let frame = stack.last_mut().expect("inside a component");
                for import in imports {
                    match import.map_err(read)?.ty {
                        ComponentTypeRef::Module(_) => frame.modules.push(0),
                        ComponentTypeRef::Component(_) => frame.components.push(0),
                        _ => {}
                    }
                }
            }
            Payload::ComponentExportSection(exports) => {
                let frame = stack.last_mut().expect("inside a component");
                for export in exports {
                    let export = export.map_err(read)?;
                    match export.kind {
                        ComponentExternalKind::Module => {
                            frame.modules.push(at(&frame.modules, export.index))
                        }
                        ComponentExternalKind::Component => {
                            frame.components.push(at(&frame.components, export.index))
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(stack.pop().map_or(0, |frame| frame.bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn initial_memory_counts_every_instantiation() {
        let wasm = wat::parse_str(
            r#"(component
                (core module $a (memory (export "memory") 2) (memory 1))
                (core module $b (import "a" "m" (memory 5)))
                (core instance $i1 (instantiate $a))
                (core instance $i2 (instantiate $a))
                (core instance (instantiate $b (with "a" (instance (export "m" (memory $i1 "memory"))))))
            )"#,
        )
        .expect("wat parses");
        // $a has 2 + 1 = 3 pages and is instantiated twice; $b imports memory
        // rather than defining any of its own.
        assert_eq!(initial_memory_bytes(&wasm).unwrap(), 6 * 65_536);
    }

    #[test]
    fn component_root_imports_ignores_nested_components_and_scans_later_root_sections() {
        let root = wat::parse_str(
            r#"(component
                (component $nested (import "runtara:workflow/runtime@1.0.0" (instance)))
                (import "wasi:http/outgoing-handler@0.3.0" (instance))
            )"#,
        )
        .expect("wat parses");
        let imports = component_root_imports(&root).unwrap();
        assert_eq!(imports, vec!["wasi:http/outgoing-handler@0.3.0"]);
        assert!(component_root_imports(b"invalid wasm").is_err());
    }

    fn component_requirement() -> DirectAgentComponentRequirement {
        DirectAgentComponentRequirement {
            agent_id: "published-flow".to_string(),
            package: "runtara:agent-published-flow".to_string(),
            package_with_version: "runtara:agent-published-flow@0.1.0".to_string(),
            bundle_wasm_filename: "runtara_agent_published_flow.wasm".to_string(),
            bundle_meta_filename: "runtara_agent_published_flow.meta.json".to_string(),
            cas_wasm_filename: "published-flow.wasm".to_string(),
        }
    }

    fn component_importing(imports: &[&str]) -> Vec<u8> {
        let body: String = imports
            .iter()
            .map(|name| format!("(import \"{name}\" (instance))"))
            .collect();
        wat::parse_str(format!("(component {body})")).expect("fixture component parses")
    }

    fn resolve_fixture_agent(imports: &[&str]) -> Result<(), DirectCompileError> {
        let dir = tempfile::tempdir().expect("tempdir");
        let component = component_requirement();
        fs::write(
            dir.path().join(&component.bundle_wasm_filename),
            component_importing(imports),
        )
        .expect("write component");
        resolve_agent_component_dependencies(dir.path(), &[component]).map(|_| ())
    }

    #[test]
    fn an_agent_importing_an_unlisted_interface_is_rejected() {
        for forbidden in [
            "runtara:workflow/runtime@1.0.0",
            "runtara:workflow/operation@1.0.0",
            "runtara:control/api@1.0.0",
            "runtara:trusted-artifacts/s3-storage@0.1.0",
            "runtara:host/timers@9.9.9",
            "plain-function-import",
            "runtara:agent/capabilities@1.0.0",
            "runtara:agent/types",
            "runtara:agent/typesx@0.4.0",
            "runtara:agent/continuation@1.0.0",
            "runtara:control/types@1.0.0",
            "runtara:trusted/executor@1.0.0",
        ] {
            let error = resolve_fixture_agent(&[
                "wasi:cli/environment@0.2.6",
                "runtara:agent/types@1.0.0",
                forbidden,
            ])
            .expect_err("an unlisted import must not compose");
            let message = error.to_string();
            assert!(
                message.contains("published-flow") && message.contains(forbidden),
                "the error names the agent and the import: {message}"
            );
        }
    }

    #[test]
    fn a_core_module_agent_is_refused_whatever_it_imports() {
        let core_module =
            wat::parse_str(r#"(module (import "runtara:control/api@1.0.0" "stop" (func)))"#)
                .expect("fixture module parses");
        let error = check_agent_component_imports("published-flow", &core_module)
            .expect_err("a core module is not an agent component");
        assert!(
            error.to_string().contains("published-flow")
                && error.to_string().contains("core module"),
            "{error}"
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let component = component_requirement();
        fs::write(
            dir.path().join(&component.bundle_wasm_filename),
            &core_module,
        )
        .expect("write core module");
        let error = resolve_agent_component_dependencies(dir.path(), &[component])
            .map(|_| ())
            .expect_err("composition refuses a core module agent");
        assert!(error.to_string().contains("core module"), "{error}");
    }

    #[test]
    fn an_agent_importing_only_listed_interfaces_composes() {
        resolve_fixture_agent(&[
            "wasi:cli/environment@0.2.6",
            "wasi:io/streams@0.2.6",
            "runtara:agent/types@1.0.0",
        ])
        .expect("wasi and the agent types compose");
    }
}
