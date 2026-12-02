// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Making the artifact of a compiled workflow.
//!
//! The Runtara Lisp compiler makes a workflow's core module
//! ([`crate::lisp_component`]). [`compose_lisp_component`] encodes it as the
//! workflow's logic component and composes it with the prebuilt shared and
//! per-agent components into the runnable `workflow.wasm`, writing the
//! artifact's metadata beside it. Composition runs in-process through the
//! `wac-parser`/`wac-resolver`/`wac-graph` crates: no external `wac` binary.

mod artifact_metadata;
mod lisp_component;
pub use lisp_component::{
    ComposedLispComponent, LISP_DESCRIPTION_SECTION, LispComponentInput, compose_lisp_component,
    encode_lisp_logic,
};
mod trusted;
pub use trusted::{bundled_trusted_pin, staged_dependency_is_stale, trusted_artifact_pins};

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};
use wasm_encoder::{CustomSection, Encode, Section};

pub use super::child_workflows::DirectChildWorkflowDependencyMetadata;
use super::component::wac_name;
use super::error::DirectCompileError;
pub use artifact_metadata::{
    AGENT_IMPORT_ALLOWLIST, AgentImportKind, DirectArtifactFileMetadata, DirectArtifactMetadata,
    DirectComponentDependencyMetadata, DirectComponentSidecarMetadata, WorkflowAgentSafetyReport,
    WorkflowAgentSafetyViolation, check_agent_component_imports,
};

/// Workflow artifact ABI version: every workflow exports
/// `runtara:agent-<id>/capabilities.invoke -> result<outcome, error-info>`.
/// Bumped whenever the export shape changes, so cached artifacts recompile.
pub const DIRECT_WORKFLOW_INVOKE_ABI_VERSION: u32 = 5;
/// Version for `artifact-metadata.json` emitted beside an artifact.
pub const DIRECT_WORKFLOW_ARTIFACT_METADATA_VERSION: u32 = 5;
/// Sidecar filename containing an artifact's dependency/provenance metadata.
pub const DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME: &str = "artifact-metadata.json";

/// Whether a composed component is validated as it is encoded: unless a
/// process says otherwise ([`set_composition_validated`]).
static COMPOSITION_VALIDATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Whether this process validates the components it composes. A compiler
/// whose output its host trusts no more than its input (one in a sandbox,
/// SYN-930) need not: validating a composed component took most of its
/// composing, and whatever runs it validates it again.
pub fn set_composition_validated(validated: bool) {
    COMPOSITION_VALIDATED.store(validated, std::sync::atomic::Ordering::Relaxed);
}

/// Composes `wac_source` in-process. Packages are resolved from `deps_dir`
/// when not in `overrides` (none are, in practice), and `overrides` maps each
/// package name (e.g. `runtara:workflow-logic`, `runtara:agent-http`) to its
/// prebuilt `.wasm` path. The names are the real ones; they are looked up as
/// the script spells them ([`wac_name`]).
fn compose_workflow_component_in_process(
    wac_source: &str,
    deps_dir: &Path,
    overrides: HashMap<String, PathBuf>,
) -> Result<Vec<u8>, DirectCompileError> {
    use wac_graph::EncodeOptions;
    use wac_parser::Document;
    use wac_resolver::packages;

    let parse_start = Instant::now();
    let document = Document::parse(wac_source).map_err(|err| {
        DirectCompileError::Component(format!(
            "failed to parse direct workflow wac document: {err}"
        ))
    })?;
    let keys = packages(&document).map_err(|err| {
        DirectCompileError::Component(format!(
            "failed to collect direct workflow wac packages: {err}"
        ))
    })?;
    tracing::debug!(
        target: "runtara::direct_compile::profile",
        elapsed_ms = parse_start.elapsed().as_secs_f64() * 1000.0,
        packages = keys.len(),
        "compose: parsed wac document + collected packages",
    );

    let resolve_pkgs_start = Instant::now();
    let overrides: HashMap<String, PathBuf> = overrides
        .into_iter()
        .map(|(package, path)| (wac_name(&package), path))
        .collect();
    // As wac's `FileSystemPackageResolver` (without its WIT and WAT
    // features) resolves them, read through `compile_fs`, so a compile in
    // memory composes from memory: an unversioned package with an override
    // from that file, any other from `deps_dir/<namespace>/<name>[/<version>]
    // .wasm`, and a package found nowhere left to the document to report.
    let resolved = keys
        .keys()
        .filter_map(|key| {
            let path = match overrides.get(key.name) {
                Some(path) if key.version.is_none() => path.clone(),
                _ => {
                    let mut path = deps_dir.to_path_buf();
                    for segment in key.name.split(':') {
                        path.push(segment);
                    }
                    if let Some(version) = key.version {
                        path.push(version.to_string());
                    }
                    let mut file = path.into_os_string();
                    file.push(".wasm");
                    PathBuf::from(file)
                }
            };
            match crate::compile_fs::read(&path) {
                Ok(bytes) => Some(Ok((*key, bytes))),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if overrides.contains_key(key.name) && key.version.is_none() {
                        Some(Err(DirectCompileError::Component(format!(
                            "failed to resolve direct workflow wac packages: local path `{}` for package `{}` does not exist",
                            path.display(),
                            key.name
                        ))))
                    } else {
                        None
                    }
                }
                Err(err) => Some(Err(DirectCompileError::Component(format!(
                    "failed to resolve direct workflow wac packages: failed to read package `{}`: {err}",
                    path.display()
                )))),
            }
        })
        .collect::<Result<_, DirectCompileError>>()?;
    tracing::debug!(
        target: "runtara::direct_compile::profile",
        elapsed_ms = resolve_pkgs_start.elapsed().as_secs_f64() * 1000.0,
        "compose: resolved wac package bytes",
    );

    let doc_resolve_start = Instant::now();
    let resolution = document.resolve(resolved).map_err(|err| {
        DirectCompileError::Component(format!(
            "failed to resolve direct workflow wac document: {err}"
        ))
    })?;
    tracing::debug!(
        target: "runtara::direct_compile::profile",
        elapsed_ms = doc_resolve_start.elapsed().as_secs_f64() * 1000.0,
        "compose: type-checked + resolved wac document graph",
    );

    let encode_start = Instant::now();
    let validate = COMPOSITION_VALIDATED.load(std::sync::atomic::Ordering::Relaxed);
    let encoded = resolution
        .encode(EncodeOptions {
            define_components: true,
            validate,
            ..Default::default()
        })
        .map_err(|err| {
            DirectCompileError::Component(format!(
                "failed to encode composed direct workflow component: {err}"
            ))
        });
    tracing::debug!(
        target: "runtara::direct_compile::profile",
        elapsed_ms = encode_start.elapsed().as_secs_f64() * 1000.0,
        validate,
        "compose: encoded + validated composed component",
    );
    encoded
}

/// A stable tag for what a compile makes of a workflow.
///
/// This is part of image cache identity. Two artifacts built from the same
/// definition by builds that make different artifacts are NOT
/// interchangeable, so a change of what is made has to miss the cache and
/// force a rebuild. Without this, such a change silently leaves every
/// already-compiled workflow on the old shape, because nothing else in the
/// key changed.
///
/// It names the entry ABI, which decides the interface an artifact exports,
/// and the epoch of what the Runtara Lisp compiler and the runtime module
/// make of a workflow. Raise the epoch when the runtime module's behaviour
/// changes, so that an artifact made before is not served.
///
/// Older images have another tag or none at all, which reads as a miss and
/// rebuilds once.
pub fn direct_lowering_tag() -> String {
    // `v2`: the artifact's description says what each step's path counts,
    // and an image keeps its module's steps, which the views of a run read.
    // `v3`: a module compiled under `track_events` carries the setting and
    // reports its steps on every run.
    // `v4`: the description says which step a step is inside, and an image
    // keeps the module's effect sites: what a retry from a step names the
    // run's records by.
    // `v5`: an agent's `invoke` is lowered asynchronously, so the calls of
    // parallel bodies overlap and a call is cut short at its limit.
    // `v6`: an agent that suspends is called inside an operation, and the
    // runtime module keeps its own records under other keys.
    // `v7`: a workflow published as an agent is called as a child run, and
    // published as its own run's artifact; a dry run's mocks are keyed by
    // the module's steps.
    // `v8`: the runtime module checks and keeps state, waits in the launch
    // for a workflow that is not durable, and records each step's inside
    // where the store drops it.
    format!("abi=invoke-v{DIRECT_WORKFLOW_INVOKE_ABI_VERSION},lisp-lowering=module-v8")
}

/// A build for a dry run: the workflow compiled as deploy compiles it, but
/// with every agent not in [`Self::real_agents`] composed as the mock agent
/// (`runtara_dry_run_mock.wasm` in the components directory, copied per agent
/// with the agent's id written into it). The mock agent imports
/// `runtara:dry-run/mocks`, which only a dry run's host links, so a dry-run
/// artifact does not run as a normal run.
///
/// The build also reports step events and makes the calls of parallel bodies
/// in order: a dry run keys each mock by the step that started last.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DryRunCompile {
    /// Agents (canonical component ids, e.g. `http`) composed for real.
    #[serde(default)]
    pub real_agents: std::collections::BTreeSet<String>,
}

/// The mock agent's file in the components directory.
pub const DRY_RUN_MOCK_WASM: &str = "runtara_dry_run_mock.wasm";

fn append_component_custom_section(bytes: &mut Vec<u8>, name: &str, data: &[u8]) {
    let section = CustomSection {
        name: Cow::Borrowed(name),
        data: Cow::Borrowed(data),
    };
    bytes.push(section.id());
    section.encode(bytes);
}

fn component_error(error: impl fmt::Display) -> DirectCompileError {
    // `{:#}` on anyhow-style errors keeps the CAUSE chain — a bare
    // `to_string` flattens "failed to validate component output" into an
    // undebuggable one-liner.
    DirectCompileError::Component(format!("{error:#}"))
}

pub(crate) fn sanitize_path_segment(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();

    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "workflow".to_string()
    } else {
        trimmed.to_string()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests;
