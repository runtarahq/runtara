// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's runtime module for a workflow compiled by the Runtara Lisp
//! compiler that becomes a component of the workflow's world.
//!
//! `runtara-lisp-module` is the runtime module of a workflow that stays a
//! core module and is run by a host that answers its imports. This one is
//! linked into a workflow that is then encoded as a component, composed and
//! run as any workflow is (`runtara_workflows::lisp_component`). It is built
//! for `wasm32-unknown-unknown`:
//!
//! ```sh
//! cargo build -p runtara-lisp-component --target wasm32-unknown-unknown --profile lisp-module
//! ```
//!
//! What it holds:
//!
//! | Part | What it is |
//! |---|---|
//! | The language's runtime | `runtara_lisp_rt` |
//! | The plug | The durable plug over `runtara:api/checkpoints`, and around it a plug that reports each step as an event of the run when the run is debugged |
//! | The engine's own effects | `runtara.core/log`, `now`, `rand`, `rand-int`, `random-uuid`, `set-state` and `get-state`, each a function exported as `runtara_effect.<effect>`: the compiler has a workflow call it in place of an import |
//! | The entry | `runtara:agent-workflow-agent/capabilities#invoke`, which calls the workflow's `run` (imported as `runtara.run`, which the compiler links to the workflow's own) |
//!
//! Its bindings are generated from the world `runtara:lisp-logic/logic`
//! (`runtara-wit`). Every `runtara:api` function is called synchronously, and
//! the entry is lifted synchronously: a workflow that calls no agent never
//! waits for anything but the answer of the call it is making.
//!
//! Nothing here knows an agent, a delay or a wait yet: a workflow that uses
//! one is refused when it is compiled for this module.

/// The runtime's exports are reachable from this crate, which is what puts
/// them in the module.
pub use runtara_lisp_rt::abi;

#[cfg(target_arch = "wasm32")]
mod bindings {
    wit_bindgen::generate!({
        path: [
            "../runtara-wit/wit-p3/api",
            "../runtara-wit/wit/agent",
            "../runtara-wit/wit-p3/entry",
            "../runtara-wit/wit/deps/random",
            "../runtara-wit/wit-p3/lisp",
        ],
        world: "runtara:lisp-logic/logic",
        generate_all,
        // The workflow's code is synchronous: every call is made and
        // answered in its turn, and the entry returns once.
        async: false,
    });
}

#[cfg(target_arch = "wasm32")]
mod module {
    use std::cell::{Cell, RefCell};

    use runtara_lisp_rt::abi::rt_alloc;
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables};
    use runtara_plug_durable::{Durable, Store};
    use serde_json::{Value, json};

    use crate::bindings::exports::runtara::agent_workflow_agent::capabilities::Guest;
    use crate::bindings::runtara::agent::types::{ErrorInfo, Outcome};
    use crate::bindings::runtara::api::types::ApiError;
    use crate::bindings::runtara::api::{checkpoints, events, run, state, time};
    use crate::bindings::wasi::random::random::get_random_u64;

    // The workflow's own `run`, which the compiler links here.
    #[link(wasm_import_module = "runtara")]
    unsafe extern "C" {
        #[link_name = "run"]
        fn workflow_run(input: *const u8, len: u32) -> *const u32;
    }

    thread_local! {
        /// Why the run cannot go on: a service of the run's could not do its
        /// work. From then on nothing is recorded and no effect is answered,
        /// and the run ends with this.
        static FAULT: RefCell<Option<String>> = const { RefCell::new(None) };
        /// Whether the run's steps are reported.
        static DEBUG: Cell<bool> = const { Cell::new(false) };
    }

    fn fault(what: &str, error: &ApiError) {
        FAULT.with(|fault| {
            fault
                .borrow_mut()
                .get_or_insert_with(|| format!("{what}: {} ({})", error.message, error.code));
        });
    }

    fn faulted() -> Option<String> {
        FAULT.with(|fault| fault.borrow().clone())
    }

    /// The run's checkpoints, through `runtara:api`.
    struct Checkpoints;

    impl Store for Checkpoints {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            if faulted().is_some() {
                return None;
            }
            match checkpoints::get(&String::from_utf8_lossy(key)) {
                Ok(found) => found,
                Err(error) => {
                    fault("a checkpoint could not be read", &error);
                    None
                }
            }
        }

        fn put(&mut self, key: &[u8], value: &[u8]) {
            // After a fault an outcome may be the fault's own: it is not kept.
            if faulted().is_some() {
                return;
            }
            if let Err(error) = checkpoints::put(&String::from_utf8_lossy(key), value) {
                fault("a checkpoint could not be written", &error);
            }
        }
    }

    fn now() -> Result<u64, String> {
        time::now_ms().map_err(|error| {
            fault("the clock could not be read", &error);
            format!("the clock could not be read: {}", error.message)
        })
    }

    fn event(kind: &str, payload: &Value) -> Result<(), String> {
        events::append(&[events::Event {
            kind: kind.to_string(),
            payload: payload.to_string().into_bytes(),
        }])
        .map_err(|error| {
            fault("an event could not be recorded", &error);
            error.message
        })
    }

    /// Runtara's plug: the durable plug, and each step reported as an event
    /// of the run when the run is debugged.
    struct Steps {
        durable: Durable<Checkpoints>,
    }

    impl Steps {
        fn report(&self, group: Place<'_>, kind: &str, outputs: Option<Value>) {
            if !DEBUG.get() || faulted().is_some() {
                return;
            }
            // A group that is no step (it only carries a handler) is not
            // reported.
            let Some(step) = tables::group(group.id) else {
                return;
            };
            let Ok(now) = now() else { return };
            let mut payload = json!({
                "step_id": step.step_id,
                "step_name": step.name,
                "step_type": step.kind,
                "loop_indices": group.path,
                "timestamp_ms": now,
            });
            if let Some(outputs) = outputs {
                payload["outputs"] = outputs;
            }
            let _ = event(kind, &payload);
        }
    }

    fn outcome_json(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into()))
    }

    impl Hook for Steps {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            self.durable.before_effect(site, expiry, args)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.durable.after_effect(site, settled)
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            let entered = self.durable.group_enter(group);
            // A step whose recorded outcome is used is not reported again.
            if matches!(entered, GroupEnter::Run) {
                self.report(group, "step_debug_start", None);
            }
            entered
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.durable.group_exit(group, outcome);
            let outputs = match outcome {
                GroupOutcome::Value(value) => outcome_json(value),
                GroupOutcome::Error(error) => json!({"_error": true, "error": outcome_json(error)}),
            };
            self.report(group, "step_debug_end", Some(outputs));
        }
    }

    /// Install the plug. A compiled workflow calls this before anything else.
    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(Steps {
            durable: Durable::new(Checkpoints),
        }));
    }

    // ------------------------------------------------------------------
    // The engine's own effects
    // ------------------------------------------------------------------

    /// A call of an effect, as the workflow made it.
    struct Call {
        path: Vec<u32>,
        step: Option<tables::Group>,
        input: Value,
        options: Value,
    }

    /// What an effect gave: its value, or its error.
    type Answer = Result<Value, Value>;

    fn error(code: &str, message: impl Into<String>, category: &str) -> Value {
        json!({
            "code": code,
            "message": message.into(),
            "category": category,
            "severity": "error",
            "retryable": false,
        })
    }

    /// A service of the run's could not do what the effect needs.
    fn host_failure(what: &str, reason: impl std::fmt::Display) -> Value {
        error("HOST_ERROR", format!("{what}: {reason}"), "transient")
    }

    /// Answer the call an effect's function was made with: `answer` gives the
    /// effect's value or its error, which is written where the workflow's
    /// code reads an import's answer.
    ///
    /// # Safety
    ///
    /// The pointers are the compiled workflow's: `path` has `path_len`
    /// integers, `args` has `args_len` bytes, and `out` holds two integers.
    unsafe fn answered(
        (site, path, path_len): (u32, *const u32, u32),
        (args, args_len): (*const u8, u32),
        out: *mut u32,
        answer: impl FnOnce(&Call) -> Answer,
    ) -> i32 {
        // SAFETY: the caller's promise.
        let (path, arguments) = unsafe {
            (
                std::slice::from_raw_parts(path, path_len as usize).to_vec(),
                std::slice::from_raw_parts(args, args_len as usize),
            )
        };
        let arguments: Value = serde_json::from_slice(arguments).unwrap_or(Value::Null);
        let call = Call {
            path,
            step: tables::site(site)
                .and_then(|site| site.group)
                .and_then(tables::group),
            input: arguments.get("input").cloned().unwrap_or(Value::Null),
            options: arguments.get("options").cloned().unwrap_or(Value::Null),
        };
        // After a fault nothing more is done for the run.
        let answer = match faulted() {
            Some(reason) => Err(host_failure("the run cannot go on", reason)),
            None => answer(&call),
        };
        let (status, value) = match answer {
            Ok(value) => (0, value),
            Err(error) => (1, error),
        };
        let bytes = value.to_string().into_bytes();
        // SAFETY: the memory is the runtime's own, of the length copied into
        // it, and `out` holds two integers.
        unsafe {
            let at = rt_alloc(bytes.len() as u32);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            *out = at as u32;
            *out.add(1) = bytes.len() as u32;
        }
        status
    }

    /// One effect's function, exported under the name the workflow would
    /// import it by: the effects' module and the effect's name, joined by a
    /// dot.
    macro_rules! effect {
        ($function:ident, $export:literal, $answer:expr) => {
            #[unsafe(export_name = $export)]
            pub unsafe extern "C" fn $function(
                site: u32,
                path: *const u32,
                path_len: u32,
                args: *const u8,
                args_len: u32,
                _expiry: i64,
                out: *mut u32,
            ) -> i32 {
                // SAFETY: the compiled workflow's promise.
                unsafe { answered((site, path, path_len), (args, args_len), out, $answer) }
            }
        };
    }

    /// `(wf/log level message {:context ...})`: a log event of the run's.
    fn log(call: &Call) -> Answer {
        let level = match call.input["level"].as_str() {
            // The host's levels are those of its log, where a warning is `warn`.
            Some("warning") => "warn",
            Some(level) => level,
            None => "info",
        };
        let now =
            now().map_err(|reason| host_failure("a log line could not be recorded", reason))?;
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
        event("workflow_log", &payload)
            .map(|()| Value::Null)
            .map_err(|reason| host_failure("a log line could not be recorded", reason))
    }

    fn random_bits() -> u128 {
        (u128::from(get_random_u64()) << 64) | u128::from(get_random_u64())
    }

    fn rand_int(call: &Call) -> Answer {
        match call.input["n"].as_i64().filter(|n| *n > 0) {
            // 128 random bits over a bound of at most 63: no bias to speak of.
            Some(n) => Ok(json!((random_bits() % n as u128) as i64)),
            None => Err(error(
                "RAND_INT_INVALID_BOUND",
                format!(
                    "a random integer takes a bound above zero, and was given {}",
                    call.input["n"]
                ),
                "permanent",
            )),
        }
    }

    /// A version 4 UUID from 122 random bits.
    fn random_uuid() -> String {
        let bits = (random_bits() & !(0xf << 76) & !(0x3 << 62)) | (0x4 << 76) | (0x2 << 62);
        let hex = format!("{bits:032x}");
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    }

    /// The canonical key of a state step: what the state service takes as
    /// the identity of a write, the same on every replay of the same pass.
    fn state_key(kind: &str, call: &Call) -> String {
        let step = call
            .step
            .as_ref()
            .map(|step| step.step_id.as_str())
            .unwrap_or("state");
        format!(
            "runtara:v2:{}",
            json!([kind, "", [], call.path, [[], step]])
        )
    }

    /// `(wf/set-state patch)`: merge `patch` into the run's state, once.
    fn set_state(call: &Call) -> Answer {
        let patch = &call.input["patch"];
        if !patch.is_object() {
            return Err(error(
                "STATE_INVALID_PATCH",
                format!("a state patch is a map, and was given {patch}"),
                "permanent",
            ));
        }
        state::set(&state_key("state", call), patch.to_string().as_bytes())
            .map(|()| Value::Null)
            .map_err(|refused| error("STATE_WRITE_REFUSED", refused.message, "permanent"))
    }

    /// `(wf/get-state)`: the run's state as it is now. The plug records it,
    /// so a replay reads what the first pass read.
    fn get_state(call: &Call) -> Answer {
        let read = state::get(&state_key("state-read", call))
            .map_err(|refused| error("STATE_READ_REFUSED", refused.message, "permanent"))?;
        serde_json::from_slice(&read)
            .map_err(|reason| host_failure("the run's state is not JSON", reason))
    }

    effect!(effect_log, "runtara_effect.runtara.core/log", log);
    effect!(effect_now, "runtara_effect.runtara.core/now", |_| now()
        .map(|now| json!(now))
        .map_err(|reason| host_failure(
            "the clock could not be read",
            reason
        )));
    // 53 random bits make a float in [0, 1).
    effect!(effect_rand, "runtara_effect.runtara.core/rand", |_| Ok(
        json!((get_random_u64() >> 11) as f64 / (1_u64 << 53) as f64)
    ));
    effect!(
        effect_rand_int,
        "runtara_effect.runtara.core/rand-int",
        rand_int
    );
    effect!(
        effect_random_uuid,
        "runtara_effect.runtara.core/random-uuid",
        |_| Ok(json!(random_uuid()))
    );
    effect!(
        effect_set_state,
        "runtara_effect.runtara.core/set-state",
        set_state
    );
    effect!(
        effect_get_state,
        "runtara_effect.runtara.core/get-state",
        get_state
    );

    // ------------------------------------------------------------------
    // The entry
    // ------------------------------------------------------------------

    /// A run's error as the host records one, from the error value a
    /// workflow ended with.
    fn error_info(error: &Value) -> ErrorInfo {
        let text = |key: &str, default: &str| {
            error[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .to_string()
        };
        ErrorInfo {
            code: text("code", "WORKFLOW_ERROR"),
            message: match error {
                Value::String(message) => message.clone(),
                _ => text("message", "the workflow failed"),
            },
            category: text("category", "unknown"),
            severity: text("severity", "error"),
            retryable: error["retryable"].as_bool().unwrap_or(false),
            retry_after_ms: error["retryAfterMs"].as_u64(),
            attributes: error
                .get("attributes")
                .filter(|a| !a.is_null())
                .map(Value::to_string),
            details: Some(error.to_string()),
        }
    }

    /// What the workflow's `run` reads, from the input the run was started
    /// with. An object with `data` is `{data, variables}`, as the API stores
    /// a run's input; anything else is the data itself.
    fn workflow_input(input: &[u8], info: &run::RunInfo) -> Result<Value, String> {
        let input: Value = if input.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(input)
                .map_err(|e| format!("the run's input is not JSON: {e}"))?
        };
        let (data, variables) = match input {
            Value::Object(mut envelope) if envelope.contains_key("data") => (
                envelope.remove("data").unwrap_or(Value::Null),
                match envelope.remove("variables") {
                    Some(variables @ Value::Object(_)) => variables,
                    _ => json!({}),
                },
            ),
            data => (data, json!({})),
        };
        Ok(json!({
            "data": data,
            "variables": variables,
            "run": {
                "instanceId": info.instance_id,
                "tenantId": info.tenant_id,
                "workflowId": info.workflow_id,
                "version": info.version,
            },
        }))
    }

    struct Entry;

    impl Guest for Entry {
        fn invoke(_capability_id: String, input: Vec<u8>) -> Result<Outcome, ErrorInfo> {
            let host_error =
                |message: String| error_info(&error("HOST_ERROR", message, "transient"));
            let info = run::info().map_err(|error| {
                host_error(format!("the run could not be read: {}", error.message))
            })?;
            DEBUG.set(info.debug);
            let input = workflow_input(&input, &info)
                .map_err(|reason| {
                    error_info(&error("WORKFLOW_INPUT_INVALID", reason, "permanent"))
                })?
                .to_string();
            // SAFETY: `run` reads the input for its length, and gives the
            // address of a status and of a text's address and length, in the
            // module's own memory.
            let (status, text) = unsafe {
                let record = workflow_run(input.as_ptr(), input.len() as u32);
                let (status, at, len) = (*record, *record.add(1), *record.add(2));
                (
                    status,
                    std::slice::from_raw_parts(at as *const u8, len as usize).to_vec(),
                )
            };
            if let Some(reason) = faulted() {
                return Err(host_error(reason));
            }
            match status {
                1 => Ok(Outcome::Completed(text)),
                0 => Err(error_info(&outcome_json(&text))),
                // Refused when the workflow was compiled; kept from passing
                // for a result if one got through.
                _ => Err(error_info(&error(
                    "LISP_COMPONENT_SUSPENSION_NOT_SUPPORTED",
                    "the workflow asked to be suspended, which a workflow compiled to a \
                     component cannot do yet",
                    "permanent",
                ))),
            }
        }
    }

    crate::bindings::export!(Entry with_types_in crate::bindings);
}
