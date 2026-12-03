// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One pure expression, evaluated on the engine
//! (`POST /api/runtime/expressions/evaluate`).
//!
//! Nothing evaluates an expression in the browser. The engine compiles it
//! with no effects declared and runs the module with the plain runtime
//! module, in wasmtime, with no imports, under a limit on its fuel and its
//! memory (`runtara_component_host::expression`). It reaches nothing: no
//! connection, no run, no state. A module compiled once is kept for the same
//! expression asked again, so an editor that asks as its user types pays the
//! compile once.

use std::sync::OnceLock;
use std::time::Instant;

use runtara_component_host::expression::{Evaluator, ExpressionError, ExpressionInput, Limits};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::api::dto::repl::{EvaluateExpressionRequest, EvaluateExpressionResponse, ReplEvalError};

/// About as many wasm instructions as a second of work.
const FUEL: u64 = 1_000_000_000;
/// The most memory an expression may hold.
const MEMORY_BYTES: usize = 64 * 1024 * 1024;
/// The longest source taken.
const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// How many expressions an engine evaluates at once.
const CONCURRENT: usize = 8;

fn permits() -> &'static Semaphore {
    static PERMITS: OnceLock<Semaphore> = OnceLock::new();
    PERMITS.get_or_init(|| Semaphore::new(CONCURRENT))
}

/// Evaluate `request`. An expression that does not parse, makes an effect,
/// fails or runs past its limits is an answer with no value; only an engine
/// that cannot evaluate at all is an error.
pub async fn evaluate(
    request: EvaluateExpressionRequest,
) -> Result<EvaluateExpressionResponse, ReplEvalError> {
    if request.source.len() > MAX_SOURCE_BYTES {
        return Err(ReplEvalError::InvalidInput(format!(
            "an expression is at most {MAX_SOURCE_BYTES} bytes"
        )));
    }
    let _permit = permits()
        .acquire()
        .await
        .map_err(|_| ReplEvalError::ServiceUnavailable("the engine is shutting down".into()))?;
    let input = match request.form {
        Some(form) => ExpressionInput {
            data: form,
            form: true,
            ..Default::default()
        },
        None => ExpressionInput {
            data: request.data,
            variables: request.variables,
            run: request.run,
            bindings: request.bindings,
            form: false,
        },
    };
    let source = request.source;
    let started = Instant::now();
    let outcome = tokio::task::spawn_blocking(move || {
        Evaluator::shared().and_then(|evaluator| {
            evaluator.evaluate(
                &source,
                &input,
                Limits {
                    fuel: FUEL,
                    memory_bytes: MEMORY_BYTES,
                },
            )
        })
    })
    .await
    .map_err(|e| ReplEvalError::ExecutionFailed(format!("the evaluation stopped: {e}")))?;
    answer(outcome, started.elapsed().as_secs_f64() * 1000.0)
}

fn answer(
    outcome: Result<Value, ExpressionError>,
    eval_ms: f64,
) -> Result<EvaluateExpressionResponse, ReplEvalError> {
    let failed = |error: String, reason: Option<&str>| EvaluateExpressionResponse {
        success: false,
        value: None,
        error: Some(error),
        diagnostic: None,
        reason: reason.map(str::to_string),
        eval_ms,
    };
    match outcome {
        Ok(value) => Ok(EvaluateExpressionResponse {
            success: true,
            value: Some(value),
            error: None,
            diagnostic: None,
            reason: None,
            eval_ms,
        }),
        Err(ExpressionError::Parse(diagnostic)) => Ok(EvaluateExpressionResponse {
            diagnostic: Some((*diagnostic).clone()),
            ..failed(diagnostic.to_string(), Some("parse"))
        }),
        Err(ExpressionError::Invalid(error)) => Ok(failed(error, Some("invalid"))),
        Err(ExpressionError::Failed(error)) => Ok(failed(error, Some("failed"))),
        Err(ExpressionError::Limit(error)) => Ok(failed(error, Some("limit"))),
        Err(ExpressionError::Unavailable(error)) => Err(ReplEvalError::ServiceUnavailable(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The engine's evaluator, when the components build has run.
    fn ready() -> bool {
        let ready = Evaluator::shared().is_ok();
        if !ready {
            eprintln!("SKIPPED: set RUNTARA_AGENT_COMPONENTS_DIR to the staged components");
        }
        ready
    }

    async fn evaluate_json(request: Value) -> EvaluateExpressionResponse {
        evaluate(serde_json::from_value(request).expect("a request"))
            .await
            .expect("evaluated")
    }

    #[tokio::test]
    async fn an_expression_is_evaluated_against_its_context() {
        if !ready() {
            return;
        }
        let answer = evaluate_json(json!({
            "source": "(-> (:items data) second :id)",
            "data": {"items": [{"id": "a"}, {"id": "b"}]},
        }))
        .await;
        assert_eq!(answer.value, Some(json!("b")), "{answer:?}");
        let answer = evaluate_json(json!({
            "source": r#"(let [[hi & rest] (reverse (sort-by :v (:rows data)))
                              total (reduce + 0 (mapv :v (:rows data)))]
                          {:top (:v hi) :restCount (count rest) :total (+ total extra)})"#,
            "data": {"rows": [{"v": 10}, {"v": 30}, {"v": 20}]},
            "locals": {"extra": 1},
        }))
        .await;
        assert_eq!(
            answer.value,
            Some(json!({"top": 30, "restCount": 2, "total": 61})),
            "{answer:?}"
        );
        let answer = evaluate_json(json!({
            "source": r#"(-> (:order data) (dissoc :tmp) (update :qty inc))"#,
            "data": {"order": {"price": 15, "qty": 2, "tmp": 1}},
        }))
        .await;
        assert_eq!(
            answer.value,
            Some(json!({"price": 15, "qty": 3})),
            "{answer:?}"
        );
    }

    #[tokio::test]
    async fn a_condition_is_evaluated_against_a_form_s_values() {
        if !ready() {
            return;
        }
        for (source, expected) in [
            (r#"(= (:role form) "admin")"#, true),
            (r#"(= role "admin")"#, true),
            (r#"(and (= role "admin") (> (count reasons) 1))"#, false),
        ] {
            let answer = evaluate_json(json!({
                "source": source,
                "form": {"role": "admin", "reasons": ["a"]},
            }))
            .await;
            assert_eq!(answer.value, Some(json!(expected)), "{source}: {answer:?}");
        }
    }

    #[tokio::test]
    async fn what_gives_no_value_says_why() {
        if !ready() {
            return;
        }
        let answer = evaluate_json(json!({"source": "(+ 1"})).await;
        assert_eq!(answer.reason.as_deref(), Some("parse"), "{answer:?}");
        assert!(answer.diagnostic.is_some());
        let answer = evaluate_json(json!({"source": "(loop [i 0] (recur (inc i)))"})).await;
        assert_eq!(answer.reason.as_deref(), Some("limit"), "{answer:?}");
        let answer = evaluate_json(json!({"source": "(/ 1 0)"})).await;
        assert!(!answer.success, "{answer:?}");
    }

    /// A server compiles from its installed component release, and so does
    /// an expression: the components build stages the plain runtime module
    /// with the metadata that puts it in a release, and the evaluator finds
    /// it in the release's directory, whatever the environment names.
    #[tokio::test]
    async fn an_expression_is_compiled_with_the_runtime_module_of_the_installed_release() {
        use runtara_component_host::expression::PLAIN_RUNTIME_FILE;
        use runtara_environment::artifacts::{FilesystemArtifactStore, release};
        use std::path::{Path, PathBuf};

        let staged = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/agent-components")
            });
        let wasm = staged.join(PLAIN_RUNTIME_FILE);
        if !wasm.is_file() {
            eprintln!(
                "SKIPPED: {PLAIN_RUNTIME_FILE} not staged; run scripts/build-agent-components.sh"
            );
            return;
        }
        let meta = wasm.with_extension("meta.json");
        assert!(
            meta.is_file(),
            "{} has no metadata, and is left out of a release",
            wasm.display()
        );
        // A release published from the staged runtime module, and
        // materialized as a server materializes the one it compiles from.
        let bundle = tempfile::tempdir().unwrap();
        for file in [&wasm, &meta] {
            std::fs::copy(file, bundle.path().join(file.file_name().unwrap())).unwrap();
        }
        let store_dir = tempfile::tempdir().unwrap();
        let store = FilesystemArtifactStore::new(store_dir.path());
        let index = release::publish_dir(&store, bundle.path(), "expressions")
            .await
            .unwrap();
        assert!(
            index
                .components
                .iter()
                .any(|entry| entry.id == "runtara_rt_plain"),
            "{index:?}"
        );
        let release_dir = store_dir
            .path()
            .join("releases")
            .join(index.digest().as_str());
        release::materialize(&store, &index, &release_dir)
            .await
            .unwrap();

        let evaluator = Evaluator::for_components(Some(&release_dir)).unwrap();
        assert_eq!(
            evaluator
                .evaluate(
                    "(reduce + 0 (:items data))",
                    &ExpressionInput {
                        data: json!({"items": [1, 2, 3]}),
                        ..Default::default()
                    },
                    Limits::default()
                )
                .unwrap(),
            json!(6)
        );
        // A directory with no runtime module is no fallback to another.
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            Evaluator::for_components(Some(empty.path())),
            Err(ExpressionError::Unavailable(_))
        ));
    }
}
