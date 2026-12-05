// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a workflow is compiled (M7.15): in this process, by default, or by
//! an executor a deployment sets, which compiles elsewhere, so a tenant's
//! workflow is never compiled in a process that serves tenants.
//!
//! An executor is handed exactly what the in-process compile would be, and
//! answers as it would: the build in `options.output_dir`, or the error
//! (`runtara_workflows::compile_request` turns a compile elsewhere's outcome
//! and failure back into both).

use std::sync::{Arc, OnceLock};

use runtara_workflows::{DirectWorkflowCompileOptions, NativeCompilationResult};

/// What a compile's caller is told when it failed for a reason not its
/// workflow's: the reason is logged.
pub const COMPILE_UNAVAILABLE: &str = "the workflow could not be compiled right now";

/// What a compile's caller (an API response, a recorded failure) is told of
/// `error`: what the workflow's author can fix ([`std::io::ErrorKind::InvalidInput`],
/// [`std::io::ErrorKind::Unsupported`]) as it is; anything else, a failure of
/// the compiler, its sandbox or this host's files, only as
/// [`COMPILE_UNAVAILABLE`], since it names this host's paths and internals.
/// That cause is logged.
pub fn told(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported => error.to_string(),
        _ => {
            tracing::error!(error = %error, "A workflow could not be compiled");
            COMPILE_UNAVAILABLE.to_owned()
        }
    }
}

/// Compiles a workflow. Called on a blocking thread.
pub trait CompileExecutor: Send + Sync {
    /// Compiles a native Lisp DSL 4.0 workflow (zero DSL 3.9 `ExecutionGraph`).
    fn compile_lisp(
        &self,
        input: runtara_workflows::compile_request::LispCompilationInput,
        options: DirectWorkflowCompileOptions,
    ) -> std::io::Result<NativeCompilationResult> {
        runtara_workflows::compile_request::compile_lisp_workflow_direct(input, options)
    }

    /// Compiles a native Lisp DSL 4.0 workflow to publish as a workflow-agent.
    fn compile_lisp_published_agent(
        &self,
        input: runtara_workflows::compile_request::LispCompilationInput,
        output_dir: &std::path::Path,
        components_dir: &std::path::Path,
        extra_component_dirs: &[std::path::PathBuf],
        source_checksum: Option<String>,
    ) -> std::io::Result<runtara_workflows::compile_request::PublishedAgent> {
        compile_lisp_published_agent_in_process(
            input,
            output_dir,
            components_dir,
            extra_component_dirs,
            source_checksum,
        )
    }
}

pub(crate) fn compile_lisp_published_agent_in_process(
    input: runtara_workflows::compile_request::LispCompilationInput,
    output_dir: &std::path::Path,
    components_dir: &std::path::Path,
    extra_component_dirs: &[std::path::PathBuf],
    source_checksum: Option<String>,
) -> std::io::Result<runtara_workflows::compile_request::PublishedAgent> {
    // What is published is the artifact a run of the workflow has: a caller
    // runs it as a child run.
    runtara_workflows::compile_request::compile_lisp_published_agent_as_component(
        input,
        DirectWorkflowCompileOptions {
            output_dir: output_dir.to_path_buf(),
            components_dir: components_dir.to_path_buf(),
            extra_component_dirs: extra_component_dirs.to_vec(),
            source_checksum,
        },
    )
}

/// What a compiler outside this process's trust is shown: the files a
/// compile may read, as directories (for one that reads them where it is
/// shown them) and each by its SHA-256 (for one that asks for them).
pub(crate) struct Shown<'a> {
    pub components_dir: &'a std::path::Path,
    pub extra_component_dirs: &'a [std::path::PathBuf],
    pub by_digest: std::collections::BTreeMap<String, std::path::PathBuf>,
}

/// A compiler that is not this process: a sandbox in it, or a guest placed
/// elsewhere. It is handed a request and answers what the compiler said and
/// the component it handed back. Neither is taken on its word
/// ([`Untrusted`]).
pub(crate) trait Compiler: Send + Sync {
    fn compile(
        &self,
        tenant: &str,
        request: &runtara_workflows::compile_request::CompileRequest,
        shown: &Shown<'_>,
    ) -> std::io::Result<(runtara_workflows::compile_request::GuestOutcome, Vec<u8>)>;
}

/// A [`Compiler`] as where this process compiles: makes the request, and
/// applies what came back only if the component is the one the outcome
/// names. What the engine records of the build it checks or derives itself
/// afterwards (`api::services::compilation`), for any executor.
pub(crate) struct Untrusted<C>(pub C);

/// The component a compile handed back, if it is the one its outcome names.
pub(crate) fn made_as_named(named: &str, made: Vec<u8>) -> std::io::Result<Vec<u8>> {
    use sha2::Digest;
    let digest: String = sha2::Sha256::digest(&made)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if digest != named {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the compiler handed back another component than its outcome names",
        ));
    }
    Ok(made)
}

impl<C: Compiler> CompileExecutor for Untrusted<C> {
    fn compile_lisp(
        &self,
        input: runtara_workflows::compile_request::LispCompilationInput,
        options: DirectWorkflowCompileOptions,
    ) -> std::io::Result<NativeCompilationResult> {
        use runtara_workflows::compile_request::{self, GuestOutcome};
        let (request, by_digest) = compile_request::request_lisp(&input, &options)?;
        let (outcome, made) = self.0.compile(
            &input.tenant_id,
            &request,
            &Shown {
                components_dir: &options.components_dir,
                extra_component_dirs: &options.extra_component_dirs,
                by_digest,
            },
        )?;
        match outcome {
            GuestOutcome::Compiled {
                outcome,
                workflow_wasm,
            } => compile_request::apply(
                *outcome,
                &made_as_named(&workflow_wasm, made)?,
                &input.workflow_id,
                input.version,
                &options,
            ),
            GuestOutcome::Failed(failure) => Err(compile_request::apply_failure(failure, &options)),
        }
    }

    fn compile_lisp_published_agent(
        &self,
        input: runtara_workflows::compile_request::LispCompilationInput,
        output_dir: &std::path::Path,
        components_dir: &std::path::Path,
        extra_component_dirs: &[std::path::PathBuf],
        source_checksum: Option<String>,
    ) -> std::io::Result<runtara_workflows::compile_request::PublishedAgent> {
        use runtara_workflows::compile_request::{self, GuestOutcome};
        let (request, by_digest) = compile_request::request_lisp_published_agent(
            &input,
            components_dir,
            extra_component_dirs,
            source_checksum.clone(),
        )?;
        let (outcome, made) = self.0.compile(
            &input.tenant_id,
            &request,
            &Shown {
                components_dir,
                extra_component_dirs,
                by_digest,
            },
        )?;
        match outcome {
            GuestOutcome::Compiled {
                outcome,
                workflow_wasm,
            } => compile_request::apply_published_agent(
                *outcome,
                &made_as_named(&workflow_wasm, made)?,
                &input.workflow_id,
                input.version,
                output_dir,
            ),
            GuestOutcome::Failed(failure) => {
                let options = DirectWorkflowCompileOptions {
                    output_dir: output_dir.to_path_buf(),
                    components_dir: components_dir.to_path_buf(),
                    extra_component_dirs: extra_component_dirs.to_vec(),
                    source_checksum,
                };
                Err(compile_request::apply_failure(failure, &options))
            }
        }
    }
}

static EXECUTOR: OnceLock<Arc<dyn CompileExecutor>> = OnceLock::new();

/// Compile workflows with `executor` from now on. Set once, at boot.
pub fn set_compile_executor(executor: Arc<dyn CompileExecutor>) {
    let _ = EXECUTOR.set(executor);
}

/// The executor set for this process, if one is.
pub(crate) fn executor() -> Option<Arc<dyn CompileExecutor>> {
    EXECUTOR.get().cloned()
}

/// Compiles a native Lisp workflow where this process compiles (sandboxed or in-process).
pub(crate) fn compile_lisp(
    input: runtara_workflows::compile_request::LispCompilationInput,
    options: DirectWorkflowCompileOptions,
) -> std::io::Result<NativeCompilationResult> {
    match EXECUTOR.get().map(Arc::as_ref) {
        Some(executor) => executor.compile_lisp(input, options),
        None => runtara_workflows::compile_request::compile_lisp_workflow_direct(input, options),
    }
}
