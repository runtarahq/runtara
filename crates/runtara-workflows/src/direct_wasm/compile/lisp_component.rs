// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow the Runtara Lisp compiler made, as the artifact any workflow
//! is: its core module encoded as the logic component, composed with the
//! agents it calls, the `runtara:api` component in front of it and the run
//! shim behind it, and written with the metadata the server reads.
//!
//! The core module is one linked with `runtara-lisp-component`, whose world
//! is `runtara:lisp-logic/logic` (`runtara-wit`), and imports besides the
//! `invoke` of each agent the workflow calls. What compiles it is
//! [`crate::lisp_component`].

use std::path::{Path, PathBuf};

use super::artifact_metadata::{
    initial_memory_bytes, resolve_agent_component_dependencies,
    resolve_shared_component_dependencies, write_artifact_metadata,
};
use super::{
    DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME, DIRECT_WORKFLOW_ARTIFACT_METADATA_VERSION,
    DIRECT_WORKFLOW_INVOKE_ABI_VERSION, DirectArtifactFileMetadata, DirectArtifactMetadata,
    DirectCompileError, append_component_custom_section, component_error,
    compose_workflow_component_in_process, sha256_hex, trusted_artifact_pins,
};
use crate::direct_wasm::component::{
    DirectStdlibMode, RUNTARA_API_COMPONENT_REQUIREMENT, WORKFLOW_API_ADAPTER_REQUIREMENTS,
    agent_component, emit_wac_with_mocks, http_guest_wac,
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
    /// Where the `runtara:api` component, the run shim and the agents'
    /// components are.
    pub components_dir: &'a Path,
    /// The agents the workflow calls, by component id: each is an import of
    /// the logic, and its component is composed in.
    pub agents: &'a [String],
    /// The workflows published as agents the workflow calls as child runs,
    /// by agent id. None is composed in; the artifact pins what each was
    /// published against.
    pub workflow_agents: &'a [String],
    /// Where a published workflow's artifact is staged, searched in order.
    pub extra_component_dirs: &'a [PathBuf],
    /// For a dry run, those of `agents` the mock agent is composed in place
    /// of. The artifact then imports `runtara:dry-run/mocks`, which only a
    /// dry run's host links, so it never runs as a normal run.
    pub mocked: &'a std::collections::BTreeSet<String>,
    /// The steps at which the run may suspend, each by its id and its kind.
    pub suspends_at: &'a [(String, String)],
    /// The workflows compiled into the module, for the metadata: what the
    /// artifact depends on beside its own source.
    pub child_workflows: &'a [crate::direct_wasm::DirectChildWorkflowDependencyMetadata],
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
    /// The versions of trusted agents the artifact pins.
    pub trusted_pins: Vec<String>,
    /// What was written beside it as the artifact's metadata.
    pub metadata: DirectArtifactMetadata,
}

/// The package of the world one workflow's logic is encoded against.
const INSTANCE_PACKAGE: &str = "runtara:lisp-logic-instance@1.0.0";

/// The world a compiled Lisp workflow's logic is encoded against: the world
/// of the runtime module, and the `capabilities` of each agent the workflow
/// calls.
fn logic_world(
    agents: &[String],
) -> Result<(wit_parser::Resolve, wit_parser::WorldId), DirectCompileError> {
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
    if agents.is_empty() {
        let world = resolve
            .select_world(&[package], Some(runtara_wit::lisp_logic::WORLD))
            .map_err(component_error)?;
        return Ok((resolve, world));
    }
    let version = runtara_wit::VERSION;
    let mut instance = format!(
        "package {INSTANCE_PACKAGE};\n\nworld logic {{\n    include {}/{}@{version};\n",
        runtara_wit::lisp_logic::PACKAGE
            .split('@')
            .next()
            .unwrap_or_default(),
        runtara_wit::lisp_logic::WORLD,
    );
    for agent in agents {
        resolve
            .push_str(
                format!("runtara-agent-{agent}.wit"),
                &runtara_wit::agent_package(agent, runtara_wit::AgentShape::default()),
            )
            .map_err(component_error)?;
        instance.push_str(&format!(
            "    import runtara:agent-{agent}/{}@{version};\n",
            runtara_wit::CAPABILITIES_INTERFACE
        ));
    }
    instance.push_str("}\n");
    let package = resolve
        .push_str("runtara-lisp-logic-instance.wit", &instance)
        .map_err(component_error)?;
    let world = resolve
        .select_world(&[package], Some("logic"))
        .map_err(component_error)?;
    Ok((resolve, world))
}

/// The core module as a component of the logic's world. Its imports are
/// lowered and its entry lifted synchronously, which is what their names in
/// the module say.
pub fn encode_lisp_logic(
    core_module: &[u8],
    agents: &[String],
) -> Result<Vec<u8>, DirectCompileError> {
    let (resolve, world) = logic_world(agents)?;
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

    let mut logic = encode_lisp_logic(input.core_module, input.agents)?;
    append_component_custom_section(&mut logic, LISP_DESCRIPTION_SECTION, input.description);
    let logic_path = build_dir.join("workflow-logic.wasm");
    crate::compile_fs::write(&logic_path, &logic)?;
    crate::compile_fs::write(build_dir.join("description.json"), input.description)?;

    // The composition any workflow has, with no stdlib: each agent's
    // component wired to the logic's import of it, the `runtara:api`
    // component serving the logic, and the run shim turning its entry into
    // `wasi:cli/run`.
    let wac_source = DirectStdlibMode::Linked
        .scope(|| {
            http_guest_wac(
                &emit_wac_with_mocks(input.agents, &Default::default(), input.mocked),
                true,
                true,
            )
        })
        .map_err(component_error)?;
    crate::compile_fs::write(build_dir.join("workflow.wac"), &wac_source)?;

    let mut requirements = WORKFLOW_API_ADAPTER_REQUIREMENTS.to_vec();
    requirements.push(RUNTARA_API_COMPONENT_REQUIREMENT);
    let shared = resolve_shared_component_dependencies(input.components_dir, &requirements)?;
    // An agent composed in is one of the bundle's. A workflow published as
    // an agent is called as a child run, and is not composed in.
    // In a dry run only the agents kept real are composed as themselves.
    let agent_requirements: Vec<_> = input
        .agents
        .iter()
        .filter(|agent| !input.mocked.contains(*agent))
        .map(|agent| agent_component(agent))
        .collect();
    let agents = resolve_agent_component_dependencies(
        input.components_dir,
        &[],
        &agent_requirements,
        &Default::default(),
        &Default::default(),
    )?;
    let mut overrides = std::collections::HashMap::new();
    overrides.insert("runtara:workflow-logic".to_string(), logic_path);
    for component in shared.iter().chain(&agents) {
        overrides.insert(component.package.clone(), component.wasm_path.clone());
    }
    // Each mocked agent is a copy of the mock agent that knows whose calls
    // it answers.
    if !input.mocked.is_empty() {
        let mock_path = input.components_dir.join(super::DRY_RUN_MOCK_WASM);
        let mock = crate::compile_fs::read(&mock_path).map_err(|error| {
            component_error(format!(
                "a dry run needs the mock agent at {}: {error}",
                mock_path.display()
            ))
        })?;
        for agent in input.mocked {
            let copy =
                runtara_wit::dry_run::with_agent_id(&mock, agent).map_err(component_error)?;
            let path = build_dir.join(format!("dry-run-mock-{agent}.wasm"));
            crate::compile_fs::write(&path, &copy)?;
            overrides.insert(super::dry_run_mock_package(agent), path);
        }
    }
    let mut composed = compose_workflow_component_in_process(&wac_source, build_dir, overrides)?;
    super::trusted::pin_trusted_dependencies(&mut composed, &agents, input.components_dir)?;
    super::trusted::pin_called_workflow_agents(
        &mut composed,
        input.workflow_agents,
        input.components_dir,
        input.extra_component_dirs,
    )?;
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
        // Where the run may suspend. Nothing keeps the workflow from being
        // published as an agent: one is always called as a child run.
        workflow_agent_safety: crate::direct_wasm::WorkflowAgentSafetyReport {
            may_suspend_or_sleep: !input.suspends_at.is_empty(),
            violations: Vec::new(),
            parking_sites: input
                .suspends_at
                .iter()
                .map(
                    |(step_id, kind)| crate::direct_wasm::WorkflowAgentSafetyViolation {
                        path: format!("root.{step_id}"),
                        step_id: step_id.clone(),
                        step_type: kind.clone(),
                        feature: "suspension".to_string(),
                        reason: format!("the step `{step_id}` may suspend the run"),
                    },
                )
                .collect(),
        },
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
        agent_components: agents
            .into_iter()
            .map(|component| component.metadata)
            .collect(),
        child_workflows: input.child_workflows.to_vec(),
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
