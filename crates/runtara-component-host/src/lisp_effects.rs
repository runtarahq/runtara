// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What answers the effects of a workflow compiled by the Runtara Lisp
//! compiler ([`crate::lisp_module`]).
//!
//! The compiled workflow knows an effect only as an import it calls with the
//! effect's inputs and the call's options. Everything else a call needs is
//! done here, on the host: finding the agent, attaching the connection named
//! in the options, bounding the call by its time limit, keeping what a delay
//! must remember across launches.
//!
//! Two kinds of effect:
//!
//! - **`runtara.core/<member>`**: what the engine itself does for a workflow
//!   (a delay, a log line, the clock, a random value).
//! - **`<agent>/<capability>`**: a capability of an agent, called in a store
//!   of its own ([`AgentCalls`]).
//!
//! An effect's answer is recorded by the module's durable plug, so on a
//! relaunch a call that was answered is not asked again. A call that was not
//! (it answered "not yet") is asked again, and must then know what it began:
//! that is what [`EffectCall::key`] is for.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::dispatcher::{AgentEnded, ComponentDispatcherService, ResolvedConnection};
use crate::lifecycle::WorkflowWake;
use crate::lisp_module::{EffectAnswer, EffectCall, EffectHost};
use crate::runtime_host::RuntimeHost;
use crate::{ErrorInfo, TestCapabilityRequest};

/// The namespace of the effects the engine itself answers.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// A delay shorter than this is waited out inside the launch; a longer one
/// suspends the run until it is due.
pub const IN_LAUNCH_DELAY_MS: u64 = 1_000;

/// Calls an agent's capability for a workflow.
#[async_trait::async_trait]
pub trait AgentCalls: Send + Sync {
    /// Whether `agent` is an agent this host has.
    fn has_agent(&self, agent: &str) -> bool;

    async fn call(
        &self,
        tenant: &str,
        agent: &str,
        capability: &str,
        input: Value,
        connection: Option<String>,
        timeout: Duration,
    ) -> Result<AgentEnded, String>;
}

#[async_trait::async_trait]
impl AgentCalls for ComponentDispatcherService {
    fn has_agent(&self, agent: &str) -> bool {
        ComponentDispatcherService::has_agent(self, agent)
    }

    async fn call(
        &self,
        tenant: &str,
        agent: &str,
        capability: &str,
        input: Value,
        connection: Option<String>,
        timeout: Duration,
    ) -> Result<AgentEnded, String> {
        let request = TestCapabilityRequest {
            tenant_id: tenant.to_string(),
            agent_id: agent.to_string(),
            capability_id: capability.to_string(),
            input,
            // An agent is given a connection's id and nothing of it: the
            // host's outbound service resolves it for the tenant.
            connection: connection.map(|connection_id| ResolvedConnection {
                connection_id,
                integration_id: String::new(),
                connection_subtype: None,
                parameters: json!({}),
                rate_limit_config: None,
            }),
        };
        self.invoke_agent(&request, timeout)
            .await
            .map(|invocation| invocation.ended)
            .map_err(|error| format!("{error:#}"))
    }
}

/// Runtara's answers to a workflow's effects, for one run.
pub struct RuntaraEffects {
    pub runtime: Arc<dyn RuntimeHost>,
    pub agents: Arc<dyn AgentCalls>,
    pub tenant_id: String,
    /// How long an agent call has when its options name no time limit.
    pub default_agent_timeout: Duration,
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
/// its six fixed bits are shifted or reduced away by both uses.
fn random_bits() -> u128 {
    let bits = uuid::Uuid::new_v4().as_u128();
    // Drop the version and variant nibbles' fixed bits by mixing the halves.
    bits ^ bits.rotate_left(64)
}

impl RuntaraEffects {
    fn now(&self) -> Result<u64, EffectAnswer> {
        self.runtime
            .now_ms()
            .map_err(|error| host_failure("the clock could not be read", error))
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
        let now = match self.now() {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        let key = call.key("delay");
        let due = match self.runtime.get_checkpoint(key.clone()).await {
            Ok(Some(bytes)) => match serde_json::from_slice::<u64>(&bytes) {
                Ok(due) => due,
                Err(error) => return host_failure("a delay's record is unreadable", error),
            },
            Ok(None) => {
                let due = now.saturating_add(ms);
                if ms >= IN_LAUNCH_DELAY_MS
                    && let Err(error) = self
                        .runtime
                        .checkpoint(key, due.to_string().into_bytes())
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
            if !self.runtime.virtual_sleep(left) {
                let _waiting = self.runtime.in_process_wait();
                tokio::time::sleep(Duration::from_millis(left)).await;
            }
            return EffectAnswer::Value(Value::Null);
        }
        EffectAnswer::NotYet(vec![WorkflowWake::At(due)])
    }

    /// `(wf/log level message context?)`: a log event of the run's.
    async fn log(&self, call: &EffectCall) -> EffectAnswer {
        let level = match call.input["level"].as_str() {
            // The host's levels are those of its log, where a warning is `warn`.
            Some("warning") => "warn",
            Some(level) => level,
            None => "info",
        };
        let now = match self.now() {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        let step = call.step.as_ref();
        let payload = json!({
            "step_id": step.map(|s| s.step_id.as_str()),
            "step_name": step.and_then(|s| s.name.as_deref()).unwrap_or("Unnamed"),
            "step_type": "Log",
            "level": level,
            "message": match &call.input["message"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            "context": call.options.get("context").cloned().unwrap_or(Value::Null),
            "loop_indices": call.path,
            "timestamp_ms": now,
        });
        match self
            .runtime
            .custom_event("workflow_log".into(), payload.to_string().into_bytes())
            .await
        {
            Ok(()) => EffectAnswer::Value(Value::Null),
            Err(error) => host_failure("a log line could not be recorded", error),
        }
    }

    /// A value that differs between runs and is the same on every replay of
    /// one: the module's plug records it.
    fn recorded_value(&self, member: &str, call: &EffectCall) -> EffectAnswer {
        match member {
            "now" => match self.now() {
                Ok(now) => EffectAnswer::Value(json!(now)),
                Err(answer) => answer,
            },
            // 53 random bits make a float in [0, 1).
            "rand" => {
                EffectAnswer::Value(json!((random_bits() >> 75) as f64 / (1_u64 << 53) as f64))
            }
            "rand-int" => match call.input["n"].as_i64().filter(|n| *n > 0) {
                // 122 random bits over a bound of at most 63: no bias to speak of.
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

    async fn core(&self, member: &str, call: &EffectCall) -> EffectAnswer {
        match member {
            "delay" => self.delay(call).await,
            "log" => self.log(call).await,
            "now" | "rand" | "rand-int" | "random-uuid" => self.recorded_value(member, call),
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
        let now = match self.now() {
            Ok(now) => now,
            Err(answer) => return answer,
        };
        // The sooner of the call's own limit and the deadline it is under.
        let mut timeout = call.options["timeout-ms"]
            .as_u64()
            .map(Duration::from_millis)
            .unwrap_or(self.default_agent_timeout);
        if let Some(expiry) = call.expiry {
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
        let ended = self
            .agents
            .call(
                &self.tenant_id,
                agent,
                capability,
                call.input.clone(),
                connection,
                timeout,
            )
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
impl EffectHost for RuntaraEffects {
    async fn call(&self, call: EffectCall) -> EffectAnswer {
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
}
