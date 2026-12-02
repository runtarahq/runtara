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
//! | The plug | The durable plug over `runtara:api/checkpoints`, and around it a plug that reports each step as an event of the run when the workflow was compiled to report them (`track_events`, which the module carries: [`CARRIED_TRACK_EVENTS`]) |
//! | The engine's own effects | `runtara.core/log`, `now`, `rand`, `rand-int`, `random-uuid`, `set-state`, `get-state`, `delay`, `wait-request`, `wait-for-signal` and `wait-for-instances`, each a function exported as `runtara_effect.<effect>`: the compiler has a workflow call it in place of an import |
//! | An agent's call | One function, `runtara_effect.agent`, for every capability of every agent. The module is built once and knows no agent: the compiler imports each agent's `invoke` into the workflow's module, and hands this function its place in the function table |
//! | The entry | `runtara:agent-workflow-agent/capabilities#invoke`, which calls the workflow's `run` (imported as `runtara.run`, which the compiler links to the workflow's own) and reports how it ended: completed, failed, or suspended with what wakes it |
//!
//! Its bindings are generated from the world `runtara:lisp-logic/logic`
//! (`runtara-wit`). Every import is lowered synchronously, an agent's
//! `invoke` included, and the entry is lifted synchronously: the workflow's
//! code is blocked while a call is answered, and nothing in it is unwound.
//! So the calls of one run are made one after another.
//!
//! An effect here does what `runtara_component_host::lisp_effects` does for
//! the same workflow compiled to a bare module, with the run's services
//! reached through `runtara:api` instead of the host's own backend.

/// The runtime's exports are reachable from this crate, which is what puts
/// them in the module.
pub use runtara_lisp_rt::abi;

/// The key, in the JSON object a compiled workflow carries to this module,
/// under which `true` says the workflow reports its steps as events.
pub const CARRIED_TRACK_EVENTS: &str = "trackEvents";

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
    use crate::bindings::runtara::agent::types::{
        ErrorInfo, Outcome, SignalWait, Suspension, Wake,
    };
    use crate::bindings::runtara::api::types::ApiError;
    use crate::bindings::runtara::api::{
        checkpoints, connections, events, inputs, run, signals, state, time, waits,
    };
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
        /// Whether the run's steps are reported: what the workflow was
        /// compiled with, read once from what its module carries.
        static TRACKED: Cell<Option<bool>> = const { Cell::new(None) };
        /// A pause or a cancel was acted on: the run is to stop at its next
        /// call.
        static STOPPING: Cell<bool> = const { Cell::new(false) };
        /// The run's id.
        static INSTANCE: RefCell<String> = const { RefCell::new(String::new()) };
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

    /// Write a checkpoint. A pause or a cancel waiting for the run is seen
    /// where it writes: once acknowledged, the run stops at its next call.
    fn checkpoint_put(key: &str, value: &[u8]) -> Result<(), ApiError> {
        let written = checkpoints::put(key, value)?;
        if let Some(signal) = written.pending_signal
            && signals::ack_lifecycle(&signal.command_id, &signal.signal_type)?
        {
            STOPPING.set(true);
        }
        Ok(())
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
            if let Err(error) = checkpoint_put(&String::from_utf8_lossy(key), value) {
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

    /// Whether the workflow was compiled to report its steps. The way in
    /// use compiles the events in under `track_events`, whatever a launch
    /// says, and so does this: the compiler has the module carry the setting
    /// (`runtara_workflows::lisp_component`), and it is read here once, when
    /// the first step is entered. A workflow compiled without it makes no
    /// call of the host for a step's events.
    fn tracked() -> bool {
        TRACKED.get().unwrap_or_else(|| {
            let tracked = tables::carried()
                .and_then(|carried| serde_json::from_str::<Value>(&carried).ok())
                .is_some_and(|carried| carried[crate::CARRIED_TRACK_EVENTS] == true);
            TRACKED.set(Some(tracked));
            tracked
        })
    }

    /// Runtara's plug: the durable plug, and each step reported as an event
    /// of the run when the workflow was compiled to report them.
    struct Steps {
        durable: Durable<Checkpoints>,
    }

    /// The id of the pass a step is in: `sc_<step>_<index>` for each entry of
    /// its path, outermost first, where `<step>` is the step whose loop,
    /// mapping form or parallel bodies count the entry (`run` where none
    /// does). It is what the way in use calls a scope, so a step's start and
    /// end are paired within one pass, and the server finds the step's loops
    /// in it. `None` at the root. The host of a bare module makes the same
    /// (`runtara_component_host::lisp_module::scope_id`).
    fn scope_id(step: &tables::Group, path: &[u32]) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        let mut scope = String::from("sc");
        for (depth, index) in path.iter().enumerate() {
            let counted_in = step
                .path
                .get(depth)
                .copied()
                .flatten()
                .and_then(tables::group);
            let counted_in = counted_in.as_ref().map_or("run", |g| g.step_id.as_str());
            scope.push_str(&format!("_{counted_in}_{index}"));
        }
        Some(scope)
    }

    /// The pass a step is in and the pass around that one, as an event names
    /// them. A step's path is as long as the entries its table says of; a
    /// call inside it may be deeper (an attempt of a retried call), and that
    /// is no pass of the step's.
    fn scopes(step: &tables::Group, path: &[u32]) -> (Option<String>, Option<String>) {
        let path = &path[..path.len().min(step.path.len())];
        let parent = &path[..path.len().saturating_sub(1)];
        (scope_id(step, path), scope_id(step, parent))
    }

    impl Steps {
        fn report(&self, group: Place<'_>, kind: &str, outputs: Option<Value>) {
            if !tracked() || faulted().is_some() {
                return;
            }
            // A group that is no step (it only carries a handler) is not
            // reported.
            let Some(step) = tables::group(group.id) else {
                return;
            };
            let Ok(now) = now() else { return };
            let (scope, parent_scope) = scopes(&step, group.path);
            let mut payload = json!({
                "step_id": step.step_id,
                "step_name": step.name,
                "step_type": step.kind,
                "scope_id": scope,
                "parent_scope_id": parent_scope,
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
        /// The effect's name, `namespace/member`.
        effect: String,
        /// Which place in the workflow the call is at.
        site: u32,
        path: Vec<u32>,
        step: Option<tables::Group>,
        input: Value,
        options: Value,
        /// The deadline the call is under, in milliseconds since the epoch.
        expiry: Option<i64>,
    }

    impl Call {
        /// A key for what is kept of this call across launches: the same for
        /// the same place on the same pass, and for no other.
        fn key(&self, what: &str) -> String {
            let path: Vec<String> = self.path.iter().map(u32::to_string).collect();
            format!("lisp/{what}/{}/{}", self.site, path.join("."))
        }

        fn step_id(&self, default: &'static str) -> &str {
            self.step
                .as_ref()
                .map_or(default, |step| step.step_id.as_str())
        }

        fn step_name(&self) -> &str {
            self.step
                .as_ref()
                .and_then(|step| step.name.as_deref())
                .unwrap_or("Unnamed")
        }
    }

    /// Why an effect gave no value: its error, or no answer in this launch,
    /// with what would wake the run.
    enum Stop {
        Error(Value),
        NotYet(Vec<Value>),
    }

    /// What an effect gave.
    type Answer = Result<Value, Stop>;

    /// An error as a workflow sees one.
    fn error_value(code: &str, message: impl Into<String>, category: &str) -> Value {
        json!({
            "code": code,
            "message": message.into(),
            "category": category,
            "severity": "error",
            "retryable": false,
        })
    }

    fn error(code: &str, message: impl Into<String>, category: &str) -> Stop {
        Stop::Error(error_value(code, message, category))
    }

    /// A service of the run's could not do what the effect needs.
    fn host_failure(what: &str, reason: impl std::fmt::Display) -> Stop {
        error("HOST_ERROR", format!("{what}: {reason}"), "transient")
    }

    /// An API refusal as text: its message and its code.
    fn refusal(refused: &ApiError) -> String {
        format!("{} ({})", refused.message, refused.code)
    }

    // How a wake is written while the workflow's code carries it: the run
    // gives it back when it ends suspended.
    fn wake_at(at: u64) -> Value {
        json!({"at": at})
    }

    fn wake_on_signal(checkpoint_id: &str, deadline: Option<u64>) -> Value {
        json!({"onSignal": {"checkpointId": checkpoint_id, "deadline": deadline}})
    }

    fn wake_on_resume() -> Value {
        json!({"onResume": true})
    }

    fn wake_instances(id: &str) -> Value {
        json!({"instances": id})
    }

    /// The wakes a suspended run named: every one, without repeats.
    fn wakes_of(value: &Value) -> Vec<Wake> {
        fn wake(value: &Value) -> Option<Wake> {
            if let Some(at) = value["at"].as_u64() {
                return Some(Wake::At(at));
            }
            if let Some(signal) = value.get("onSignal") {
                return Some(Wake::OnSignal(SignalWait {
                    checkpoint_id: signal["checkpointId"].as_str()?.to_string(),
                    deadline_ms: signal["deadline"].as_u64(),
                }));
            }
            if value["onResume"].as_bool() == Some(true) {
                return Some(Wake::OnResume);
            }
            value["instances"]
                .as_str()
                .map(|id| Wake::Instances(id.to_string()))
        }
        fn collect(value: &Value, seen: &mut Vec<Value>, wakes: &mut Vec<Wake>) {
            match value {
                Value::Array(items) => items.iter().for_each(|item| collect(item, seen, wakes)),
                other => {
                    if !seen.contains(other)
                        && let Some(wake) = wake(other)
                    {
                        seen.push(other.clone());
                        wakes.push(wake);
                    }
                }
            }
        }
        let (mut seen, mut wakes) = (Vec::new(), Vec::new());
        collect(value, &mut seen, &mut wakes);
        wakes
    }

    /// Answer the call an effect's function was made with: `answer` gives the
    /// effect's value, its error, or what the run waits for, which is written
    /// where the workflow's code reads an import's answer.
    ///
    /// # Safety
    ///
    /// The pointers are the compiled workflow's: `path` has `path_len`
    /// integers, `args` has `args_len` bytes, and `out` holds two integers.
    unsafe fn answered(
        (site, path, path_len): (u32, *const u32, u32),
        (args, args_len): (*const u8, u32),
        expiry: i64,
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
        let place = tables::site(site);
        let call = Call {
            effect: place
                .as_ref()
                .map(|site| site.effect.clone())
                .unwrap_or_default(),
            site,
            path,
            step: place.and_then(|site| site.group).and_then(tables::group),
            input: arguments.get("input").cloned().unwrap_or(Value::Null),
            options: arguments.get("options").cloned().unwrap_or(Value::Null),
            expiry: (expiry >= 0).then_some(expiry),
        };
        let answer = match faulted() {
            // After a fault nothing more is done for the run.
            Some(reason) => Err(host_failure("the run cannot go on", reason)),
            // A pause or a cancel that was acted on stops the run here: it
            // suspends, to be launched again on resume.
            None if STOPPING.get() => Err(Stop::NotYet(vec![wake_on_resume()])),
            None => answer(&call),
        };
        let (status, value) = match answer {
            Ok(value) => (0, value),
            Err(Stop::Error(error)) => (1, error),
            Err(Stop::NotYet(wakes)) => (2, Value::Array(wakes)),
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
                expiry: i64,
                out: *mut u32,
            ) -> i32 {
                // SAFETY: the compiled workflow's promise.
                unsafe {
                    answered(
                        (site, path, path_len),
                        (args, args_len),
                        expiry,
                        out,
                        $answer,
                    )
                }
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
        let (scope, parent_scope) = call
            .step
            .as_ref()
            .map_or((None, None), |step| scopes(step, &call.path));
        let payload = json!({
            "step_id": call.step.as_ref().map(|s| s.step_id.as_str()),
            "step_name": call.step_name(),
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
        event("workflow_log", &payload)
            .map(|()| Value::Null)
            .map_err(|reason| host_failure("a log line could not be recorded", reason))
    }

    /// What a canonical key of the run starts with
    /// (`runtara_component_host::run_state_host::DURABLE_KEY_V2_PREFIX`).
    const DURABLE_KEY_PREFIX: &str = "runtara:v2:";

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
        format!(
            "{DURABLE_KEY_PREFIX}{}",
            json!([kind, "", [], call.path, [[], call.step_id("state")]])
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
    // The effects that can suspend the run
    // ------------------------------------------------------------------

    /// A delay shorter than this is waited out inside the launch; a longer
    /// one suspends the run until it is due
    /// (`runtara_component_host::lisp_effects::IN_LAUNCH_DELAY_MS`).
    const IN_LAUNCH_DELAY_MS: u64 = 1_000;

    fn clock() -> Result<u64, Stop> {
        now().map_err(|reason| host_failure("the clock could not be read", reason))
    }

    /// `(wf/delay ms)`: nothing, once `ms` have passed since the call was
    /// first made. When the delay is due is kept with the run, so a relaunch
    /// waits out what is left and not the whole delay again.
    fn delay(call: &Call) -> Answer {
        let Some(ms) = call.input["durationMs"].as_u64() else {
            return Err(error(
                "DELAY_INVALID_DURATION",
                format!(
                    "a delay takes a whole number of milliseconds, and was given {}",
                    call.input["durationMs"]
                ),
                "permanent",
            ));
        };
        let now = clock()?;
        let key = call.key("delay");
        let recorded = checkpoints::get(&key).map_err(|refused| {
            host_failure("a delay's record could not be read", refusal(&refused))
        })?;
        let due = match recorded {
            Some(bytes) => serde_json::from_slice::<u64>(&bytes)
                .map_err(|reason| host_failure("a delay's record is unreadable", reason))?,
            None => {
                let due = now.saturating_add(ms);
                if ms >= IN_LAUNCH_DELAY_MS {
                    checkpoint_put(&key, due.to_string().as_bytes()).map_err(|refused| {
                        host_failure("a delay could not be recorded", refusal(&refused))
                    })?;
                }
                due
            }
        };
        let left = due.saturating_sub(now);
        if left == 0 {
            return Ok(Value::Null);
        }
        if left < IN_LAUNCH_DELAY_MS {
            time::sleep(left);
            return Ok(Value::Null);
        }
        Err(Stop::NotYet(vec![wake_at(due)]))
    }

    /// A canonical key of the run for a step's wait: the same on every
    /// launch, and another's on every pass of a loop.
    fn wait_key(kind: &str, call: &Call, with_instance: bool) -> String {
        let step = call.step_id("wait");
        let position = if with_instance {
            json!([[], step, INSTANCE.with(|id| id.borrow().clone())])
        } else {
            json!([[], step])
        };
        format!(
            "{DURABLE_KEY_PREFIX}{}",
            json!([kind, "", [], call.path, position])
        )
    }

    /// When a wait that takes `timeout` milliseconds ends, fixed when the
    /// call is first made and kept with the run: `(deadline, first)`, where
    /// `first` says this launch is the one that fixed it.
    fn wait_deadline(call: &Call, timeout: &Value) -> Result<(Option<u64>, bool), Stop> {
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
        let recorded = checkpoints::get(&key).map_err(|refused| {
            host_failure("a wait's record could not be read", refusal(&refused))
        })?;
        match recorded {
            Some(bytes) => serde_json::from_slice::<Option<u64>>(&bytes)
                .map(|deadline| (deadline, false))
                .map_err(|reason| host_failure("a wait's record is unreadable", reason)),
            None => {
                let deadline = match timeout {
                    Some(timeout) => Some(clock()?.saturating_add(timeout)),
                    None => None,
                };
                checkpoint_put(&key, json!(deadline).to_string().as_bytes()).map_err(
                    |refused| host_failure("a wait could not be recorded", refusal(&refused)),
                )?;
                Ok((deadline, true))
            }
        }
    }

    /// Make a wait's request, once: the id someone answers it under, and
    /// when it ends. A relaunch finds the request made.
    fn wait_request(call: &Call) -> Result<(String, Option<u64>), Stop> {
        let signal_id = wait_key("wait", call, true);
        let (deadline, first) = wait_deadline(call, &call.input["timeout-ms"])?;
        if first {
            let action = &call.input["action"];
            let descriptor = json!({
                "type": "external_input_requested",
                "signal_id": signal_id,
                "step_id": call.step_id("wait"),
                "step_name": call.step_name(),
                "response_schema": call.input["response-schema"],
                "action_key": action["key"],
                "correlation": action["correlation"],
                "context": action["context"],
                "warning": Value::Null,
                "assignee": Value::Null,
                "on_timeout": "fail",
                "timeout_ms": call.input["timeout-ms"],
            });
            inputs::register(descriptor.to_string().as_bytes(), deadline)
                .map_err(|refused| error("WAIT_REFUSED", refusal(&refused), "permanent"))?;
        }
        Ok((signal_id, deadline))
    }

    /// `runtara.core/wait-request`: make a wait's request without waiting
    /// for its answer, and say how it is answered. A wait's `:on-wait` is
    /// given this before the run suspends.
    fn open_wait(call: &Call) -> Answer {
        let (signal_id, deadline) = wait_request(call)?;
        Ok(json!({
            "signalId": signal_id,
            "instanceId": INSTANCE.with(|id| id.borrow().clone()),
            "deadlineMs": deadline,
        }))
    }

    /// `(wf/wait-for-signal {:timeout-ms .. :response-schema .. :action ..})`:
    /// the response someone gives to this request, once it is given. Until
    /// then the run suspends on the request.
    fn wait_for_signal(call: &Call) -> Answer {
        let (signal_id, deadline) = wait_request(call)?;
        let closed = |reason: &str, timed_out: bool| {
            let (code, category) = match reason {
                _ if timed_out => ("WAIT_TIMEOUT", "timeout"),
                "expired" => ("WAIT_TIMEOUT", "timeout"),
                "abandoned" => ("WAIT_ABANDONED", "permanent"),
                _ => ("WAIT_CLOSED", "permanent"),
            };
            error(
                code,
                format!(
                    "the wait `{}` for `{signal_id}` closed: {reason}",
                    call.step_id("wait")
                ),
                category,
            )
        };
        let read = inputs::poll(&signal_id, 0)
            .map_err(|refused| host_failure("a wait could not be read", refusal(&refused)))?;
        match read {
            inputs::InputRead::Accepted(value) => Ok(outcome_json(&value)),
            inputs::InputRead::Closed(reason) => Err(closed(&reason, false)),
            inputs::InputRead::Open => {
                // Still open past its deadline: the run closes it. An answer
                // that arrived first wins, and is the wait's value.
                let overdue = match deadline {
                    Some(deadline) => clock()? >= deadline,
                    None => false,
                };
                if !overdue {
                    return Err(Stop::NotYet(vec![wake_on_signal(&signal_id, deadline)]));
                }
                let read = inputs::close(&signal_id).map_err(|refused| {
                    host_failure("a wait could not be closed", refusal(&refused))
                })?;
                match read {
                    inputs::InputRead::Accepted(value) => Ok(outcome_json(&value)),
                    inputs::InputRead::Closed(reason) => Err(closed(&reason, true)),
                    inputs::InputRead::Open => Err(closed("expired", true)),
                }
            }
        }
    }

    /// `(wf/wait-for-instances ids {:mode :any :deadline-ms ..})`: how the
    /// runs named ended, once all of them have, or any of them under
    /// `:mode :any`. Until then the run suspends on the wait.
    fn wait_for_instances(call: &Call) -> Answer {
        let key = wait_key("wait-instances", call, false);
        let (deadline, first) = wait_deadline(call, &call.options["deadline-ms"])?;
        let read = if first {
            let request = json!({
                "instanceIds": call.input["instanceIds"],
                "mode": call.options["mode"].as_str().unwrap_or("all"),
                "deadlineMs": deadline,
            });
            waits::register(&key, request.to_string().as_bytes())
        } else {
            waits::poll(&key, 0)
        };
        let wait = read
            .map(|wait| outcome_json(&wait))
            .map_err(|refused| error("WAIT_REFUSED", refusal(&refused), "permanent"))?;
        if wait["resolution"].is_null() {
            // The host names the wait by an id of its own, which is what
            // wakes the run.
            return match wait["waitId"].as_str().or_else(|| wait["id"].as_str()) {
                Some(id) => Err(Stop::NotYet(vec![wake_instances(id)])),
                None => Err(host_failure("a wait for runs has no id", wait)),
            };
        }
        Ok(wait)
    }

    effect!(effect_delay, "runtara_effect.runtara.core/delay", delay);
    effect!(
        effect_wait_request,
        "runtara_effect.runtara.core/wait-request",
        open_wait
    );
    effect!(
        effect_wait_for_signal,
        "runtara_effect.runtara.core/wait-for-signal",
        wait_for_signal
    );
    effect!(
        effect_wait_for_instances,
        "runtara_effect.runtara.core/wait-for-instances",
        wait_for_instances
    );

    // ------------------------------------------------------------------
    // An agent's call
    // ------------------------------------------------------------------

    /// How long an agent's call has when its options name no time limit
    /// (`runtara_dsl::DEFAULT_STEP_TIMEOUT_MS`).
    const DEFAULT_AGENT_TIMEOUT_MS: u64 = 180_000;

    /// An agent's `invoke`, lowered synchronously: the capability's id, the
    /// input, and where the result is written. The call returns when the
    /// agent has answered.
    type Invoke = unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut u8);

    /// Where `invoke` writes its `result<outcome, error-info>`: 88 bytes,
    /// aligned to 8.
    #[repr(C, align(8))]
    struct InvokeResult([u8; 88]);

    /// How an agent's call ended.
    enum Ended {
        Completed(Vec<u8>),
        Suspended,
        Failed(ErrorInfo),
    }

    /// Reads what the canonical ABI wrote at an address, taking what it
    /// allocated for this module (through `cabi_realloc`, which is the
    /// module's own allocator).
    struct Lowered(*const u8);

    impl Lowered {
        /// # Safety
        ///
        /// Each of these reads the value of its type that the canonical ABI
        /// wrote `at` bytes from the address.
        unsafe fn u8(&self, at: usize) -> u8 {
            unsafe { *self.0.add(at) }
        }

        unsafe fn u32(&self, at: usize) -> u32 {
            unsafe { self.0.add(at).cast::<u32>().read_unaligned() }
        }

        unsafe fn u64(&self, at: usize) -> u64 {
            unsafe { self.0.add(at).cast::<u64>().read_unaligned() }
        }

        /// A `list<u8>` or a string's bytes, which are this module's to free.
        unsafe fn bytes(&self, at: usize) -> Vec<u8> {
            unsafe {
                let (ptr, len) = (self.u32(at) as *mut u8, self.u32(at + 4) as usize);
                if len == 0 {
                    Vec::new()
                } else {
                    Vec::from_raw_parts(ptr, len, len)
                }
            }
        }

        unsafe fn string(&self, at: usize) -> String {
            String::from_utf8_lossy(&unsafe { self.bytes(at) }).into_owned()
        }

        unsafe fn optional_string(&self, at: usize) -> Option<String> {
            unsafe { (self.u8(at) != 0).then(|| self.string(at + 4)) }
        }
    }

    /// Call an agent's capability through `invoke` and read how it ended.
    ///
    /// The result is `result<outcome, error-info>` as the canonical ABI lays
    /// it out (the same layout `runtara_agent_suspension::layout` names): a
    /// tag, and from byte 8 either the outcome (a tag, then from byte 12 a
    /// list, or a suspension's two lists) or the error's fields in order.
    ///
    /// # Safety
    ///
    /// `invoke` is an agent's `invoke` import, lowered synchronously.
    unsafe fn invoke_through(invoke: Invoke, capability: &str, input: &[u8]) -> Ended {
        let mut result = InvokeResult([0; 88]);
        // SAFETY: the caller's promise; the result area has the size and
        // alignment of the result, and what is read is what was written.
        unsafe {
            invoke(
                capability.as_ptr(),
                capability.len(),
                input.as_ptr(),
                input.len(),
                result.0.as_mut_ptr(),
            );
            let at = Lowered(result.0.as_ptr());
            if at.u8(0) != 0 {
                return Ended::Failed(ErrorInfo {
                    code: at.string(8),
                    message: at.string(16),
                    category: at.string(24),
                    severity: at.string(32),
                    retryable: at.u8(40) != 0,
                    retry_after_ms: (at.u8(48) != 0).then(|| at.u64(56)),
                    attributes: at.optional_string(64),
                    details: at.optional_string(76),
                });
            }
            if at.u8(8) == 0 {
                return Ended::Completed(at.bytes(12));
            }
            // A suspension: its wakes (32 bytes each, a signal's id or a
            // wait's from byte 8) and its state are freed, unread.
            let (wakes, count) = (at.u32(12) as *mut u8, at.u32(16) as usize);
            for index in 0..count {
                let wake = Lowered(wakes.add(index * 32));
                if matches!(wake.u8(0), 1 | 3) {
                    drop(wake.bytes(8));
                }
            }
            if count != 0 {
                std::alloc::dealloc(
                    wakes,
                    std::alloc::Layout::from_size_align_unchecked(count * 32, 8),
                );
            }
            drop(at.bytes(20));
            Ended::Suspended
        }
    }

    /// `input` with the connection an agent is to use: its id, and what the
    /// run's connection service says of it under `_connection`. An agent that
    /// serves several integrations reads which one from there. No parameter
    /// of the connection is passed: the host attaches its secrets to what the
    /// agent sends.
    fn connection_input(mut input: Value, connection_id: &str, described: Option<Value>) -> Value {
        let descriptor = match described {
            Some(Value::Object(mut descriptor)) => {
                // The connection service speaks camelCase; an agent reads
                // snake_case.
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
                Value::Object(descriptor)
            }
            // Where there is no connection service the agent is given the
            // id alone.
            _ => json!({
                "connection_id": connection_id,
                "integration_id": "",
                "parameters": {},
            }),
        };
        if let Value::Object(fields) = &mut input {
            fields.insert("connection_id".to_string(), json!(connection_id));
            fields.insert("_connection".to_string(), descriptor);
        }
        input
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

    fn timed_out(agent: &str, capability: &str, message: String) -> Stop {
        Stop::Error(json!({
            "code": "STEP_TIMEOUT",
            "message": message,
            "category": "transient",
            "severity": "error",
            "retryable": true,
            "agentId": agent,
            "capabilityId": capability,
        }))
    }

    /// `(<agent>/<capability> {..inputs} {:connection .. :timeout-ms ..})`:
    /// what the agent's capability gives.
    ///
    /// The call is not cut short at its time limit: the workflow's code is
    /// blocked until the agent answers. A call that took longer than its
    /// limit fails as one that timed out, whatever the agent answered. The
    /// time is read only for a call that names a limit or is under a
    /// deadline.
    fn agent(call: &Call, invoke: Invoke) -> Answer {
        let Some((agent, capability)) = call.effect.split_once('/') else {
            return Err(error(
                "EFFECT_NOT_SUPPORTED",
                format!("`{}` names no effect", call.effect),
                "permanent",
            ));
        };
        // The sooner of the call's own limit and the deadline it is under.
        let own = call.options["timeout-ms"].as_u64();
        let mut limit = None;
        if own.is_some() || call.expiry.is_some() {
            let now = clock()?;
            let mut timeout = own.unwrap_or(DEFAULT_AGENT_TIMEOUT_MS);
            if let Some(expiry) = call.expiry {
                let left = (expiry.max(0) as u64).saturating_sub(now);
                if left == 0 {
                    return Err(error(
                        "STEP_TIMEOUT",
                        "the call's deadline had passed before it was made",
                        "transient",
                    ));
                }
                timeout = timeout.min(left);
            }
            limit = Some((now, timeout));
        }
        let input = match call.options["connection"].as_str() {
            Some(connection_id) => {
                let described = match connections::describe(connection_id) {
                    Ok(described) => {
                        Some(serde_json::from_slice(&described).map_err(|reason| {
                            host_failure("a connection's description is not JSON", reason)
                        })?)
                    }
                    Err(refused) if refused.code == "unavailable" => None,
                    Err(refused) => {
                        return Err(error(
                            "CONNECTION_NOT_RESOLVED",
                            format!(
                                "the connection `{connection_id}` could not be resolved: {}",
                                refusal(&refused)
                            ),
                            "permanent",
                        ));
                    }
                };
                connection_input(call.input.clone(), connection_id, described)
            }
            None => call.input.clone(),
        };
        // SAFETY: the compiler hands this function an agent's `invoke`.
        let ended = unsafe { invoke_through(invoke, capability, input.to_string().as_bytes()) };
        if let Some((started, timeout)) = limit
            && clock()?.saturating_sub(started) > timeout
        {
            return Err(timed_out(
                agent,
                capability,
                format!("`{agent}/{capability}` did not answer within {timeout} ms"),
            ));
        }
        match ended {
            Ended::Completed(bytes) => serde_json::from_slice(&bytes)
                .map_err(|reason| host_failure("the agent's output is not JSON", reason)),
            Ended::Failed(info) => Err(Stop::Error(agent_error(info, agent, capability))),
            Ended::Suspended => Err(error(
                "AGENT_SUSPENSION_NOT_SUPPORTED",
                format!(
                    "`{agent}/{capability}` asked to be parked, which a workflow compiled to a \
                     component cannot do yet"
                ),
                "permanent",
            )),
        }
    }

    /// The function every agent's call is answered by. The workflow's module
    /// imports the agent's `invoke` and holds it in the function table; the
    /// call hands over its place there, which on this target is what a
    /// function pointer is.
    ///
    /// # Safety
    ///
    /// The compiled workflow's promise, as for any effect; and `invoke` is
    /// the place in the table of an agent's `invoke`, lowered synchronously.
    #[allow(clippy::too_many_arguments)]
    #[unsafe(export_name = "runtara_effect.agent")]
    pub unsafe extern "C" fn effect_agent(
        site: u32,
        path: *const u32,
        path_len: u32,
        args: *const u8,
        args_len: u32,
        expiry: i64,
        out: *mut u32,
        invoke: usize,
    ) -> i32 {
        // SAFETY: the compiled workflow's promise.
        unsafe {
            let invoke = std::mem::transmute::<usize, Invoke>(invoke);
            answered(
                (site, path, path_len),
                (args, args_len),
                expiry,
                out,
                |call| agent(call, invoke),
            )
        }
    }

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
                |message: String| error_info(&error_value("HOST_ERROR", message, "transient"));
            let info = run::info().map_err(|error| {
                host_error(format!("the run could not be read: {}", error.message))
            })?;
            INSTANCE.with(|id| id.borrow_mut().clone_from(&info.instance_id));
            let input = workflow_input(&input, &info)
                .map_err(|reason| {
                    error_info(&error_value("WORKFLOW_INPUT_INVALID", reason, "permanent"))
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
                // Suspended: the run is launched again when any of these
                // comes about. What it has done is in its checkpoints.
                _ => match wakes_of(&outcome_json(&text)) {
                    wakes if wakes.is_empty() => Err(error_info(&error_value(
                        "WORKFLOW_SUSPENSION_INVALID",
                        "the workflow suspended and named nothing that would wake it",
                        "permanent",
                    ))),
                    wakes => Ok(Outcome::Suspended(Suspension {
                        wakes,
                        state: Vec::new(),
                    })),
                },
            }
        }
    }

    crate::bindings::export!(Entry with_types_in crate::bindings);
}
