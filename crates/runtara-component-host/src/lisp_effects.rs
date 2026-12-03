// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's host for a workflow compiled by the Runtara Lisp compiler
//! ([`crate::lisp_module`]): its effects answered, its checkpoints kept and
//! its steps reported, by the services every run is served.
//!
//! The compiled workflow knows an effect only as an import it calls with the
//! effect's inputs and the call's options. Everything else a call needs is
//! done here, on the host: finding the agent, attaching the connection named
//! in the options, bounding the call by its time limit, keeping what a delay
//! must remember across launches.
//!
//! The services are the workflow API's own ([`WorkflowApiBackend`]), reached
//! in this process with the run's binding. A component workflow reaches the
//! same ones over `runtara:api`; nothing here is a second implementation of
//! a checkpoint, a signal or the run's state.
//!
//! Two kinds of effect:
//!
//! - **`runtara.core/<member>`**: what the engine itself does for a workflow
//!   (a delay, a log line, the clock, a random value, the run's state).
//! - **`<agent>/<capability>`**: a capability of an agent, called in a store
//!   of its own ([`AgentCalls`]) and served the workflow API as this run.
//!
//! An effect's answer is recorded by the module's durable plug, so on a
//! relaunch a call that was answered is not asked again. A call that was not
//! (it answered "not yet") is asked again, and must then know what it began:
//! that is what [`EffectCall::key`] is for.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use runtara_workflow_api::server::WorkflowApiBackend;
use runtara_workflow_api::{Binding, Event};
use serde_json::{Value, json};

use crate::dispatcher::{AgentEnded, ComponentDispatcherService, ResolvedConnection, RunLaunch};
use crate::lifecycle::WorkflowWake;
use crate::lisp_module::{EffectAnswer, EffectCall, ModuleHost, StepEvent, StepEventKind};
use crate::{ErrorInfo, TestCapabilityRequest};

/// The namespace of the effects the engine itself answers.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// A delay shorter than this is waited out inside the launch; a longer one
/// suspends the run until it is due.
pub const IN_LAUNCH_DELAY_MS: u64 = 1_000;

/// Calls an agent's capability for a workflow's run.
#[async_trait::async_trait]
pub trait AgentCalls: Send + Sync {
    /// Whether `agent` is an agent this host has.
    fn has_agent(&self, agent: &str) -> bool;

    async fn call(&self, call: AgentCall<'_>) -> Result<AgentEnded, String>;
}

/// One call of an agent's capability.
pub struct AgentCall<'a> {
    /// The run the call is made for.
    pub run: &'a RunLaunch,
    pub agent: &'a str,
    pub capability: &'a str,
    pub input: Value,
    /// The id of the connection the call uses.
    pub connection: Option<String>,
    /// What the host's connection service says of that connection: which
    /// integration it is of, and nothing secret. `None` where the host has
    /// no such service; the agent is then given the id alone.
    pub described: Option<Value>,
    pub timeout: Duration,
}

/// `input` with the connection an agent is to use: its id, and what the
/// host's connection service says of it under `_connection`, as a workflow
/// that is a component gives an agent its connection. An agent that serves
/// several integrations reads which one from there. No parameter of the
/// connection is passed: the host's outbound service attaches its secrets.
fn connection_input(mut input: Value, connection_id: &str, mut described: Value) -> Value {
    if let Value::Object(descriptor) = &mut described {
        // The connection service speaks camelCase; an agent reads snake_case.
        for (snake_case, camel_case) in [
            ("connection_id", "connectionId"),
            ("integration_id", "integrationId"),
            ("connection_subtype", "connectionSubtype"),
        ] {
            if !descriptor.contains_key(snake_case)
                && let Some(value) = descriptor.remove(camel_case)
            {
                descriptor.insert(snake_case.to_string(), value);
            }
        }
        descriptor.insert("connection_id".to_string(), json!(connection_id));
        descriptor.insert("parameters".to_string(), json!({}));
    }
    if let Value::Object(fields) = &mut input {
        fields.insert("connection_id".to_string(), json!(connection_id));
        fields.insert("_connection".to_string(), described);
    }
    input
}

#[async_trait::async_trait]
impl AgentCalls for ComponentDispatcherService {
    fn has_agent(&self, agent: &str) -> bool {
        ComponentDispatcherService::has_agent(self, agent)
    }

    async fn call(&self, call: AgentCall<'_>) -> Result<AgentEnded, String> {
        let (input, connection) = match (call.connection, call.described) {
            // The connection as the host's connection service describes it.
            (Some(connection_id), Some(described @ Value::Object(_))) => (
                connection_input(call.input, &connection_id, described),
                None,
            ),
            // An agent is given a connection's id and nothing of it: the
            // host's outbound service resolves it for the tenant.
            (connection, _) => (
                call.input,
                connection.map(|connection_id| ResolvedConnection {
                    connection_id,
                    integration_id: String::new(),
                    connection_subtype: None,
                    parameters: json!({}),
                    rate_limit_config: None,
                }),
            ),
        };
        let request = TestCapabilityRequest {
            tenant_id: call.run.binding.tenant_id.clone(),
            agent_id: call.agent.to_string(),
            capability_id: call.capability.to_string(),
            input,
            connection,
        };
        self.invoke_agent_for(&request, call.timeout, Some(call.run))
            .await
            .map(|invocation| invocation.ended)
            .map_err(|error| format!("{error:#}"))
    }
}

/// Runtara's host for one run of a compiled workflow.
pub struct RuntaraModuleHost {
    api: Arc<dyn WorkflowApiBackend>,
    run: RunLaunch,
    agents: Arc<dyn AgentCalls>,
    /// How long an agent call has when its options name no time limit.
    default_agent_timeout: Duration,
    /// Whether the run's steps are reported.
    debug: bool,
    /// A pause or a cancel was acted on: the run is to stop at its next call.
    stopping: AtomicBool,
}

/// An error as a workflow sees one.
fn error(code: &str, message: impl Into<String>, category: &str) -> EffectAnswer {
    EffectAnswer::Error(json!({
        "code": code,
        "message": message.into(),
        "category": category,
        "severity": "error",
        "retryable": false,
    }))
}

/// A wait for other runs that the host refused, as the step's error: the
/// host's reason in the code, `INSTANCE_WAIT_NOT_FOUND` for a run that does
/// not exist, `INSTANCE_WAIT_NOT_CHILD` for one that is not the caller's, and
/// the reason itself in `attributes.wait_error`. Only `unavailable` may be
/// tried again.
fn instance_wait_refused(step_id: &str, refused: &runtara_workflow_api::ApiError) -> Value {
    let code = refused.code.as_str();
    let reason = if !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
    {
        code
    } else {
        "failed"
    };
    let transient = reason == "unavailable";
    let mut error = json!({
        "code": format!("INSTANCE_WAIT_{}", reason.to_ascii_uppercase().replace('-', "_")),
        "message": format!("WaitForInstances step '{step_id}': {}", refused.message),
        "category": if transient { "transient" } else { "permanent" },
        "severity": "error",
        "retryable": transient,
        "attributes": {"wait_error": reason},
    });
    if let Some(after) = refused.retry_after_ms {
        error["retryAfterMs"] = json!(after);
    }
    error
}

/// The host could not do what the effect needs: not the workflow's fault,
/// and not something another attempt is known to fix.
fn host_failure(what: &str, reason: impl std::fmt::Display) -> EffectAnswer {
    error("HOST_ERROR", format!("{what}: {reason}"), "transient")
}

/// An agent's error as a workflow sees it, with the call it came from.
fn agent_error(info: ErrorInfo, agent: &str, capability: &str) -> Value {
    let mut error = json!({
        "code": info.code,
        "message": info.message,
        "category": info.category,
        "severity": info.severity,
        "retryable": info.retryable,
        "agentId": agent,
        "capabilityId": capability,
    });
    if let Some(after) = info.retry_after_ms {
        error["retryAfterMs"] = json!(after);
    }
    if let Some(attributes) = info.attributes.as_deref()
        && let Ok(attributes) = serde_json::from_str::<Value>(attributes)
    {
        error["attributes"] = attributes;
    }
    error
}

/// Random bits from the host's source: a version 4 UUID has 122 of them, and
/// mixing its halves leaves none of its six fixed bits in place.
fn random_bits() -> u128 {
    let bits = uuid::Uuid::new_v4().as_u128();
    bits ^ bits.rotate_left(64)
}

impl RuntaraModuleHost {
    /// The host of a run served the workflow API as `run`.
    pub fn new(run: RunLaunch, agents: Arc<dyn AgentCalls>, debug: bool) -> Self {
        Self {
            api: run.launches.backend(),
            run,
            agents,
            default_agent_timeout: Duration::from_millis(runtara_dsl::DEFAULT_STEP_TIMEOUT_MS),
            debug,
            stopping: AtomicBool::new(false),
        }
    }

    fn binding(&self) -> &Binding {
        &self.run.binding
    }

    async fn now(&self) -> Result<u64, EffectAnswer> {
        self.api
            .now_ms(self.binding())
            .await
            .map_err(|error| host_failure("the clock could not be read", error))
    }

    /// What the host's connection service says of `connection_id`, for the
    /// agent that is to use it; `None` where the host has no such service.
    async fn described(&self, connection_id: &str) -> Result<Option<Value>, EffectAnswer> {
        match self
            .api
            .describe_connection(self.binding(), connection_id)
            .await
        {
            Ok(described) => serde_json::from_slice(&described)
                .map(Some)
                .map_err(|error| host_failure("a connection's description is not JSON", error)),
            Err(refused) if refused.code == runtara_workflow_api::ErrorCode::Unavailable => {
                Ok(None)
            }
            Err(refused) => Err(error(
                "CONNECTION_NOT_RESOLVED",
                format!("the connection `{connection_id}` could not be resolved: {refused}"),
                "permanent",
            )),
        }
    }

    /// The canonical key of a state step: what the state service takes as
    /// the identity of a write, the same on every replay of the same pass.
    fn state_key(&self, kind: &str, call: &EffectCall) -> String {
        let step = call
            .step
            .as_ref()
            .map(|step| step.step_id.as_str())
            .unwrap_or("state");
        let tuple = json!([kind, "", [], call.path, [[], step]]);
        format!("{}{tuple}", crate::run_state_host::DURABLE_KEY_V2_PREFIX)
    }

    /// `(wf/delay ms)`: nothing, once `ms` have passed since the call was
    /// first made. When the delay is due is kept with the run, so a relaunch
    /// waits out what is left and not the whole delay again.
    async fn delay(&self, call: &EffectCall) -> EffectAnswer {
        let Some(ms) = call.input["durationMs"].as_u64() else {
            return error(
                "DELAY_INVALID_DURATION",
                format!(
                    "a delay takes a whole number of milliseconds, and was given {}",
                    call.input["durationMs"]
                ),
                "permanent",
            );
        };
        let now = match self.now().await {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        let key = call.key("delay");
        let due = match self.api.get_checkpoint(self.binding(), &key).await {
            Ok(Some(bytes)) => match serde_json::from_slice::<u64>(&bytes) {
                Ok(due) => due,
                Err(error) => return host_failure("a delay's record is unreadable", error),
            },
            Ok(None) => {
                let due = now.saturating_add(ms);
                if ms >= IN_LAUNCH_DELAY_MS
                    && let Err(error) = self
                        .checkpoint_put(&key, due.to_string().into_bytes())
                        .await
                {
                    return host_failure("a delay could not be recorded", error);
                }
                due
            }
            Err(error) => return host_failure("a delay's record could not be read", error),
        };
        let left = due.saturating_sub(now);
        if left == 0 {
            return EffectAnswer::Value(Value::Null);
        }
        if left < IN_LAUNCH_DELAY_MS {
            return match self.api.sleep(self.binding(), left).await {
                Ok(()) => EffectAnswer::Value(Value::Null),
                Err(error) => host_failure("a delay could not be waited out", error),
            };
        }
        EffectAnswer::NotYet(vec![WorkflowWake::At(due)])
    }

    async fn event(&self, kind: &str, payload: Value) -> Result<(), String> {
        self.api
            .append_events(
                self.binding(),
                vec![Event {
                    kind: kind.to_string(),
                    payload,
                }],
            )
            .await
            .map_err(|error| error.to_string())
    }

    /// `(wf/log level message {:context ...})`: a log event of the run's.
    async fn log(&self, call: &EffectCall) -> EffectAnswer {
        let level = match call.input["level"].as_str() {
            // The host's levels are those of its log, where a warning is `warn`.
            Some("warning") => "warn",
            Some(level) => level,
            None => "info",
        };
        let now = match self.now().await {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        let step = call.step.as_ref();
        let (scope, parent_scope) = step.map_or((None, None), |s| s.scopes(&call.path));
        let payload = json!({
            "step_id": step.map(|s| s.step_id.as_str()),
            "step_name": step.and_then(|s| s.name.as_deref()).unwrap_or("Unnamed"),
            "step_type": "Log",
            "scope_id": scope,
            "parent_scope_id": parent_scope,
            "level": level,
            "message": match &call.input["message"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            "context": call.options.get("context").cloned().unwrap_or(Value::Null),
            "loop_indices": call.path,
            "timestamp_ms": now,
        });
        match self.event("workflow_log", payload).await {
            Ok(()) => EffectAnswer::Value(Value::Null),
            Err(error) => host_failure("a log line could not be recorded", error),
        }
    }

    /// A value that differs between runs and is the same on every replay of
    /// one: the module's plug records it.
    async fn recorded_value(&self, member: &str, call: &EffectCall) -> EffectAnswer {
        match member {
            "now" => match self.now().await {
                Ok(now) => EffectAnswer::Value(json!(now)),
                Err(answer) => answer,
            },
            // 53 random bits make a float in [0, 1).
            "rand" => {
                EffectAnswer::Value(json!((random_bits() >> 75) as f64 / (1_u64 << 53) as f64))
            }
            "rand-int" => match call.input["n"].as_i64().filter(|n| *n > 0) {
                // 128 random bits over a bound of at most 63: no bias to speak of.
                Some(n) => EffectAnswer::Value(json!((random_bits() % n as u128) as i64)),
                None => error(
                    "RAND_INT_INVALID_BOUND",
                    format!(
                        "a random integer takes a bound above zero, and was given {}",
                        call.input["n"]
                    ),
                    "permanent",
                ),
            },
            _ => EffectAnswer::Value(json!(uuid::Uuid::new_v4().to_string())),
        }
    }

    /// `(wf/set-state patch)`: merge `patch` into the run's state, once.
    async fn set_state(&self, call: &EffectCall) -> EffectAnswer {
        let Value::Object(patch) = &call.input["patch"] else {
            return error(
                "STATE_INVALID_PATCH",
                format!(
                    "a state patch is a map, and was given {}",
                    call.input["patch"]
                ),
                "permanent",
            );
        };
        match self
            .api
            .set_state(
                self.binding(),
                &self.state_key("state", call),
                patch.clone(),
            )
            .await
        {
            Ok(()) => EffectAnswer::Value(Value::Null),
            Err(refused) => error("STATE_WRITE_REFUSED", refused.to_string(), "permanent"),
        }
    }

    /// `(wf/get-state)`: the run's state as it is now. The plug records it,
    /// so a replay reads what the first pass read.
    async fn get_state(&self, call: &EffectCall) -> EffectAnswer {
        match self
            .api
            .get_state(self.binding(), &self.state_key("state-read", call))
            .await
        {
            Ok(state) => EffectAnswer::Value(Value::Object(state)),
            Err(refused) => error("STATE_READ_REFUSED", refused.to_string(), "permanent"),
        }
    }

    /// A canonical key of the run for a step's wait: the same on every
    /// launch, and another's on every pass of a loop.
    fn wait_key(&self, kind: &str, call: &EffectCall, with_instance: bool) -> String {
        let step = call
            .step
            .as_ref()
            .map(|step| step.step_id.as_str())
            .unwrap_or("wait");
        let position = if with_instance {
            json!([[], step, self.binding().instance_id])
        } else {
            json!([[], step])
        };
        let tuple = json!([kind, "", [], call.path, position]);
        format!("{}{tuple}", crate::run_state_host::DURABLE_KEY_V2_PREFIX)
    }

    /// When a wait that takes `timeout` milliseconds ends, fixed when the
    /// call is first made and kept with the run: `(deadline, first)`, where
    /// `first` says this launch is the one that fixed it.
    async fn wait_deadline(
        &self,
        call: &EffectCall,
        timeout: &Value,
    ) -> Result<(Option<u64>, bool), EffectAnswer> {
        let timeout = match timeout {
            Value::Null => None,
            other => Some(other.as_u64().ok_or_else(|| {
                error(
                    "WAIT_INVALID_TIMEOUT",
                    format!(
                        "a wait's timeout is a whole number of milliseconds, and was given {other}"
                    ),
                    "permanent",
                )
            })?),
        };
        let key = call.key("wait");
        match self.api.get_checkpoint(self.binding(), &key).await {
            Ok(Some(bytes)) => serde_json::from_slice::<Option<u64>>(&bytes)
                .map(|deadline| (deadline, false))
                .map_err(|error| host_failure("a wait's record is unreadable", error)),
            Ok(None) => {
                let deadline = match timeout {
                    Some(timeout) => Some(self.now().await?.saturating_add(timeout)),
                    None => None,
                };
                self.checkpoint_put(&key, json!(deadline).to_string().into_bytes())
                    .await
                    .map_err(|error| host_failure("a wait could not be recorded", error))?;
                Ok((deadline, true))
            }
            Err(error) => Err(host_failure("a wait's record could not be read", error)),
        }
    }

    /// Make a wait's request, once: the id someone answers it under, and
    /// when it ends. A relaunch finds the request made.
    async fn wait_request(&self, call: &EffectCall) -> Result<(String, Option<u64>), EffectAnswer> {
        let signal_id = self.wait_key("wait", call, true);
        let (deadline, first) = self.wait_deadline(call, &call.input["timeout-ms"]).await?;
        if first {
            let step = call.step.as_ref();
            let action = &call.input["action"];
            let descriptor = json!({
                "type": "external_input_requested",
                "signal_id": signal_id,
                "step_id": step.map(|s| s.step_id.as_str()).unwrap_or("wait"),
                "step_name": step.and_then(|s| s.name.as_deref()).unwrap_or("Unnamed"),
                "response_schema": call.input["response-schema"],
                "action_key": action["key"],
                "correlation": action["correlation"],
                "context": action["context"],
                "warning": Value::Null,
                "assignee": Value::Null,
                "on_timeout": "fail",
                "timeout_ms": call.input["timeout-ms"],
            });
            self.api
                .register_input(
                    self.binding(),
                    descriptor.to_string().into_bytes(),
                    deadline,
                )
                .await
                .map_err(|refused| error("WAIT_REFUSED", refused.to_string(), "permanent"))?;
        }
        Ok((signal_id, deadline))
    }

    /// `runtara.core/wait-request`: make a wait's request without waiting
    /// for its answer, and say how it is answered. A wait's `:on-wait` is
    /// given this before the run suspends.
    async fn open_wait(&self, call: &EffectCall) -> EffectAnswer {
        match self.wait_request(call).await {
            Ok((signal_id, deadline)) => EffectAnswer::Value(json!({
                "signalId": signal_id,
                "instanceId": self.binding().instance_id,
                "deadlineMs": deadline,
            })),
            Err(answer) => answer,
        }
    }

    /// `(wf/wait-for-signal {:timeout-ms .. :response-schema .. :action ..})`:
    /// the response someone gives to this request, once it is given. Until
    /// then the run suspends on the request.
    async fn wait_for_signal(&self, call: &EffectCall) -> EffectAnswer {
        let (signal_id, deadline) = match self.wait_request(call).await {
            Ok(request) => request,
            Err(answer) => return answer,
        };
        let step_id = call
            .step
            .as_ref()
            .map(|s| s.step_id.as_str())
            .unwrap_or("wait");
        let closed = |reason: &str, timed_out: bool| {
            let (code, category) = match reason {
                _ if timed_out => ("WAIT_TIMEOUT", "timeout"),
                "expired" => ("WAIT_TIMEOUT", "timeout"),
                "abandoned" => ("WAIT_ABANDONED", "permanent"),
                _ => ("WAIT_CLOSED", "permanent"),
            };
            EffectAnswer::Error(json!({
                "code": code,
                "message": format!("the wait `{step_id}` for `{signal_id}` closed: {reason}"),
                "category": category,
                "severity": "error",
                "retryable": false,
            }))
        };
        use runtara_workflow_api::InputRead;
        match self.api.poll_input(self.binding(), &signal_id).await {
            Ok(InputRead::Accepted { value }) => EffectAnswer::Value(value),
            Ok(InputRead::Closed { reason }) => closed(&reason, false),
            Ok(InputRead::Open) => {
                // Still open past its deadline: the run closes it. An answer
                // that arrived first wins, and is the wait's value.
                let overdue = match deadline {
                    Some(deadline) => match self.now().await {
                        Ok(now) => now >= deadline,
                        Err(answer) => return answer,
                    },
                    None => false,
                };
                if !overdue {
                    return EffectAnswer::NotYet(vec![WorkflowWake::OnSignal(
                        crate::lifecycle::SignalWait {
                            checkpoint_id: signal_id,
                            deadline_ms: deadline,
                        },
                    )]);
                }
                match self.api.close_input(self.binding(), &signal_id).await {
                    Ok(InputRead::Accepted { value }) => EffectAnswer::Value(value),
                    Ok(InputRead::Closed { reason }) => closed(&reason, true),
                    Ok(InputRead::Open) => closed("expired", true),
                    Err(refused) => host_failure("a wait could not be closed", refused),
                }
            }
            Err(refused) => host_failure("a wait could not be read", refused),
        }
    }

    /// `(wf/wait-for-instances ids {:mode :any :deadline-ms ..})`: how the
    /// runs named ended, once all of them have, or any of them under
    /// `:mode :any`. Until then the run suspends on the wait.
    async fn wait_for_instances(&self, call: &EffectCall) -> EffectAnswer {
        let key = self.wait_key("wait-instances", call, false);
        let (deadline, _) = match self.wait_deadline(call, &call.options["deadline-ms"]).await {
            Ok(deadline) => deadline,
            Err(answer) => return answer,
        };
        // Registered on every pass: the host finds a wait it registered
        // before, and a pass after a refused or lost registration registers
        // the wait a poll would not find.
        let request = json!({
            "instanceIds": call.input["instanceIds"],
            "mode": call.options["mode"].as_str().unwrap_or("all"),
            "deadlineMs": deadline,
        });
        let read = self.api.register_wait(self.binding(), &key, request).await;
        let wait = match read {
            Ok(wait) => wait,
            Err(refused) => {
                let step_id = call
                    .step
                    .as_ref()
                    .map_or("wait", |step| step.step_id.as_str());
                return EffectAnswer::Error(instance_wait_refused(step_id, &refused));
            }
        };
        if wait["resolution"].is_null() {
            // The host names the wait by an id of its own, which is what
            // wakes the run.
            return match wait["waitId"].as_str().or_else(|| wait["id"].as_str()) {
                Some(id) => EffectAnswer::NotYet(vec![WorkflowWake::Instances(id.to_string())]),
                None => host_failure("a wait for runs has no id", wait),
            };
        }
        EffectAnswer::Value(wait)
    }

    async fn core(&self, member: &str, call: &EffectCall) -> EffectAnswer {
        match member {
            "delay" => self.delay(call).await,
            "log" => self.log(call).await,
            "now" | "rand" | "rand-int" | "random-uuid" => self.recorded_value(member, call).await,
            "set-state" => self.set_state(call).await,
            "get-state" => self.get_state(call).await,
            "wait-request" => self.open_wait(call).await,
            "wait-for-signal" => self.wait_for_signal(call).await,
            "wait-for-instances" => self.wait_for_instances(call).await,
            other => error(
                "EFFECT_NOT_SUPPORTED",
                format!("`{CORE_NAMESPACE}/{other}` is not answered by this host yet"),
                "permanent",
            ),
        }
    }

    async fn agent(&self, agent: &str, capability: &str, call: &EffectCall) -> EffectAnswer {
        if !self.agents.has_agent(agent) {
            return error(
                "AGENT_NOT_FOUND",
                format!("there is no agent `{agent}`"),
                "permanent",
            );
        }
        // The sooner of the call's own limit and the deadline it is under.
        let mut timeout = call.options["timeout-ms"]
            .as_u64()
            .map(Duration::from_millis)
            .unwrap_or(self.default_agent_timeout);
        if let Some(expiry) = call.expiry {
            let now = match self.now().await {
                Ok(now) => now,
                Err(answer) => return answer,
            };
            let left = Duration::from_millis((expiry.max(0) as u64).saturating_sub(now));
            if left.is_zero() {
                return error(
                    "STEP_TIMEOUT",
                    "the call's deadline had passed before it was made",
                    "transient",
                );
            }
            timeout = timeout.min(left);
        }
        let connection = call.options["connection"].as_str().map(str::to_string);
        let described = match &connection {
            Some(connection_id) => match self.described(connection_id).await {
                Ok(described) => described,
                Err(answer) => return answer,
            },
            None => None,
        };
        let ended = self
            .agents
            .call(AgentCall {
                run: &self.run,
                agent,
                capability,
                input: call.input.clone(),
                connection,
                described,
                timeout,
            })
            .await;
        match ended {
            Ok(AgentEnded::Completed(bytes)) => match serde_json::from_slice(&bytes) {
                Ok(value) => EffectAnswer::Value(value),
                Err(error) => host_failure("the agent's output is not JSON", error),
            },
            Ok(AgentEnded::Failed(info)) => {
                EffectAnswer::Error(agent_error(info, agent, capability))
            }
            Ok(AgentEnded::Suspended) => error(
                "AGENT_SUSPENSION_NOT_SUPPORTED",
                format!("`{agent}/{capability}` asked to be parked, which this host cannot do yet"),
                "permanent",
            ),
            Ok(AgentEnded::TimedOut) => EffectAnswer::Error(json!({
                "code": "STEP_TIMEOUT",
                "message": format!(
                    "`{agent}/{capability}` did not answer within {} ms",
                    timeout.as_millis()
                ),
                "category": "transient",
                "severity": "error",
                "retryable": true,
                "agentId": agent,
                "capabilityId": capability,
            })),
            Ok(AgentEnded::OutOfMemory { max_memory_bytes }) => error(
                "AGENT_OUT_OF_MEMORY",
                format!("`{agent}/{capability}` needed more than {max_memory_bytes} bytes"),
                "permanent",
            ),
            Err(reason) => host_failure("the agent could not be called", reason),
        }
    }
}

#[async_trait::async_trait]
impl ModuleHost for RuntaraModuleHost {
    async fn call(&self, call: EffectCall) -> EffectAnswer {
        // A pause or a cancel that was acted on stops the run here: it
        // suspends, to be launched again on resume.
        if self.stopping.load(Ordering::SeqCst) {
            return EffectAnswer::NotYet(vec![WorkflowWake::OnResume]);
        }
        let Some((namespace, member)) = call.effect.split_once('/') else {
            return error(
                "EFFECT_NOT_SUPPORTED",
                format!("`{}` names no effect", call.effect),
                "permanent",
            );
        };
        if namespace == CORE_NAMESPACE {
            self.core(member, &call).await
        } else {
            self.agent(namespace, member, &call).await
        }
    }

    async fn checkpoint_get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        self.api
            .get_checkpoint(self.binding(), key)
            .await
            .map_err(|error| error.to_string())
    }

    async fn checkpoint_put(&self, key: &str, value: Vec<u8>) -> Result<(), String> {
        let written = self
            .api
            .put_checkpoint(self.binding(), key, value)
            .await
            .map_err(|error| error.to_string())?;
        // A pause or a cancel waiting for the run is seen where it writes.
        if let Some(signal) = written.pending_signal
            && self
                .api
                .ack_lifecycle_signal(self.binding(), &signal.command_id, &signal.signal_type)
                .await
                .map_err(|error| error.to_string())?
        {
            self.stopping.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    async fn step_event(&self, event: StepEvent) -> Result<(), String> {
        if !self.debug {
            return Ok(());
        }
        let now = self
            .api
            .now_ms(self.binding())
            .await
            .map_err(|error| error.to_string())?;
        let (scope, parent_scope) = event.step.scopes(&event.path);
        let mut payload = json!({
            "step_id": event.step.step_id,
            "step_name": event.step.name,
            "step_type": event.step.kind,
            "scope_id": scope,
            "parent_scope_id": parent_scope,
            "loop_indices": event.path,
            "timestamp_ms": now,
        });
        let kind = match event.what {
            StepEventKind::Started => "step_debug_start",
            StepEventKind::Replayed => return Ok(()),
            StepEventKind::Finished => {
                payload["outputs"] = event.outcome.unwrap_or(Value::Null);
                "step_debug_end"
            }
            StepEventKind::Failed => {
                payload["outputs"] = json!({"_error": true, "error": event.outcome});
                "step_debug_end"
            }
        };
        self.event(kind, payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_given_its_connection_as_the_connection_service_describes_it() {
        let input = connection_input(
            json!({"prompt": "hi"}),
            "conn-1",
            json!({
                "connectionId": "conn-1",
                "integrationId": "openai_api_key",
                "connectionSubtype": "project",
                "parameters": {"api_key": "never passed on"},
            }),
        );
        assert_eq!(
            input,
            json!({
                "prompt": "hi",
                "connection_id": "conn-1",
                "_connection": {
                    "connection_id": "conn-1",
                    "integration_id": "openai_api_key",
                    "connection_subtype": "project",
                    "parameters": {},
                },
            })
        );
    }
}
