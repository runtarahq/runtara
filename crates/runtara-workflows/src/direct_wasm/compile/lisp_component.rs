// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow the Runtara Lisp compiler made, as the artifact any workflow
//! is: its core module encoded as the logic component, composed with the
//! `runtara:api` component in front of it and the run shim behind it, and
//! written with the metadata the server reads.
//!
//! The core module is one linked with `runtara-lisp-component`, whose world
//! is `runtara:lisp-logic/logic` (`runtara-wit`). What compiles it is
//! [`crate::lisp_component`].

use std::path::{Path, PathBuf};

use super::artifact_metadata::{
    initial_memory_bytes, resolve_shared_component_dependencies, write_artifact_metadata,
};
use super::{
    DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME, DIRECT_WORKFLOW_ARTIFACT_METADATA_VERSION,
    DIRECT_WORKFLOW_INVOKE_ABI_VERSION, DirectArtifactFileMetadata, DirectArtifactMetadata,
    DirectCompileError, append_component_custom_section, component_error,
    compose_workflow_component_in_process, sha256_hex, trusted_artifact_pins,
};
use crate::direct_wasm::component::{
    DirectStdlibMode, RUNTARA_API_COMPONENT_REQUIREMENT, WORKFLOW_API_ADAPTER_REQUIREMENTS,
    emit_wac_with_mocks, http_guest_wac,
};
use crate::direct_wasm::manifest::DIRECT_WORKFLOW_MANIFEST_VERSION;

/// The custom section the logic component carries the compiler's description
/// of the workflow in: its steps, effect sites and imports, as JSON.
pub const LISP_DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// What [`compose_lisp_component`] is given.
pub struct LispComponentInput<'a> {
    /// The core module the Runtara Lisp compiler linked.
    pub core_module: &'a [u8],
    /// The compiler's description of it, as JSON text.
    pub description: &'a [u8],
    /// The workflow's id, for the metadata.
    pub workflow_id: &'a str,
    /// The workflow's version, for the metadata.
    pub version: u32,
    /// The SHA-256 of the workflow's source.
    pub source_checksum: &'a str,
    /// Where the artifact's files are written.
    pub build_dir: &'a Path,
    /// Where the `runtara:api` component and the run shim are.
    pub components_dir: &'a Path,
}

/// A composed artifact.
#[derive(Debug, Clone)]
pub struct ComposedLispComponent {
    /// The runnable `workflow.wasm`.
    pub wasm_path: PathBuf,
    /// Its size in bytes.
    pub wasm_size: usize,
    /// Its SHA-256.
    pub wasm_checksum: String,
    /// The bytes of the artifact's own files, less the composed component.
    pub package_size: usize,
    /// The trusted versions the artifact pins: none until it calls an agent.
    pub trusted_pins: Vec<String>,
    /// What was written beside it as the artifact's metadata.
    pub metadata: DirectArtifactMetadata,
}

/// The world a compiled Lisp workflow's logic is encoded against.
fn logic_world() -> Result<(wit_parser::Resolve, wit_parser::WorldId), DirectCompileError> {
    let mut resolve = runtara_wit::resolve().map_err(component_error)?;
    resolve
        .push_str("runtara-api.wit", runtara_wit::api::WIT)
        .map_err(component_error)?;
    resolve
        .push_str(
            "runtara-agent-workflow-agent.wit",
            &runtara_wit::agent_package(
                runtara_wit::workflow::ENTRY_AGENT_ID,
                runtara_wit::AgentShape::default(),
            ),
        )
        .map_err(component_error)?;
    let package = resolve
        .push_str("runtara-lisp-logic.wit", runtara_wit::lisp_logic::WIT)
        .map_err(component_error)?;
    let world = resolve
        .select_world(&[package], Some(runtara_wit::lisp_logic::WORLD))
        .map_err(component_error)?;
    Ok((resolve, world))
}

/// The core module as a component of the logic's world. Its imports are
/// lowered and its entry lifted synchronously, which is what their names in
/// the module say.
pub fn encode_lisp_logic(core_module: &[u8]) -> Result<Vec<u8>, DirectCompileError> {
    let (resolve, world) = logic_world()?;
    let mut module = core_module.to_vec();
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
    )
    .map_err(component_error)?;
    wit_component::ComponentEncoder::default()
        .module(&module)
        .map_err(component_error)?
        .validate(true)
        .encode()
        .map_err(component_error)
}

/// Encode, compose and write the artifact of a compiled Lisp workflow.
pub fn compose_lisp_component(
    input: LispComponentInput<'_>,
) -> Result<ComposedLispComponent, DirectCompileError> {
    let build_dir = input.build_dir;
    crate::compile_fs::create_dir_all(build_dir)?;

    let mut logic = encode_lisp_logic(input.core_module)?;
    append_component_custom_section(&mut logic, LISP_DESCRIPTION_SECTION, input.description);
    let logic_path = build_dir.join("workflow-logic.wasm");
    crate::compile_fs::write(&logic_path, &logic)?;
    crate::compile_fs::write(build_dir.join("description.json"), input.description)?;

    // The composition any workflow has, with no stdlib and no agent: the
    // `runtara:api` component serves the logic, and the run shim turns its
    // entry into `wasi:cli/run`.
    let wac_source = DirectStdlibMode::Linked
        .scope(|| {
            http_guest_wac(
                &emit_wac_with_mocks(&[], &Default::default(), &Default::default()),
                true,
                true,
            )
        })
        .map_err(component_error)?;
    crate::compile_fs::write(build_dir.join("workflow.wac"), &wac_source)?;

    let mut requirements = WORKFLOW_API_ADAPTER_REQUIREMENTS.to_vec();
    requirements.push(RUNTARA_API_COMPONENT_REQUIREMENT);
    let shared = resolve_shared_component_dependencies(input.components_dir, &requirements)?;
    let mut overrides = std::collections::HashMap::new();
    overrides.insert("runtara:workflow-logic".to_string(), logic_path);
    for component in &shared {
        overrides.insert(component.package.clone(), component.wasm_path.clone());
    }
    let composed = compose_workflow_component_in_process(&wac_source, build_dir, overrides)?;
    let wasm_path = build_dir.join("workflow.wasm");
    crate::compile_fs::write(&wasm_path, &composed)?;

    let wasm_checksum = sha256_hex(&composed);
    let metadata = DirectArtifactMetadata {
        schema_version: DIRECT_WORKFLOW_ARTIFACT_METADATA_VERSION,
        artifact_kind: "direct-workflow-component".to_string(),
        workflow_id: input.workflow_id.to_string(),
        workflow_version: input.version,
        source_checksum: Some(input.source_checksum.to_string()),
        direct_abi_version: DIRECT_WORKFLOW_INVOKE_ABI_VERSION,
        entry_abi: "invoke".to_string(),
        // Nothing here suspends: what would is refused when it is compiled.
        workflow_agent_safety: Default::default(),
        manifest_version: DIRECT_WORKFLOW_MANIFEST_VERSION,
        template_major_version: crate::compile::TEMPLATE_MAJOR_VERSION.to_string(),
        // There is no manifest and no support report. The description is
        // what stands where the manifest does.
        manifest_checksum: sha256_hex(input.description),
        support_report_checksum: String::new(),
        workflow_logic_wasm: DirectArtifactFileMetadata {
            filename: "workflow-logic.wasm".to_string(),
            sha256: sha256_hex(&logic),
            size_bytes: logic.len() as u64,
        },
        composed_wasm: Some(DirectArtifactFileMetadata {
            filename: "workflow.wasm".to_string(),
            sha256: wasm_checksum.clone(),
            size_bytes: composed.len() as u64,
        }),
        memory_floor_bytes: Some(initial_memory_bytes(&composed)?),
        shared_components: shared
            .into_iter()
            .map(|component| component.metadata)
            .collect(),
        agent_components: Vec::new(),
        child_workflows: Vec::new(),
    };
    let metadata_path = build_dir.join(DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME);
    write_artifact_metadata(&metadata_path, &metadata)?;

    let package_size = logic.len()
        + input.description.len()
        + wac_source.len()
        + serde_json::to_vec_pretty(&metadata)?.len();
    Ok(ComposedLispComponent {
        wasm_path,
        wasm_size: composed.len(),
        wasm_checksum,
        package_size,
        trusted_pins: trusted_artifact_pins(&composed)?.into_iter().collect(),
        metadata,
    })
}
