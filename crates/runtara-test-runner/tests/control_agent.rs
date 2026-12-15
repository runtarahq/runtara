// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The real control agent on the runner, against a fake control service: the
//! reads map the WIT records to their JSON outputs, errors surface as
//! `CONTROL_*` codes, and a test invocation has the tenant but no calling
//! run. Needs the components (`scripts/build-agent-components.sh`) and `cargo
//! build -p runtara-run`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runtara_component_host::control_host::*;
use runtara_test_runner::capability::{Call, Tested};
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::{Value, json};

#[derive(Default)]
struct FakeControl {
    calls: Mutex<Vec<(String, ControlAuthority)>>,
}

impl FakeControl {
    fn record(&self, name: &str, authority: &ControlAuthority) {
        self.calls
            .lock()
            .unwrap()
            .push((name.into(), authority.clone()));
    }
}

fn summary(id: &str) -> InstanceSummary {
    InstanceSummary {
        instance_id: id.into(),
        workflow_id: "wf-1".into(),
        version: Some(3),
        run_label: Some("label".into()),
        parent_instance_id: None,
        status: InstanceStatus::Suspended,
        suspension_reason: Some(SuspensionReason::WaitingSignal),
        termination_reason: None,
        created_at_ms: 1_000,
        started_at_ms: Some(2_000),
        finished_at_ms: None,
    }
}

#[async_trait::async_trait]
impl ControlHost for FakeControl {
    async fn get(
        &self,
        authority: &ControlAuthority,
        instance_id: String,
    ) -> Result<InstanceDetail, ControlError> {
        self.record("get", authority);
        if instance_id == "missing" {
            return Err(ControlError::new(ControlErrorCode::NotFound, "no such run"));
        }
        Ok(InstanceDetail {
            instance: InstanceSummary {
                status: InstanceStatus::Completed,
                suspension_reason: None,
                termination_reason: Some("completed".into()),
                finished_at_ms: Some(3_000),
                ..summary(&instance_id)
            },
            terminal: TerminalResult {
                output: Some(br#"{"total":42}"#.to_vec()),
                output_bytes: Some(12),
                output_omitted: false,
                error: None,
                error_omitted: false,
            },
        })
    }

    async fn get_state(
        &self,
        authority: &ControlAuthority,
        instance_id: String,
    ) -> Result<StateRead, ControlError> {
        self.record("get-state", authority);
        Ok(StateRead {
            instance: summary(&instance_id),
            state: Some(br#"{"stage":"approval"}"#.to_vec()),
            state_updated_at_ms: Some(2_500),
        })
    }

    async fn query(
        &self,
        authority: &ControlAuthority,
        request: QueryRequest,
    ) -> Result<InstancePage, ControlError> {
        self.record("query", authority);
        if let Some(state) = &request.state {
            // State filters travel to the host as the JSON array given.
            let filters: Value = serde_json::from_slice(state).unwrap();
            assert_eq!(
                filters,
                json!([{"field": "stage", "op": "eq", "value": "approval"}])
            );
            return Ok(InstancePage {
                items: vec![summary("a")],
                total: 1,
                next_page_token: None,
            });
        }
        if matches!(request.parent, Some(ParentFilter::Caller)) && authority.caller.is_none() {
            return Err(ControlError::new(
                ControlErrorCode::RequiresInstance,
                "needs a calling run",
            ));
        }
        assert_eq!(request.statuses, vec![InstanceStatus::Suspended]);
        assert_eq!(request.sort_by, SortField::FinishedAt);
        assert_eq!(request.order, SortOrder::Ascending);
        assert_eq!(request.page_size, 2);
        Ok(InstancePage {
            items: vec![summary("a"), summary("b")],
            total: 5,
            next_page_token: Some("2".into()),
        })
    }

    async fn list_pending_signals(
        &self,
        authority: &ControlAuthority,
        request: PendingSignalsRequest,
    ) -> Result<PendingSignalPage, ControlError> {
        self.record("list-pending-signals", authority);
        assert_eq!(request.scope, SignalScope::Workflow("wf-1".into()));
        assert_eq!(request.signal_id.as_deref(), Some("approve"));
        Ok(PendingSignalPage {
            items: vec![PendingSignal {
                instance_id: "a".into(),
                workflow_id: "wf-1".into(),
                signal_id: "approve".into(),
                request_id: "req-1".into(),
                action_key: Some("finance".into()),
                response_schema: Some(br#"{"type":"object"}"#.to_vec()),
                context: Some(br#"{"stepName":"Approve"}"#.to_vec()),
                requested_at_ms: 4_000,
                deadline_ms: None,
            }],
            next_page_token: None,
        })
    }

    async fn send_signal(
        &self,
        authority: &ControlAuthority,
        request: SendSignalRequest,
    ) -> Result<SendSignalResult, ControlError> {
        self.record("send-signal", authority);
        assert_eq!(
            serde_json::from_slice::<Value>(&request.payload).unwrap(),
            json!({"approved": true})
        );
        requires_run(authority)?;
        Ok(SendSignalResult {
            request_id: "req-1".into(),
            replayed: false,
        })
    }

    async fn cancel(
        &self,
        authority: &ControlAuthority,
        request: CancelRequest,
    ) -> Result<CommandResult, ControlError> {
        self.record("cancel", authority);
        assert_eq!(request.grace_ms, Some(0));
        requires_run(authority)?;
        Ok(command(request.instance_id))
    }

    async fn pause(
        &self,
        authority: &ControlAuthority,
        instance_id: String,
    ) -> Result<CommandResult, ControlError> {
        self.record("pause", authority);
        requires_run(authority)?;
        Ok(command(instance_id))
    }

    async fn resume(
        &self,
        authority: &ControlAuthority,
        instance_id: String,
    ) -> Result<CommandResult, ControlError> {
        self.record("resume", authority);
        requires_run(authority)?;
        Ok(command(instance_id))
    }
}

/// The service's own first checks, which a test invocation (a tenant, no
/// calling run) fails.
fn requires_run(authority: &ControlAuthority) -> Result<(), ControlError> {
    if authority.caller.is_none() {
        return Err(ControlError::new(
            ControlErrorCode::RequiresInstance,
            "needs a calling run",
        ));
    }
    Ok(())
}

fn command(instance_id: String) -> CommandResult {
    CommandResult {
        instance_id,
        outcome: CommandOutcome::Applied,
        replayed: false,
    }
}

struct Harness {
    runner: TestRunner,
    fake: Arc<FakeControl>,
}

fn components() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

async fn harness() -> Harness {
    let fake = Arc::new(FakeControl::default());
    let runner = TestRunner::start_with(
        Settings::default(),
        HostServices {
            control_host: Some(fake.clone()),
            ..HostServices::default()
        },
        None,
    )
    .await;
    Harness { runner, fake }
}

/// The outcome of a test of `capability`, as the server runs one of the
/// control agent: acting for the tenant.
struct Outcome(Tested);

impl Outcome {
    fn success(&self) -> bool {
        matches!(self.0, Tested::Returned(_))
    }
    fn output(self) -> Value {
        self.0.output()
    }
}

async fn test(harness: &Harness, capability: &str, input: Value) -> Outcome {
    Outcome(
        harness
            .runner
            .test_capability(
                &components(),
                "tenant-a",
                Call::new("control", capability, input).acting_for_tenant(),
            )
            .await,
    )
}

/// The error's code, wherever the failure names it.
fn code(outcome: &Outcome) -> String {
    match &outcome.0 {
        Tested::Failed { code, message } => {
            let text = format!("{code} {message}");
            text.split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
                .find(|word| word.starts_with("CONTROL_"))
                .unwrap_or(code)
                .to_owned()
        }
        Tested::Returned(output) => panic!("expected an error, got {output}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_map_wit_records_to_json_under_the_tenant_authority() {
    let harness = harness().await;
    let get = test(&harness, "get", json!({"instanceId": "run-7"})).await;
    assert!(get.success(), "{:?}", get.0);
    assert_eq!(
        get.output(),
        json!({
            "instance": {
                "instanceId": "run-7", "workflowId": "wf-1", "version": 3,
                "runLabel": "label", "parentInstanceId": null, "status": "completed",
                "suspensionReason": null, "terminationReason": "completed",
                "createdAtMs": 1000, "startedAtMs": 2000, "finishedAtMs": 3000
            },
            "output": {"total": 42}, "outputBytes": 12, "outputOmitted": false,
            "error": null, "errorOmitted": false
        })
    );

    let query = test(
        &harness,
        "query",
        json!({"statuses": ["suspended"], "sortBy": "finished_at", "order": "asc", "pageSize": 2}),
    )
    .await;
    let output = query.output();
    assert_eq!(output["total"], 5);
    assert_eq!(output["nextPageToken"], "2");
    assert_eq!(output["items"][1]["suspensionReason"], "waiting_signal");

    let signals = test(
        &harness,
        "list-pending-signals",
        json!({"workflowId": "wf-1", "signalId": "approve"}),
    )
    .await;
    let output = signals.output();
    assert_eq!(output["items"][0]["actionKey"], "finance");
    assert_eq!(
        output["items"][0]["responseSchema"],
        json!({"type": "object"})
    );
    assert_eq!(output["items"][0]["context"]["stepName"], "Approve");
    assert!(output["nextPageToken"].is_null());

    let state = test(&harness, "get-state", json!({"instanceId": "run-8"})).await;
    assert!(state.success(), "{:?}", state.0);
    let output = state.output();
    assert_eq!(output["instance"]["instanceId"], "run-8");
    assert_eq!(output["instance"]["version"], 3);
    assert_eq!(output["state"], json!({"stage": "approval"}));
    assert_eq!(output["stateUpdatedAtMs"], 2500);

    let filtered = test(
        &harness,
        "query",
        json!({"state": [{"field": "stage", "op": "eq", "value": "approval"}]}),
    )
    .await;
    assert!(filtered.success(), "{:?}", filtered.0);
    assert_eq!(filtered.output()["total"], 1);

    let calls = harness.fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls.iter().all(|(_, authority)| authority
        == &ControlAuthority {
            tenant: "tenant-a".into(),
            caller: None,
            operation: None,
            permissions: Default::default(),
        }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errors_surface_as_control_codes() {
    let harness = harness().await;
    assert_eq!(
        code(&test(&harness, "get", json!({"instanceId": "missing"})).await),
        "CONTROL_NOT_FOUND"
    );
    assert_eq!(
        code(&test(&harness, "get", json!({"instanceId": " "})).await),
        "CONTROL_INVALID"
    );
    assert_eq!(
        code(&test(&harness, "query", json!({"statuses": ["done"]})).await),
        "CONTROL_INVALID"
    );
    assert_eq!(
        code(&test(&harness, "query", json!({"callerChildren": true})).await),
        "CONTROL_REQUIRES_INSTANCE"
    );
}

/// The mutations validate their arguments before the host, and reach the
/// service with the tenant but no calling run in a test invocation, which
/// the service refuses with `requires-instance`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mutations_validate_then_need_a_run() {
    let harness = harness().await;
    for (capability, input) in [
        (
            "send-signal",
            json!({"instanceId": "", "signalId": "approve"}),
        ),
        (
            "cancel",
            json!({"instanceId": "child", "graceMs": 3_600_001}),
        ),
        ("pause", json!({"instanceId": " "})),
        ("resume", json!({"instanceId": ""})),
    ] {
        assert_eq!(
            code(&test(&harness, capability, input).await),
            "CONTROL_INVALID",
            "{capability}"
        );
    }
    assert!(
        harness.fake.calls.lock().unwrap().is_empty(),
        "invalid arguments never reach the host"
    );
    for (capability, input) in [
        (
            "send-signal",
            json!({"instanceId": "child", "signalId": "approve", "actionKey": "finance",
                "payload": {"approved": true}}),
        ),
        ("cancel", json!({"instanceId": "child", "graceMs": 0})),
        ("pause", json!({"instanceId": "child"})),
        ("resume", json!({"instanceId": "child"})),
    ] {
        assert_eq!(
            code(&test(&harness, capability, input).await),
            "CONTROL_REQUIRES_INSTANCE",
            "{capability}"
        );
    }
    let calls = harness.fake.calls.lock().unwrap();
    let names: Vec<_> = calls.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["send-signal", "cancel", "pause", "resume"]);
    // A mutation made from a workflow is operation-scoped (its call site's
    // operation); a test has the tenant and no calling run.
    assert!(
        calls
            .iter()
            .all(|(_, authority)| authority.tenant == "tenant-a" && authority.caller.is_none()),
        "{calls:?}"
    );
}
