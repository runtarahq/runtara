// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara:api@1.0.0`: the workflow API as a component interface.
//!
//! Every export is one `/v1` endpoint, called through the guest SDK over
//! `wasi:http`. The compiler composes this component into artifacts built for
//! the workflow API ABI; guest code in other languages may import the same
//! interface. The WIT (`crates/runtara-wit/wit-p3/api`) is the contract.

/// An SDK failure as the API's error envelope. A request that got no API
/// answer is `unavailable`.
#[cfg(any(target_arch = "wasm32", test))]
fn envelope(error: runtara_workflow_sdk::Error) -> (String, String, Option<u64>, Option<String>) {
    match error {
        runtara_workflow_sdk::Error::Api(error) => (
            error.code.as_str().to_string(),
            error.message,
            error.retry_after_ms,
            error.details.map(|details| details.to_string()),
        ),
        runtara_workflow_sdk::Error::Transport(message) => {
            ("unavailable".to_string(), message, None, None)
        }
    }
}

/// JSON bytes of a request as a value; malformed JSON is the caller's
/// mistake.
#[cfg(any(target_arch = "wasm32", test))]
fn json(bytes: &[u8], what: &str) -> Result<serde_json::Value, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("{what} is not JSON: {e}"))
}

/// An optional JSON text field of `error-info` as posted: the producer's text
/// as a JSON string, which the host persists verbatim.
#[cfg(any(target_arch = "wasm32", test))]
fn json_text(text: Option<String>) -> Option<serde_json::Value> {
    text.map(serde_json::Value::String)
}

#[cfg(target_arch = "wasm32")]
mod bindings {
    wit_bindgen::generate!({
        path: ["../runtara-wit/wit-p3", "../runtara-wit/wit-p3/api"],
        world: "runtara:api/api",
        generate_all,
    });
}

#[cfg(target_arch = "wasm32")]
mod api {
    use runtara_workflow_api as wire;
    use runtara_workflow_sdk as sdk;

    use super::{envelope, json, json_text};
    use crate::bindings::exports::runtara::api::{
        checkpoints, connections, events, inputs, operations, run, signals, state, tasks, time,
        types, waits,
    };
    use types::{ApiError, Wake};

    fn api_error(error: sdk::Error) -> ApiError {
        let (code, message, retry_after_ms, details) = envelope(error);
        ApiError {
            code,
            message,
            retry_after_ms,
            details,
        }
    }

    fn invalid(message: String) -> ApiError {
        ApiError {
            code: "invalid".into(),
            message,
            retry_after_ms: None,
            details: None,
        }
    }

    fn json_bytes(value: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(value).unwrap_or_default()
    }

    fn object(
        bytes: &[u8],
        what: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, ApiError> {
        match json(bytes, what).map_err(invalid)? {
            serde_json::Value::Object(map) => Ok(map),
            _ => Err(invalid(format!("{what} must be a JSON object"))),
        }
    }

    fn wake(wake: Wake) -> wire::Wake {
        match wake {
            Wake::At(at) => wire::Wake::At(at),
            Wake::OnSignal(wait) => wire::Wake::OnSignal(wire::SignalWait {
                checkpoint_id: wait.checkpoint_id,
                deadline_ms: wait.deadline_ms,
            }),
            Wake::OnResume => wire::Wake::OnResume,
            Wake::Instances(id) => wire::Wake::Instances(id),
        }
    }

    fn wit_wake(wake: wire::Wake) -> Wake {
        match wake {
            wire::Wake::At(at) => Wake::At(at),
            wire::Wake::OnSignal(wait) => Wake::OnSignal(types::SignalWait {
                checkpoint_id: wait.checkpoint_id,
                deadline_ms: wait.deadline_ms,
            }),
            wire::Wake::OnResume => Wake::OnResume,
            wire::Wake::Instances(id) => Wake::Instances(id),
        }
    }

    /// A JSON text field of `error-info`, as [`json_text`] posted it.
    /// A child run's outcome as the WIT carries it.
    fn task_outcome(outcome: wire::TaskOutcome) -> tasks::TaskOutcome {
        match outcome {
            wire::TaskOutcome::Completed(bytes) => tasks::TaskOutcome::Completed(bytes),
            wire::TaskOutcome::Failed(error) => tasks::TaskOutcome::Failed(types::ErrorInfo {
                code: error.code,
                message: error.message,
                category: error.category,
                severity: error.severity,
                retryable: error.retryable,
                retry_after_ms: error.retry_after_ms,
                attributes: text(error.attributes),
                details: text(error.details),
            }),
            wire::TaskOutcome::Suspended(wakes) => {
                tasks::TaskOutcome::Suspended(wakes.into_iter().map(wit_wake).collect())
            }
            wire::TaskOutcome::Cancelled => tasks::TaskOutcome::Cancelled,
            wire::TaskOutcome::TimedOut => tasks::TaskOutcome::TimedOut,
            wire::TaskOutcome::Trapped(message) => tasks::TaskOutcome::Trapped(message),
        }
    }

    fn text(value: Option<serde_json::Value>) -> Option<String> {
        value.map(|value| match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        })
    }

    fn notice(notice: wire::LifecycleNotice) -> signals::LifecycleNotice {
        signals::LifecycleNotice {
            signal_type: notice.signal_type,
            command_id: notice.command_id,
            checkpoint_id: notice.checkpoint_id,
        }
    }

    fn input_read(read: wire::InputRead) -> inputs::InputRead {
        match read {
            wire::InputRead::Open => inputs::InputRead::Open,
            wire::InputRead::Accepted {
                value,
                note,
                answered_by,
                accepted_at,
            } => inputs::InputRead::Accepted(inputs::InputAccepted {
                value: json_bytes(&value),
                note,
                answered_by: answered_by.map(|actor| inputs::InputActor {
                    id: actor.id,
                    name: actor.name,
                    email: actor.email,
                }),
                accepted_at,
            }),
            wire::InputRead::Closed { reason } => inputs::InputRead::Closed(reason),
        }
    }

    struct Api;

    impl run::Guest for Api {
        async fn info() -> Result<run::RunInfo, ApiError> {
            let info = sdk::run_info().await.map_err(api_error)?;
            Ok(run::RunInfo {
                instance_id: info.instance_id,
                tenant_id: info.tenant_id,
                workflow_id: info.workflow_id,
                version: info.version,
                attempt: info.attempt,
                launch_kind: info.launch_kind,
                debug: info.debug,
                dry_run: info.dry_run,
                deadline_ms: info.deadline_ms,
                api_version: info.api_version,
                capability_id: info.capability_id,
            })
        }

        async fn input() -> Result<Vec<u8>, ApiError> {
            sdk::input().await.map_err(api_error)
        }

        async fn dry_run_answer(call: Vec<u8>) -> Result<Vec<u8>, ApiError> {
            sdk::dry_run_answer(call).await.map_err(api_error)
        }

        async fn post_outcome(outcome: run::Outcome) -> Result<(), ApiError> {
            let outcome = match outcome {
                run::Outcome::Completed(output) => wire::PostedOutcome::Completed(output),
                run::Outcome::Failed(error) => wire::PostedOutcome::Failed(wire::ErrorInfo {
                    code: error.code,
                    message: error.message,
                    category: error.category,
                    severity: error.severity,
                    retryable: error.retryable,
                    retry_after_ms: error.retry_after_ms,
                    attributes: json_text(error.attributes),
                    details: json_text(error.details),
                }),
                run::Outcome::Suspended(wakes) => {
                    wire::PostedOutcome::Suspended(wire::Suspension {
                        wakes: wakes.into_iter().map(wake).collect(),
                    })
                }
            };
            sdk::post_outcome(outcome).await.map_err(api_error)
        }
    }

    impl time::Guest for Api {
        async fn now_ms() -> Result<u64, ApiError> {
            sdk::now_ms().await.map_err(api_error)
        }

        async fn sleep(ms: u64) {
            sdk::sleep(ms).await;
        }
    }

    impl signals::Guest for Api {
        async fn ack_lifecycle(command_id: String, signal_type: String) -> Result<bool, ApiError> {
            sdk::ack_lifecycle_signal(&command_id, &signal_type)
                .await
                .map_err(api_error)
        }

        async fn await_cancel(wait_ms: u64) -> bool {
            sdk::await_cancel(wait_ms).await
        }
    }

    impl checkpoints::Guest for Api {
        async fn get(checkpoint_id: String) -> Result<Option<Vec<u8>>, ApiError> {
            sdk::get_checkpoint(&checkpoint_id).await.map_err(api_error)
        }

        async fn put(
            checkpoint_id: String,
            state: Vec<u8>,
        ) -> Result<checkpoints::CheckpointWritten, ApiError> {
            let written = sdk::checkpoint(&checkpoint_id, state)
                .await
                .map_err(api_error)?;
            Ok(checkpoints::CheckpointWritten {
                stored: written.stored,
                state: written.state,
                pending_signal: written.pending_signal.map(notice),
                custom_signal: written
                    .custom_signal
                    .map(|signal| signals::CustomSignalNotice {
                        signal_id: signal.signal_id,
                        checkpoint_id: signal.checkpoint_id,
                    }),
            })
        }
    }

    impl events::Guest for Api {
        async fn append(events: Vec<events::Event>) -> Result<(), ApiError> {
            let events = events
                .into_iter()
                .map(|event| {
                    Ok(wire::Event {
                        kind: event.kind,
                        payload: json(&event.payload, "an event payload").map_err(invalid)?,
                    })
                })
                .collect::<Result<Vec<_>, ApiError>>()?;
            sdk::emit_events(&events).await.map_err(api_error)
        }
    }

    impl inputs::Guest for Api {
        async fn register(descriptor: Vec<u8>, deadline_ms: Option<u64>) -> Result<(), ApiError> {
            let descriptor = object(&descriptor, "an input descriptor")?;
            sdk::register_input(&descriptor, deadline_ms)
                .await
                .map_err(api_error)
        }

        async fn poll(signal_id: String, wait_ms: u64) -> Result<inputs::InputRead, ApiError> {
            sdk::poll_input(&signal_id, wait_ms)
                .await
                .map(input_read)
                .map_err(api_error)
        }

        async fn close(signal_id: String) -> Result<inputs::InputRead, ApiError> {
            sdk::close_input(&signal_id)
                .await
                .map(input_read)
                .map_err(api_error)
        }
    }

    impl waits::Guest for Api {
        async fn register(key: String, request: Vec<u8>) -> Result<Vec<u8>, ApiError> {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Request {
                instance_ids: Vec<String>,
                mode: String,
                #[serde(default)]
                deadline_ms: Option<u64>,
            }
            let request: Request = serde_json::from_slice(&request)
                .map_err(|e| invalid(format!("a wait request: {e}")))?;
            sdk::register_wait(
                &key,
                &request.instance_ids,
                &request.mode,
                request.deadline_ms,
            )
            .await
            .map(|read| json_bytes(&read))
            .map_err(api_error)
        }

        async fn release(key: String) -> Result<(), ApiError> {
            sdk::release_wait(&key).await.map_err(api_error)
        }
    }

    impl state::Guest for Api {
        async fn set(key: String, patch: Vec<u8>) -> Result<(), ApiError> {
            let patch = object(&patch, "a state patch")?;
            sdk::set_state(&key, &patch).await.map_err(api_error)
        }

        async fn get(key: String) -> Result<Vec<u8>, ApiError> {
            sdk::get_state(&key)
                .await
                .map(|state| json_bytes(&serde_json::Value::Object(state)))
                .map_err(api_error)
        }
    }

    impl operations::Guest for Api {
        async fn enter(
            checkpoint_key: String,
            attempt: u32,
            load: bool,
        ) -> Result<operations::Entered, ApiError> {
            let (operation_id, continuation) = sdk::enter_operation(&checkpoint_key, attempt, load)
                .await
                .map_err(api_error)?;
            Ok(operations::Entered {
                operation_id,
                continuation,
            })
        }

        async fn suspend(
            operation_id: String,
            state: Vec<u8>,
            wakes: Vec<Wake>,
        ) -> Result<(), ApiError> {
            let wakes: Vec<_> = wakes.into_iter().map(wake).collect();
            sdk::suspend_operation(&operation_id, state, &wakes)
                .await
                .map_err(api_error)
        }

        async fn exit(operation_id: String, failed: bool) -> Result<(), ApiError> {
            sdk::exit_operation(&operation_id, failed)
                .await
                .map_err(api_error)
        }

        async fn release(operation_id: String) -> Result<(), ApiError> {
            sdk::release_operation(&operation_id)
                .await
                .map_err(api_error)
        }
    }

    impl connections::Guest for Api {
        async fn describe(connection_id: String) -> Result<Vec<u8>, ApiError> {
            sdk::describe_connection(&connection_id)
                .await
                .map(|descriptor| json_bytes(&descriptor))
                .map_err(api_error)
        }
    }

    impl tasks::Guest for Api {
        async fn start(
            binding: String,
            entry: tasks::Entry,
            input: Vec<u8>,
            context: tasks::InvocationContext,
        ) -> Result<String, ApiError> {
            let start = wire::TaskStart {
                binding,
                entry: match entry {
                    tasks::Entry::Capability(id) => wire::TaskEntry::Capability(id),
                    tasks::Entry::Workflow => wire::TaskEntry::Workflow,
                },
                context: wire::TaskContext {
                    path: context.path,
                    attempt: context.attempt,
                },
            };
            sdk::task_start(&start, input).await.map_err(api_error)
        }

        async fn outcome(
            task_id: String,
            wait_ms: u64,
        ) -> Result<Option<tasks::TaskOutcome>, ApiError> {
            Ok(sdk::task_outcome(&task_id, wait_ms)
                .await
                .map_err(api_error)?
                .map(task_outcome))
        }

        async fn release(task_id: String) -> Result<(), ApiError> {
            sdk::task_release(&task_id).await.map_err(api_error)
        }
    }

    crate::bindings::export!(Api with_types_in crate::bindings);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_failures_become_the_envelope() {
        let error = runtara_workflow_api::ApiError::domain(
            "not-child",
            runtara_workflow_api::ErrorCode::Denied,
            "no",
        )
        .with_details(serde_json::json!({"x": 1}));
        let (code, message, _, details) = envelope(runtara_workflow_sdk::Error::Api(error));
        assert_eq!((code.as_str(), message.as_str()), ("not-child", "no"));
        assert_eq!(details.as_deref(), Some(r#"{"x":1}"#));
        let (code, ..) = envelope(runtara_workflow_sdk::Error::Transport("down".into()));
        assert_eq!(code, "unavailable");
        assert!(json(b"{", "a request").is_err());
        assert_eq!(
            json_text(Some("plain".into())),
            Some(serde_json::json!("plain"))
        );
    }
}
