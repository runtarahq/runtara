// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Save-time validation, placed where workflows run.
//!
//! A workflow's closure is validated by a guest placed on a runner: the validator as a WASI command, in a `runtara-run`
//! that can open no file and make no socket, on a host with no database. It
//! is given the closure and the agent catalog, and answers its report. This
//! process does not validate a tenant's graph itself, and does not load the
//! validator.
//!
//! There is no validating anywhere else instead: a validation no executor
//! takes is refused, as a graph that could not be validated, and so is its
//! save.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use runtara_environment::runner::{CompileElsewhere, Runner};
use runtara_workflows::{
    ClosureValidationReport, ClosureValidationRequest, ValidationError, ValidationResult,
};

use crate::compile_placed::Places;

/// The validator placed on an executor, beside the components.
pub const VALIDATE_GUEST: &str = "runtara-validate-placed.wasm";
/// The setting that names it, for a deployment that keeps it elsewhere.
pub const VALIDATE_GUEST_ENV: &str = "RUNTARA_VALIDATE_GUEST_WASM";
/// Manifest key that pins the placed validator blob in the artifact store so
/// artifact GC (`runtara_artifact_store::gc::plan`) retains it across engines.
pub const VALIDATE_GUEST_MANIFEST_KEY: &str = "platform/guests/runtara-validate-placed.json";

/// The validator's memory.
const MEMORY_BYTES: u64 = 256 * 1024 * 1024;
/// How long a validation may run, the guest's start counted too.
const TIMEOUT: Duration = Duration::from_secs(20);
/// How many validations are placed at once: each takes a run's slot on an
/// executor, so one tenant's many saves cannot take them all.
const CONCURRENT: usize = 4;

/// What a caller is told when the validator is not there or failed: never
/// the cause, which names this host's files and internals, and is logged.
pub const UNAVAILABLE: &str = "the workflow could not be validated right now";

/// A closure that could not be validated where it is to be (on a runner)
/// because the validator is missing, failed or answered nothing: refused as
/// a graph the compiler does not support, telling the caller only that it
/// could not be validated now. `cause` is logged, not told: it can name this
/// host's files and internals.
pub fn unavailable(cause: String) -> ClosureValidationReport {
    tracing::error!(cause = %cause, "A workflow could not be validated: the validator is not available");
    let mut root = ValidationResult::default();
    root.errors.push(ValidationError::UnsupportedGraphShape {
        step_id: None,
        feature: "validation".into(),
        reason: UNAVAILABLE.to_owned(),
    });
    ClosureValidationReport {
        root,
        children: Vec::new(),
    }
}

/// Where the validator to place is: what [`VALIDATE_GUEST_ENV`] names, or
/// [`VALIDATE_GUEST`] in the components directory.
pub fn configured() -> Option<PathBuf> {
    let named = std::env::var(VALIDATE_GUEST_ENV)
        .ok()
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    named.or_else(|| {
        std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
            .map(|dir| Path::new(&dir).join(VALIDATE_GUEST))
    })
}

struct Placement {
    places: Arc<dyn Places>,
    /// The validator in the artifact store, which a validation's runner
    /// fetches it from.
    validator: runtara_artifact_store::Digest,
}

/// The validator as a guest placed with the runner.
pub(crate) struct PlacedValidator {
    /// Set when the runner is up: where validation is done is chosen before.
    placement: OnceLock<Placement>,
    turns: tokio::sync::Semaphore,
}

impl Default for PlacedValidator {
    fn default() -> Self {
        Self {
            placement: OnceLock::new(),
            turns: tokio::sync::Semaphore::new(CONCURRENT),
        }
    }
}

static PLACED: OnceLock<PlacedValidator> = OnceLock::new();

/// Validate workflows by placing the validator with the runner, from now
/// on. The runner is given later ([`runner_is_up`]).
pub fn install() {
    PLACED.get_or_init(PlacedValidator::default);
}

/// Whether validations are placed with the runner.
pub fn installed() -> bool {
    PLACED.get().is_some()
}

/// The digest of the validator currently placed with the runner, once
/// [`runner_is_up`] has stored it.
pub fn digest() -> Option<runtara_artifact_store::Digest> {
    PLACED
        .get()
        .and_then(|placed| placed.placement.get())
        .map(|placement| placement.validator.clone())
}

/// Store the validator bytes in `artifacts` and record a manifest referencing
/// them so artifact GC treats the blob as a live root across all engines.
async fn store_guest(
    artifacts: &dyn runtara_artifact_store::ArtifactStore,
    validator: &[u8],
) -> Result<runtara_artifact_store::Digest, String> {
    let digest = artifacts
        .put(validator)
        .await
        .map_err(|error| format!("keeping the validator in the artifact store: {error}"))?;
    let metadata = serde_json::to_vec(&serde_json::json!({ "guest": VALIDATE_GUEST }))
        .expect("validator guest metadata serializes");
    let manifest = runtara_artifact_store::Manifest::new(digest.clone(), &metadata)
        .expect("validator guest metadata is JSON");
    artifacts
        .put_manifest(VALIDATE_GUEST_MANIFEST_KEY, &manifest)
        .await
        .map_err(|error| {
            format!("recording the validator manifest in the artifact store: {error}")
        })?;
    Ok(digest)
}

/// The runner is up: validations are placed with it. `validator` is the WASI
/// command to place, which is put in the artifact store (and pinned with a
/// manifest) for its runner to fetch. A no-op unless [`install`] was called.
pub async fn runner_is_up(
    runner: Arc<dyn Runner>,
    artifacts: &dyn runtara_artifact_store::ArtifactStore,
    validator: &[u8],
) -> Result<(), String> {
    let Some(placed) = PLACED.get() else {
        return Ok(());
    };
    let validator = store_guest(artifacts, validator).await?;
    let _ = placed.placement.set(Placement {
        places: Arc::new(runner),
        validator,
    });
    Ok(())
}

/// Validates `request`, `tenant`'s, on an executor. `Err` says why no report
/// came back: the closure was not validated, and is not validated here
/// instead.
pub async fn validate(
    tenant: &str,
    request: &ClosureValidationRequest,
) -> Result<ClosureValidationReport, String> {
    let placed = PLACED
        .get()
        .ok_or("validations are not placed with the runner")?;
    placed.validate(tenant, request).await
}

impl PlacedValidator {
    async fn validate(
        &self,
        tenant: &str,
        request: &ClosureValidationRequest,
    ) -> Result<ClosureValidationReport, String> {
        let placement = self
            .placement
            .get()
            .ok_or("the runner that places the validator is not up yet")?;
        let request = serde_json::to_vec(request).map_err(|error| error.to_string())?;
        let _turn = self
            .turns
            .acquire()
            .await
            .map_err(|_| "validations are no longer placed".to_owned())?;
        let answered = placement
            .places
            .place(CompileElsewhere {
                tenant_id: tenant.to_owned(),
                compiler: placement.validator.clone(),
                request,
                components: Default::default(),
                memory_bytes: MEMORY_BYTES,
                timeout: TIMEOUT,
                warm: false,
            })
            .await
            .ok_or("this runner places no guests")??;
        serde_json::from_slice(&answered.outcome)
            .map_err(|error| format!("the validator's report is not one: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use runtara_environment::runner::CompiledElsewhere;
    use std::sync::Mutex;

    struct StandIn {
        answer: Mutex<Option<Option<Result<CompiledElsewhere, String>>>>,
        asked: Mutex<Vec<(String, usize, u64)>>,
    }

    #[async_trait]
    impl Places for StandIn {
        async fn place(
            &self,
            compile: CompileElsewhere,
        ) -> Option<Result<CompiledElsewhere, String>> {
            self.asked.lock().unwrap().push((
                compile.tenant_id,
                compile.components.len(),
                compile.memory_bytes,
            ));
            self.answer.lock().unwrap().take().expect("one answer")
        }
    }

    fn placed(
        answer: Option<Result<CompiledElsewhere, String>>,
    ) -> (PlacedValidator, Arc<StandIn>) {
        let runner = Arc::new(StandIn {
            answer: Mutex::new(Some(answer)),
            asked: Mutex::default(),
        });
        let validator = PlacedValidator::default();
        let _ = validator.placement.set(Placement {
            places: runner.clone(),
            validator: runtara_artifact_store::Digest::of(b"the validator"),
        });
        (validator, runner)
    }

    fn request() -> ClosureValidationRequest {
        ClosureValidationRequest {
            root_workflow_id: "wf".into(),
            catalog: Default::default(),
            lisp: runtara_workflows::LispClosureValidationInput {
                root_source: r#"(ns workflow.wf)
(def config {:name "wf"})
(defn run [data] {:done true})"#
                    .into(),
                children: vec![],
            },
        }
    }

    fn answered(outcome: &[u8]) -> Option<Result<CompiledElsewhere, String>> {
        Some(Ok(CompiledElsewhere {
            outcome: outcome.to_vec(),
            made: None,
        }))
    }

    #[tokio::test]
    async fn a_validation_is_placed_for_its_tenant_and_given_no_files() {
        let report = serde_json::to_vec(&ClosureValidationReport::default()).unwrap();
        let (validator, runner) = placed(answered(&report));
        let got = validator.validate("acme", &request()).await.unwrap();
        assert!(got.is_ok());
        assert_eq!(
            *runner.asked.lock().unwrap(),
            [("acme".to_owned(), 0, MEMORY_BYTES)]
        );
    }

    #[tokio::test]
    async fn a_validation_no_executor_takes_is_not_done_here() {
        let (validator, _) = placed(Some(Err("executor did not take it: no room".into())));
        let error = validator.validate("acme", &request()).await.unwrap_err();
        assert!(error.contains("did not take it"), "{error}");
        let (validator, _) = placed(None);
        let error = validator.validate("acme", &request()).await.unwrap_err();
        assert!(error.contains("places no guests"), "{error}");
    }

    #[tokio::test]
    async fn what_a_validator_posted_is_refused_when_it_is_not_a_report() {
        let (validator, _) = placed(answered(b"not json"));
        let error = validator.validate("acme", &request()).await.unwrap_err();
        assert!(error.contains("is not one"), "{error}");
    }

    #[test]
    fn an_unavailable_validator_is_told_without_its_cause() {
        let report = unavailable("/opt/runtara/validator.wasm is missing".into());
        assert!(!report.is_ok());
        let told = report.root.errors[0].to_string();
        assert!(told.contains(UNAVAILABLE), "{told}");
        assert!(!told.contains("/opt/runtara"), "{told}");
    }

    #[tokio::test]
    async fn a_validation_before_the_runner_is_up_fails() {
        let error = PlacedValidator::default()
            .validate("acme", &request())
            .await
            .unwrap_err();
        assert!(error.contains("not up yet"), "{error}");
    }

    #[tokio::test]
    async fn stored_validator_writes_manifest_and_survives_gc() {
        use runtara_artifact_store::{ArtifactStore, FilesystemArtifactStore};
        use std::time::{Duration, SystemTime};

        let dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(dir.path().join("store"));
        let bytes = b"\0asm\x01\0\0\0 validate-placed";
        let digest = store_guest(&store, bytes).await.unwrap();

        let manifest = store
            .get_manifest(VALIDATE_GUEST_MANIFEST_KEY)
            .await
            .unwrap()
            .expect("validator manifest recorded");
        assert_eq!(manifest.content, digest);

        let later = SystemTime::now() + Duration::from_secs(48 * 3600);
        let plan = runtara_artifact_store::gc::plan(&store, Duration::from_secs(24 * 3600), later)
            .await
            .unwrap();
        assert!(
            !plan.blobs.contains(&digest),
            "validator blob must not be marked for GC"
        );
        assert!(
            !plan
                .records
                .iter()
                .any(|k| k == VALIDATE_GUEST_MANIFEST_KEY),
            "validator manifest must not be marked for GC"
        );
        assert_eq!(
            store.get(&digest).await.unwrap().as_deref(),
            Some(bytes.as_slice())
        );
    }
}
