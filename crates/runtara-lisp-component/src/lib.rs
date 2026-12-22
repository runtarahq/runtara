// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's runtime module for a workflow compiled by the Runtara Lisp
//! compiler that becomes a component of the workflow's world.
//!
//! Linked into a workflow that is then encoded as a component, composed and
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
//! | The plug | The durable plug over `runtara:api/checkpoints`, and around it a plug that reports each step as an event of the run (`step_debug_start`, `step_debug_end`) |
//! | The engine's own effects | `runtara.core/log`, `now`, `rand`, `rand-int`, `random-uuid`, `set-state`, `get-state`, `delay`, `wait-request`, `wait-for-signal` and `wait-for-instances`, each a function exported as `runtara_effect.<effect>`: the compiler has a workflow call it in place of an import |
//! | A workflow published as an agent | One function, `runtara_effect.child-run`, and `runtara_effect.child-run!start` for parallel bodies: the call starts the published workflow as a child run of this one (`runtara:api/tasks`) and the run suspends on a wait for it (`runtara:api/waits`). Which workflow an effect starts the module carries ([`CARRIED_CHILD_RUNS`]) |
//! | An agent's call | One function, `runtara_effect.agent`, for every capability of every agent, and `runtara_effect.agent!start`, `runtara.wait` and `runtara.take` for the calls of parallel bodies. The module is built once and knows no agent: the compiler imports each agent's `invoke` into the workflow's module, and hands these functions its place in the function table |
//! | A dry run | The run says it is one (`run-info.dry-run`). Before each agent call, and each call of a workflow published as an agent, the module then asks the run's host (`run.dry-run-answer`, naming the call's step) and returns its answer: the mock's output, the agent's error, or "call it for real". The artifact is the one a real run runs |
//! | The entry | `runtara:agent-workflow-agent/capabilities#invoke`, which calls the workflow's `run` (imported as `runtara.run`, which the compiler links to the workflow's own) and reports how it ended: completed, failed, or suspended with what wakes it |
//!
//! Its bindings are generated from the world `runtara:lisp-logic/logic`
//! (`runtara-wit`). The run's services are lowered synchronously and the
//! entry is lifted synchronously: the workflow's code is blocked while a
//! service answers, and nothing in it is unwound.
//!
//! An agent's `invoke` is lowered asynchronously. A call is started, and
//! the calls started are waited on together in a waitable set
//! (`waitable-set.wait`, which the entry may block in because it is an
//! `async func`), so the calls of parallel bodies overlap; the host's timer
//! (`runtara:api/time`'s `sleep`, lowered asynchronously too) is waited on
//! beside them, so a call is asked to stop when its time is up. Both hold
//! for an agent that gives way while it works (one waiting for the host,
//! as on a request it sent). An agent that works without giving way runs to
//! its end inside the call that starts it: nothing overlaps it, and it is
//! found late only once it has returned.

/// The runtime's exports are reachable from this crate, which is what puts
/// them in the module.
pub use runtara_lisp_rt::abi;

/// The key, in the JSON object a compiled workflow carries to this module,
/// under which it lists the effects whose agent may
/// suspend (`<agent>/<capability>`): each is called inside an operation of
/// the run's, which keeps what the agent asks to be given back.
pub const CARRIED_SUSPENDING: &str = "suspending";

/// The key under which that object lists the effects that do not suspend
/// and are called inside an operation of the run's all the same
/// (`<agent>/<capability>`): the control agent's, which act on other runs
/// under the operation's name.
pub const CARRIED_OPERATION_SCOPED: &str = "operationScoped";

/// The key under which that object lists the steps that have a time limit of
/// their own, a mapping form's or a loop's `:timeout-ms`, by step id: a call
/// given up because that limit passed fails as the form's timeout.
pub const CARRIED_DEADLINES: &str = "deadlines";

/// The key under which that object holds `false` for a workflow whose header
/// says it is not durable (`:durable false`): its delays are waited out in
/// the launch, and its state is local.
pub const CARRIED_DURABLE: &str = "durable";

/// The key under which that object holds the state fields each workflow
/// declares (`:state`), as `{type, enum, format}` by field: the workflow's
/// own under `""`, and each child workflow's under its id.
pub const CARRIED_STATE: &str = "state";

/// The key under which that object maps each effect that is a workflow
/// published as an agent (`<agent>/<capability>`) to what a call of it
/// starts as a child run: `workflow:<workflow id>@<version>`.
pub const CARRIED_CHILD_RUNS: &str = "childRuns";

#[cfg(target_arch = "wasm32")]
mod bindings {
    wit_bindgen::generate!({
        path: [
            "../runtara-wit/wit-p3/api",
            "../runtara-wit/wit-p3/cli-run",
            "../runtara-wit/wit/deps/random",
            "../runtara-wit/wit-p3/deps/clocks",
            "../runtara-wit/wit-p3/lisp",
        ],
        world: "runtara:lisp-logic/logic",
        generate_all,
        // The workflow's code is synchronous: every call is made and
        // answered in its turn, and the entry returns once.
        async: false,
    });
}

#[cfg(any(target_arch = "wasm32", test))]
mod step_inputs {
    /// Maximum total serialized byte size for captured `step_debug_start.inputs`.
    pub(crate) const MAX_STEP_INPUT_BYTES: usize = 32 * 1024;
    /// Maximum byte length for any individual string inside `step_debug_start.inputs`.
    const MAX_STEP_INPUT_STRING_BYTES: usize = 4 * 1024;
    /// Maximum total serialized byte size for captured `step_debug_end.outputs`.
    pub(crate) const MAX_STEP_OUTPUT_BYTES: usize = 256 * 1024;
    /// Maximum byte length for any individual string inside `step_debug_end.outputs`.
    const MAX_STEP_OUTPUT_STRING_BYTES: usize = 32 * 1024;
    /// Maximum number of Unicode scalar values kept in a truncated string preview.
    pub(crate) const STEP_INPUT_STRING_PREVIEW_CHARS: usize = 256;

    struct ByteCounter(usize);

    impl std::io::Write for ByteCounter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub(crate) fn json_byte_len(value: &serde_json::Value) -> usize {
        let mut counter = ByteCounter(0);
        if serde_json::to_writer(&mut counter, value).is_err() {
            return usize::MAX;
        }
        counter.0
    }

    fn truncate_preview(s: &str, max_chars: usize) -> String {
        match s.char_indices().nth(max_chars) {
            Some((end, _)) => s[..end].to_string(),
            None => s.to_string(),
        }
    }

    fn truncated_string_value(s: &str) -> serde_json::Value {
        serde_json::json!({
            "_truncated": true,
            "originalBytes": s.len(),
            "preview": truncate_preview(s, STEP_INPUT_STRING_PREVIEW_CHARS),
        })
    }

    fn truncate_large_strings_with_limit(value: &mut serde_json::Value, max_string_bytes: usize) {
        match value {
            serde_json::Value::String(s) => {
                if s.len() > max_string_bytes {
                    *value = truncated_string_value(s);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    truncate_large_strings_with_limit(item, max_string_bytes);
                }
            }
            serde_json::Value::Object(map) => {
                // Always preserve canonical BlobRef objects untruncated.
                if map.contains_key(runtara_dsl::blob_ref::BLOB_REF_SENTINEL_KEY) {
                    return;
                }
                for (_, v) in map.iter_mut() {
                    truncate_large_strings_with_limit(v, max_string_bytes);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    fn truncate_large_strings(value: &mut serde_json::Value) {
        truncate_large_strings_with_limit(value, MAX_STEP_INPUT_STRING_BYTES);
    }

    /// Bound `step_debug_end` outputs so oversized inline blobs cannot exhaust
    /// `EventBudget` or bloat `instance_events`, while preserving canonical
    /// `{"$runtaraBlob": ...}` handles untruncated.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn bound_step_outputs(mut value: serde_json::Value) -> serde_json::Value {
        let original_bytes = json_byte_len(&value);
        if original_bytes <= MAX_STEP_OUTPUT_BYTES {
            return value;
        }
        let blob_ids = runtara_dsl::blob_ref::collect_blob_ids_lossy(&value);
        truncate_large_strings_with_limit(&mut value, MAX_STEP_OUTPUT_STRING_BYTES);
        if json_byte_len(&value) <= MAX_STEP_OUTPUT_BYTES {
            return value;
        }
        let keys = match &value {
            serde_json::Value::Object(map) => map
                .keys()
                .take(64)
                .cloned()
                .map(serde_json::Value::String)
                .collect(),
            _ => Vec::new(),
        };
        let mut summary = serde_json::Map::new();
        summary.insert("_truncated".to_string(), serde_json::Value::Bool(true));
        summary.insert(
            "originalBytes".to_string(),
            serde_json::json!(original_bytes),
        );
        if !keys.is_empty() {
            summary.insert("keys".to_string(), serde_json::Value::Array(keys));
        }
        if !blob_ids.is_empty() {
            summary.insert("blobIds".to_string(), serde_json::json!(blob_ids));
        }
        serde_json::Value::Object(summary)
    }

    fn build_compact_input_summary(
        original_bytes: usize,
        keys: &[serde_json::Value],
        connection_id: Option<&str>,
    ) -> serde_json::Value {
        let mut summary = serde_json::Map::new();
        summary.insert("_truncated".to_string(), serde_json::Value::Bool(true));
        summary.insert(
            "originalBytes".to_string(),
            serde_json::json!(original_bytes),
        );
        summary.insert("keys".to_string(), serde_json::Value::Array(keys.to_vec()));
        if let Some(cid) = connection_id {
            summary.insert(
                "connectionId".to_string(),
                serde_json::Value::String(cid.to_string()),
            );
        }
        serde_json::Value::Object(summary)
    }

    fn bound_step_inputs(mut value: serde_json::Value) -> serde_json::Value {
        let original_bytes = json_byte_len(&value);
        truncate_large_strings(&mut value);
        if json_byte_len(&value) <= MAX_STEP_INPUT_BYTES {
            return value;
        }

        let (keys, connection_id) = match &value {
            serde_json::Value::Object(map) => {
                let keys: Vec<serde_json::Value> =
                    map.keys().cloned().map(serde_json::Value::String).collect();
                let cid = map
                    .get("connectionId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        if s.len() > MAX_STEP_INPUT_STRING_BYTES {
                            truncate_preview(s, STEP_INPUT_STRING_PREVIEW_CHARS)
                        } else {
                            s.to_string()
                        }
                    });
                (keys, cid)
            }
            _ => (Vec::new(), None),
        };

        let full = build_compact_input_summary(original_bytes, &keys, connection_id.as_deref());
        if json_byte_len(&full) <= MAX_STEP_INPUT_BYTES {
            return full;
        }

        // Binary-search the longest key prefix whose summary fits within MAX_STEP_INPUT_BYTES.
        let mut lo = 0usize;
        let mut hi = keys.len();
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            let candidate =
                build_compact_input_summary(original_bytes, &keys[..mid], connection_id.as_deref());
            if json_byte_len(&candidate) <= MAX_STEP_INPUT_BYTES {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        build_compact_input_summary(original_bytes, &keys[..lo], connection_id.as_deref())
    }

    pub(crate) fn from_args_value(args: &serde_json::Value) -> Option<serde_json::Value> {
        let obj = args.as_object()?;
        let input = obj.get("input").cloned().unwrap_or(serde_json::Value::Null);
        let connection_id = obj
            .get("options")
            .and_then(|opts| opts.get("connection"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let combined = match (input, connection_id) {
            (serde_json::Value::Null, None) => return None,
            (serde_json::Value::Null, Some(cid)) => {
                serde_json::json!({ "connectionId": cid })
            }
            (serde_json::Value::Object(mut map), Some(cid)) => {
                map.insert("connectionId".to_string(), serde_json::Value::String(cid));
                serde_json::Value::Object(map)
            }
            (other, Some(cid)) => {
                serde_json::json!({ "value": other, "connectionId": cid })
            }
            (other, None) => other,
        };

        Some(bound_step_inputs(combined))
    }

    #[cfg(test)]
    pub(crate) fn from_args(args: &[u8]) -> Option<serde_json::Value> {
        let parsed: serde_json::Value = serde_json::from_slice(args).ok()?;
        from_args_value(&parsed)
    }
}

#[cfg(target_arch = "wasm32")]
mod module {
    use std::cell::{Cell, RefCell};

    use runtara_durable_keys::{self as keys, Kind, Record};
    use runtara_lisp_rt::abi::rt_alloc;
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables, value};
    use runtara_plug_durable::{Durable, Store};
    use serde_json::{Value, json};

    use crate::bindings::exports::wasi::cli::run::Guest;
    use crate::bindings::runtara::api::run::Outcome;
    use crate::bindings::runtara::api::types::{ApiError, ErrorInfo, SignalWait, Wake};
    use crate::bindings::runtara::api::{
        checkpoints, connections, events, inputs, operations, run, signals, state, tasks, time,
        waits,
    };
    use crate::bindings::wasi::clocks::monotonic_clock;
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
        /// What the workflow was compiled with, read once from what its
        /// module carries.
        static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
        /// The operations to release once the outcome of the call each was
        /// entered for is recorded: the call's place, and the operation.
        static RELEASES: RefCell<Vec<(u32, Vec<u32>, String)>> = const { RefCell::new(Vec::new()) };
        /// The waits for other runs to release once the outcome of the call
        /// each was made by is recorded: the call's place, and the wait's key.
        static WAIT_RELEASES: RefCell<Vec<(u32, Vec<u32>, String)>> = const { RefCell::new(Vec::new()) };
        /// A pause or a cancel was acted on: the run is to stop at its next
        /// call.
        static STOPPING: Cell<bool> = const { Cell::new(false) };
        /// The run is a dry run: each agent call is answered by its host.
        static DRY_RUN: Cell<bool> = const { Cell::new(false) };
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

    /// The run cannot go on, for `reason`: as [`fault`], for a reason that
    /// is no refusal of the run's services.
    fn fault_for(reason: String) {
        FAULT.with(|fault| {
            fault.borrow_mut().get_or_insert(reason);
        });
    }

    fn faulted() -> Option<String> {
        FAULT.with(|fault| fault.borrow().clone())
    }

    /// What a faulted run stops with: an abort, which no `try` catches and
    /// no parallel form waits out. The run's outcome is the fault's
    /// (`execute_workflow`), whatever the abort says.
    fn fault_abort() -> Option<Vec<u8>> {
        faulted().map(|reason| {
            error_value(
                "HOST_ERROR",
                format!("the run cannot go on: {reason}"),
                "transient",
            )
            .to_string()
            .into_bytes()
        })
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

    struct Checkpoints {
        /// When true (for `put_pair` capture writes), drop store errors such as
        /// `TooLarge` rather than faulting the run.
        best_effort: bool,
    }

    /// The frames at an effect site on `path`: the steps around the call,
    /// each with its pass, as the plug keys the site's outcome
    /// (`runtara_durable_keys::site_key`).
    ///
    /// # Panics
    ///
    /// Where the program's tables do not describe the place, as the plug
    /// does: the compiler writes tables that describe every place it calls
    /// the runtime with.
    fn site_frames(site: u32, path: &[u32]) -> Vec<keys::Frame> {
        tables::with_keys(|tables| keys::site_key(site, path, tables))
            .unwrap_or_else(|e| panic!("site {site}: {e}"))
            .frames()
            .to_vec()
    }

    /// The frames of a step on `path`, its own last.
    fn group_frames(group: u32, path: &[u32]) -> Vec<keys::Frame> {
        tables::with_keys(|tables| keys::group_key(group, path, tables, None))
            .unwrap_or_else(|e| panic!("group {group}: {e}"))
            .frames()
            .to_vec()
    }

    /// A key of `frames`, with `record`, or the frames' own (a step's result)
    /// without one.
    fn key_of(frames: Vec<keys::Frame>, record: Option<Record>) -> String {
        keys::Key::new(frames, record)
            .unwrap_or_else(|e| panic!("a durability key: {e}"))
            .to_string()
    }

    /// A record of the kind `kind` of the step an effect site is in, on
    /// `path`: `<frames>_<kind>`. Every such record of this module is one of
    /// a kind that has no number.
    fn site_record(site: u32, path: &[u32], kind: Kind) -> String {
        let record = Record::new(kind, None).unwrap_or_else(|e| panic!("{e}"));
        key_of(site_frames(site, path), Some(record))
    }

    /// The run's checkpoints, through `runtara:api`. The plug's keys are
    /// durability keys as they are (`runtara_plug_durable::group_key`,
    /// `site_key`): the store reads from a key which step left it and where,
    /// and when a step's result is recorded drops what was recorded inside
    /// it, so a run keeps one record for each step it has finished, however
    /// many passes a loop or a mapping form inside it made
    /// (`runtara_core`'s `checkpoint_scope`).
    fn plug_key(key: &[u8]) -> String {
        String::from_utf8_lossy(key).into_owned()
    }

    impl Store for Checkpoints {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            if faulted().is_some() {
                return None;
            }
            match checkpoints::get(&plug_key(key)) {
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
            if let Err(error) = checkpoint_put(&plug_key(key), value)
                && !self.best_effort
            {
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

    thread_local! {
        /// The run's events not yet sent, and when the oldest was made (the
        /// guest's monotonic clock, in nanoseconds).
        static PENDING: RefCell<(Vec<events::Event>, u64)> = const { RefCell::new((Vec::new(), 0)) };
        /// The host's clock and the guest's monotonic clock read together,
        /// once: what an event's time is counted from.
        static CLOCK_BASE: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    }

    /// Events sent at once when this many are waiting.
    const PENDING_EVENTS: usize = 64;
    /// Events sent at once when the oldest has waited this long.
    const PENDING_NANOS: u64 = 250_000_000;

    /// The time of an event, in the host clock's milliseconds: the host's
    /// clock read once, and the guest's monotonic clock since. A sleep the
    /// host may answer without the monotonic clock moving (a dry run's,
    /// which moves its own clock instead) clears what is counted from, so
    /// the next event reads the host's clock again ([`sleep`]).
    fn event_time() -> Result<u64, String> {
        let mono = monotonic_clock::now();
        let (host, at) = match CLOCK_BASE.get() {
            Some(base) => base,
            None => {
                let base = (now()?, mono);
                CLOCK_BASE.set(Some(base));
                base
            }
        };
        Ok(host + mono.saturating_sub(at) / 1_000_000)
    }

    /// Send the events not yet sent, in one call.
    fn flush_events() {
        let pending = PENDING.with(|pending| std::mem::take(&mut pending.borrow_mut().0));
        if pending.is_empty() || faulted().is_some() {
            return;
        }
        if let Err(error) = events::append(&pending) {
            fault("an event could not be recorded", &error);
        }
    }

    /// Record an event of the run. Events are sent together: when enough
    /// wait, when the oldest has waited long enough, before the run sleeps,
    /// waits on a call or registers a wait, before a dry run's host answers
    /// a call, and before the run's outcome. A host that follows the run by
    /// its events has every one sent before it is asked about the step.
    fn event(kind: &str, payload: &Value) -> Result<(), String> {
        let event = events::Event {
            kind: kind.to_string(),
            payload: payload.to_string().into_bytes(),
        };
        let mono = monotonic_clock::now();
        let due = PENDING.with(|pending| {
            let mut pending = pending.borrow_mut();
            if pending.0.is_empty() {
                pending.1 = mono;
            }
            pending.0.push(event);
            pending.0.len() >= PENDING_EVENTS || mono.saturating_sub(pending.1) >= PENDING_NANOS
        });
        if due {
            flush_events();
        }
        match faulted() {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// The settings a workflow is compiled with and carries here.
    struct Settings {
        /// The effects whose agent may suspend.
        suspending: Vec<String>,
        /// The effects called inside an operation though they do not suspend.
        operation_scoped: Vec<String>,
        /// The effects that start a child run, each with what it starts.
        child_runs: Vec<(String, String)>,
        /// The steps that have a time limit of their own.
        deadlines: Vec<String>,
        /// Whether the workflow is durable.
        durable: bool,
        /// The state fields declared, by workflow: the workflow's own under
        /// `""`, a child's under its id.
        state: Value,
    }

    fn settings<T>(read: impl FnOnce(&Settings) -> T) -> T {
        SETTINGS.with(|settings| {
            let mut settings = settings.borrow_mut();
            read(settings.get_or_insert_with(|| {
                let carried = tables::carried()
                    .and_then(|carried| serde_json::from_str::<Value>(&carried).ok())
                    .unwrap_or(Value::Null);
                let effects = |key: &str| -> Vec<String> {
                    carried[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|effect| effect.as_str().map(str::to_string))
                        .collect()
                };
                Settings {
                    suspending: effects(crate::CARRIED_SUSPENDING),
                    operation_scoped: effects(crate::CARRIED_OPERATION_SCOPED),
                    child_runs: carried[crate::CARRIED_CHILD_RUNS]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(effect, binding)| {
                            Some((effect.clone(), binding.as_str()?.to_string()))
                        })
                        .collect(),
                    deadlines: effects(crate::CARRIED_DEADLINES),
                    durable: carried[crate::CARRIED_DURABLE] != false,
                    state: carried[crate::CARRIED_STATE].clone(),
                }
            }))
        })
    }

    /// Runtara's plug: the durable plug, and each step reported as an event
    /// of the run.
    struct Steps {
        durable: Durable<Checkpoints>,
        /// Effect-calling steps entered via `group_enter` whose `step_debug_start`
        /// event is deferred until `before_effect` receives `arguments` (or flushed
        /// on child entry / `group_exit`). Keyed by `(group.id, group.path)`,
        /// storing the `started_at_ms` captured at `group_enter`.
        pending_starts: std::collections::HashMap<(u32, Vec<u32>), u64>,
    }

    /// The pass a step is in and the pass around that one, as an event names
    /// them: frame paths, the frames around the step up to the innermost one
    /// on a pass (`rows~0.while-1~2`, `rows~0`), `None` where none is on a
    /// pass. A step's path is as long as the entries its table says of; a
    /// call inside it may be deeper (an attempt of a retried call), and that
    /// is no pass of the step's. The host of a bare module makes the same
    /// (`runtara_component_host::lisp_module`), and the server reads them
    /// (`runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path`).
    fn scopes(group: u32, step: &tables::Group, path: &[u32]) -> (Option<String>, Option<String>) {
        let path = &path[..path.len().min(step.path.len())];
        let frames = group_frames(group, path);
        runtara_dsl::lisp_steps::pass_scopes(&frames[..frames.len().saturating_sub(1)])
    }

    impl Steps {
        fn report_step(
            &self,
            group: Place<'_>,
            kind: &str,
            timestamp_ms: Option<u64>,
            inputs: Option<Value>,
            outputs: Option<Value>,
        ) {
            if faulted().is_some() {
                return;
            }
            // A group that is no step (it only carries a handler) is not
            // reported.
            let Some(step) = tables::group(group.id) else {
                return;
            };
            let now = match timestamp_ms {
                Some(ts) => ts,
                None => match event_time() {
                    Ok(ts) => ts,
                    Err(_) => return,
                },
            };
            let (scope, parent_scope) = scopes(group.id, &step, group.path);
            let mut payload = json!({
                "step_id": step.step_id,
                "step_name": step.name,
                "step_type": step.kind,
                "scope_id": scope,
                "parent_scope_id": parent_scope,
                "loop_indices": group.path,
                "timestamp_ms": now,
            });
            if let Some(inputs) = inputs {
                payload["inputs"] = inputs;
            }
            if let Some(outputs) = outputs {
                payload["outputs"] = outputs;
            }
            let _ = event(kind, &payload);
        }

        fn flush_pending_ancestors(&mut self, group: Place<'_>) {
            let mut ancestors = Vec::new();
            let mut cursor = tables::group(group.id).and_then(|step| step.parent);
            while let Some(parent_id) = cursor {
                if ancestors.len() >= 1024 {
                    break;
                }
                let Some(parent_step) = tables::group(parent_id) else {
                    break;
                };
                let parent_path = &group.path[..group.path.len().min(parent_step.path.len())];
                let key = (parent_id, parent_path.to_vec());
                if self.pending_starts.contains_key(&key) {
                    ancestors.push(key);
                }
                cursor = parent_step.parent;
            }
            for (parent_id, parent_path) in ancestors.into_iter().rev() {
                if let Some(started_at_ms) = self
                    .pending_starts
                    .remove(&(parent_id, parent_path.clone()))
                {
                    self.report_step(
                        Place {
                            id: parent_id,
                            path: &parent_path,
                        },
                        "step_debug_start",
                        Some(started_at_ms),
                        None,
                        None,
                    );
                }
            }
        }
    }

    fn outcome_json(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into()))
    }

    /// A step's outcome as a server reads it: the runtime hands it in its exact
    /// encoding (a map is `{"~m": [[key, value], ...]}`), and a step's outputs are
    /// the value's plain JSON.
    fn group_outcome_json(bytes: &[u8]) -> Value {
        let plain = serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|exact| value::decode_exact_owned(exact).ok())
            .and_then(|decoded| value::encode(&decoded).ok());
        plain.unwrap_or_else(|| outcome_json(bytes))
    }

    thread_local! {
        /// The steps whose call says it is not durable (`:durable false`):
        /// nothing is recorded of them, so every launch makes the call again.
        static NOT_DURABLE: RefCell<std::collections::HashSet<u32>> =
            RefCell::new(std::collections::HashSet::new());
    }

    /// Whether the call at `site` is one that said it is not durable.
    fn not_durable(site: u32) -> bool {
        tables::site(site)
            .and_then(|site| site.group)
            .is_some_and(|group| NOT_DURABLE.with(|steps| steps.borrow().contains(&group)))
    }

    // A run that faulted is stopped at the next call of the plug, with an
    // abort: no `try` around the call runs its handler and no parallel form
    // starts more calls. A record the durable plug cannot read as this
    // program's (another format, another step's) aborts the run too; a
    // step a record says was skipped is `nil`, and reported as neither
    // started nor ended.
    impl Hook for Steps {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            if let Some(abort) = fault_abort() {
                return Before::Abort(abort);
            }
            let parsed_args = serde_json::from_slice::<Value>(args).ok();
            if let Some(group_id) = tables::site(site.id).and_then(|info| info.group)
                && let Some(step) = tables::group(group_id)
            {
                let group_path = &site.path[..site.path.len().min(step.path.len())];
                if let Some(started_at_ms) =
                    self.pending_starts.remove(&(group_id, group_path.to_vec()))
                {
                    let inputs = parsed_args
                        .as_ref()
                        .and_then(crate::step_inputs::from_args_value);
                    self.report_step(
                        Place {
                            id: group_id,
                            path: group_path,
                        },
                        "step_debug_start",
                        Some(started_at_ms),
                        inputs,
                        None,
                    );
                    if let Some(abort) = fault_abort() {
                        return Before::Abort(abort);
                    }
                }
            }
            // A call may say it is not durable, as the way in use lets one:
            // its outcome is not recorded, nor that of its step, and a
            // relaunch makes the call again. A call that acts on another run
            // is then answered by the host from what it kept of the
            // operation, and says so.
            let options = parsed_args
                .as_ref()
                .map(|args| args["options"]["durable"] == false);
            if options == Some(true)
                && let Some(group) = tables::site(site.id).and_then(|site| site.group)
            {
                NOT_DURABLE.with(|steps| steps.borrow_mut().insert(group));
            }
            if not_durable(site.id) {
                return Before::Run;
            }
            self.durable.before_effect(site, expiry, args)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            // A call the run's host refused (a dry run's call with no mock)
            // faulted the run: its answer is not the call's outcome.
            if let Some(abort) = fault_abort() {
                return After::Abort(abort);
            }
            if not_durable(site.id) {
                // Nothing is recorded, and the operation the call was made
                // in is kept: it is what answers the call when a relaunch
                // makes it again.
                RELEASES.with(|releases| {
                    releases
                        .borrow_mut()
                        .retain(|(id, path, _)| !(*id == site.id && path.as_slice() == site.path));
                });
                return match settled {
                    Settled::Outcome(outcome) => After::Continue(outcome.clone()),
                    Settled::NotYet { .. } => After::Suspend,
                };
            }
            let after = self.durable.after_effect(site, settled);
            // The outcome of a call made inside an operation is recorded:
            // what the operation kept is no longer needed.
            let released: Vec<String> = RELEASES.with(|releases| {
                let mut releases = releases.borrow_mut();
                let (done, kept) = std::mem::take(&mut *releases)
                    .into_iter()
                    .partition(|(id, path, _)| *id == site.id && path.as_slice() == site.path);
                *releases = kept;
                done.into_iter()
                    .map(|(_, _, operation)| operation)
                    .collect()
            });
            for operation in released {
                if let Err(refused) = operations::release(&operation) {
                    fault("an operation could not be released", &refused);
                }
            }
            // A wait for other runs that has settled is recorded: the host
            // need keep it no longer, as the way in use drops a wait once
            // its result is checkpointed.
            let settled: Vec<String> = WAIT_RELEASES.with(|waits| {
                let mut waits = waits.borrow_mut();
                let (done, kept) = std::mem::take(&mut *waits)
                    .into_iter()
                    .partition(|(id, path, _)| *id == site.id && path.as_slice() == site.path);
                *waits = kept;
                done.into_iter().map(|(_, _, key)| key).collect()
            });
            // A host that keeps no wait to release (a dry run's) refuses, and
            // the run goes on: the result is recorded either way.
            for key in settled {
                let _ = waits::release(&key);
            }
            after
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            if let Some(abort) = fault_abort() {
                return GroupEnter::Abort(abort);
            }
            let entered = self.durable.group_enter(group);
            // A step whose recorded outcome is used is not reported again.
            if matches!(entered, GroupEnter::Run)
                && let Some(step) = tables::group(group.id)
            {
                self.flush_pending_ancestors(group);
                if step.effect.is_some() {
                    if let Ok(started_at_ms) = event_time() {
                        self.pending_starts
                            .insert((group.id, group.path.to_vec()), started_at_ms);
                    }
                } else {
                    self.report_step(group, "step_debug_start", None, None, None);
                }
            }
            entered
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            if let Some(started_at_ms) =
                self.pending_starts.remove(&(group.id, group.path.to_vec()))
            {
                self.report_step(group, "step_debug_start", Some(started_at_ms), None, None);
            }
            // The step of a call that is not durable records no outcome.
            if !NOT_DURABLE.with(|steps| steps.borrow().contains(&group.id)) {
                self.durable.group_exit(group, outcome);
            }
            let outputs = match outcome {
                GroupOutcome::Value(outcome) => {
                    crate::step_inputs::bound_step_outputs(group_outcome_json(outcome))
                }
                GroupOutcome::Error(error) => {
                    json!({"_error": true, "error": crate::step_inputs::bound_step_outputs(group_outcome_json(error))})
                }
            };
            self.report_step(group, "step_debug_end", None, None, Some(outputs));
        }

        fn fail(&mut self, fail: Place<'_>, error: &[u8]) {
            if faulted().is_some() {
                return;
            }
            let Some(info) = tables::fail(fail.id) else {
                return;
            };
            // A `fail` inside `try` or a `future` is caught and does not fail the run;
            // only uncaught fails emit a failed `Fail` step event for run attribution.
            if info.caught {
                return;
            }
            let Ok(now) = event_time() else {
                return;
            };
            let (scope, parent_scope) = info
                .group
                .and_then(|gid| tables::group(gid).map(|step| scopes(gid, &step, fail.path)))
                .unwrap_or((None, None));
            let err_val = crate::step_inputs::bound_step_outputs(outcome_json(error));
            let start_payload = json!({
                "step_id": info.id,
                "step_name": Value::Null,
                "step_type": "Fail",
                "scope_id": scope,
                "parent_scope_id": parent_scope,
                "loop_indices": fail.path,
                "timestamp_ms": now,
            });
            let _ = event("step_debug_start", &start_payload);
            let outputs = json!({ "_error": true, "error": err_val });
            let end_payload = json!({
                "step_id": info.id,
                "step_name": Value::Null,
                "step_type": "Fail",
                "scope_id": scope,
                "parent_scope_id": parent_scope,
                "loop_indices": fail.path,
                "timestamp_ms": now,
                "outputs": outputs,
            });
            let _ = event("step_debug_end", &end_payload);
        }

        fn checkpoint(&mut self) -> bool {
            if faulted().is_some()
                || !settings(|s| s.durable)
                || !NOT_DURABLE.with(|steps| steps.borrow().is_empty())
            {
                return false;
            }
            self.durable.checkpoint()
        }

        fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
            // A branch pair is an acceleration cache: skip if faulted, if the
            // workflow is not durable, or if any step in this execution opted
            // out of durability (`:durable false`) and must re-run on relaunch.
            if faulted().is_some()
                || !settings(|s| s.durable)
                || !NOT_DURABLE.with(|steps| steps.borrow().is_empty())
            {
                return;
            }
            // Best-effort write: TooLarge or store write errors drop the pair
            // rather than faulting the run, because replay from pc = 0 always
            // remains valid.
            self.durable.store().best_effort = true;
            self.durable.put_pair(key, pair);
            self.durable.store().best_effort = false;
        }

        fn get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>> {
            if faulted().is_some() || !settings(|s| s.durable) {
                return None;
            }
            self.durable.get_pair(key, branch_path)
        }
    }

    /// Install the plug. A compiled workflow calls this before anything else.
    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(Steps {
            durable: Durable::new(Checkpoints { best_effort: false }),
            pending_starts: std::collections::HashMap::new(),
        }));
    }

    // ------------------------------------------------------------------
    // The engine's own effects
    // ------------------------------------------------------------------

    /// The key of what this module keeps of a call across launches: a record
    /// of the step the call is in, on the call's pass (`<frames>_l` for a
    /// delay, `<frames>_w` for a wait, `<frames>_d` for an agent's call).
    /// The same for the same place on the same pass, and for no other. A
    /// retry from a step clears it with the step's other records
    /// (`runtara_core::persistence::RetryRecordTarget`); a wait's is kept
    /// when the step around it is done, since a retry finds by it the request
    /// and the wait to clear.
    fn place_key(kind: Kind, site: u32, path: &[u32]) -> String {
        site_record(site, path, kind)
    }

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
        fn key(&self, kind: Kind) -> String {
            place_key(kind, self.site, &self.path)
        }

        /// The key of the call's step on the call's pass, with no record:
        /// what an agent's call enters its operation under, and what a call
        /// of a workflow published as an agent waits for its child under.
        fn frame_key(&self) -> String {
            key_of(site_frames(self.site, &self.path), None)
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
        // One time is enough: the soonest. Launched then, the run names the
        // next.
        let soonest = wakes
            .iter()
            .filter_map(|wake| match wake {
                Wake::At(at) => Some(*at),
                _ => None,
            })
            .min();
        wakes.retain(|wake| !matches!(wake, Wake::At(_)));
        // The host takes so many wakes of a suspension and refuses more,
        // which would end the launch with no outcome. A run with many
        // parallel bodies waiting names more than that: each on a wait for
        // another run. The host knows every such wait the run registered
        // and wakes the run when any of them ends, whether or not the
        // suspension names it, so those past the limit are left out.
        let room = runtara_agent_suspension::MAX_WAKES - usize::from(soonest.is_some());
        let mut kept = 0;
        wakes.retain(|wake| {
            let waits_for_runs = matches!(wake, Wake::Instances(_));
            kept += usize::from(waits_for_runs);
            !waits_for_runs || kept <= room
        });
        wakes.truncate(room);
        wakes.extend(soonest.map(Wake::At));
        wakes
    }

    /// The call an effect's function was made with.
    ///
    /// # Safety
    ///
    /// The pointers are the compiled workflow's: `path` has `path_len`
    /// integers and `args` has `args_len` bytes.
    unsafe fn call_of(
        (site, path, path_len): (u32, *const u32, u32),
        (args, args_len): (*const u8, u32),
        expiry: i64,
    ) -> Call {
        // SAFETY: the caller's promise.
        let (path, arguments) = unsafe {
            (
                std::slice::from_raw_parts(path, path_len as usize).to_vec(),
                std::slice::from_raw_parts(args, args_len as usize),
            )
        };
        let arguments: Value = serde_json::from_slice(arguments).unwrap_or(Value::Null);
        let place = tables::site(site);
        Call {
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
        }
    }

    /// Why no effect is answered now, when none is: the run cannot go on, or
    /// it is to stop.
    fn refused() -> Option<Stop> {
        match faulted() {
            // After a fault nothing more is done for the run.
            Some(reason) => Some(host_failure("the run cannot go on", reason)),
            // A pause or a cancel that was acted on stops the run here: it
            // suspends, to be launched again on resume.
            None if STOPPING.get() => Some(Stop::NotYet(vec![wake_on_resume()])),
            None => None,
        }
    }

    /// Write an effect's answer where the workflow's code reads an import's:
    /// its bytes in the runtime's memory, their address and length at `out`,
    /// and what they are as the status.
    ///
    /// # Safety
    ///
    /// `out` is the compiled workflow's, and holds two integers.
    unsafe fn write_answer(answer: Answer, out: *mut u32) -> i32 {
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

    /// Answer the call an effect's function was made with: `answer` gives the
    /// effect's value, its error, or what the run waits for, which is written
    /// where the workflow's code reads an import's answer.
    ///
    /// # Safety
    ///
    /// The pointers are the compiled workflow's: `path` has `path_len`
    /// integers, `args` has `args_len` bytes, and `out` holds two integers.
    unsafe fn answered(
        place: (u32, *const u32, u32),
        args: (*const u8, u32),
        expiry: i64,
        out: *mut u32,
        answer: impl FnOnce(&Call) -> Answer,
    ) -> i32 {
        // SAFETY: the caller's promise.
        let call = unsafe { call_of(place, args, expiry) };
        let answer = match refused() {
            Some(stop) => Err(stop),
            None => answer(&call),
        };
        // SAFETY: the caller's promise.
        unsafe { write_answer(answer, out) }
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

    /// `^{:context ...} (wf/log level message)`: a log event of the run's.
    fn log(call: &Call) -> Answer {
        let level = match call.input["level"].as_str() {
            // The host's levels are those of its log, where a warning is `warn`.
            Some("warning") => "warn",
            Some(level) => level,
            None => "info",
        };
        let now = event_time()
            .map_err(|reason| host_failure("a log line could not be recorded", reason))?;
        let (scope, parent_scope) = call
            .step
            .as_ref()
            .zip(tables::site(call.site).and_then(|site| site.group))
            .map_or((None, None), |(step, group)| {
                scopes(group, step, &call.path)
            });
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

    /// The key of a state step: `<frames>_s`, what the state service takes
    /// as the identity of a write (and a read), the same on every replay of
    /// the same pass.
    fn state_key(call: &Call) -> String {
        call.key(Kind::State)
    }

    thread_local! {
        /// State that is not published, by whose it is: a child workflow's,
        /// or that of a workflow that is not durable.
        static LOCAL_STATE: RefCell<std::collections::HashMap<String, LocalState>> =
            RefCell::new(std::collections::HashMap::new());
    }

    /// A local state: how many times it was written, and what it holds.
    type LocalState = (usize, serde_json::Map<String, Value>);

    /// Whose state a state step reads and writes: the fields declared for
    /// it, and where it is kept when it is not the run's published state.
    ///
    /// A child workflow run in place has state of its own, which the run
    /// does not publish, and so has a workflow that is not durable, as the
    /// way in use has it. A child is told by the step around the call: its
    /// kind names the child (`workflow.<id>/run`).
    struct StateOf {
        fields: Value,
        /// The name a local state is known by in this launch: `None` for
        /// the run's published state.
        local: Option<String>,
        /// For a child's state, the frames of the step that runs the child,
        /// on its pass: its writes are recorded there.
        child: Option<Vec<keys::Frame>>,
    }

    impl StateOf {
        /// The checkpoint the `n`th write of a child's state is kept under:
        /// a state write of the step that runs the child, with the write's
        /// number as one more pass of that step's frame
        /// (`priced~2_s`: its third write). A retry from a step clears it
        /// with the step's other records. `None` for a state that is not a
        /// child's, which is not kept.
        fn write_key(&self, n: usize) -> Option<String> {
            let mut frames = self.child.clone()?;
            let last = frames.pop()?;
            let mut passes = last.passes().to_vec();
            passes.push(u32::try_from(n).unwrap_or(u32::MAX));
            let last = keys::Frame::new(last.step_id(), passes)
                .unwrap_or_else(|e| panic!("a frame of a key: {e}"));
            frames.push(last);
            let record = Record::new(Kind::State, None).unwrap_or_else(|e| panic!("{e}"));
            Some(key_of(frames, Some(record)))
        }
    }

    fn state_of(call: &Call) -> StateOf {
        let mut group = tables::site(call.site).and_then(|site| site.group);
        while let Some(id) = group {
            let Some(step) = tables::group(id) else { break };
            if let Some(child) = step
                .kind
                .strip_prefix("workflow.")
                .and_then(|rest| rest.strip_suffix("/run"))
            {
                // One state for each run of the child: the call's place and
                // the pass it is made on.
                let passes = &call.path[..call.path.len().min(step.path.len())];
                let frames = group_frames(id, passes);
                return StateOf {
                    local: Some(key_of(frames.clone(), None)),
                    child: Some(frames),
                    fields: settings(|settings| settings.state[child].clone()),
                };
            }
            group = step.parent;
        }
        StateOf {
            fields: settings(|settings| settings.state[""].clone()),
            local: (!settings(|settings| settings.durable)).then(String::new),
            child: None,
        }
    }

    /// A state step's refusal, as the way in use words one.
    fn state_refused(call: &Call, kind: &str, code: &str, message: impl std::fmt::Display) -> Stop {
        Stop::Error(json!({
            "code": format!("STATE_{}", code.to_ascii_uppercase().replace('-', "_")),
            "message": format!("{kind} step '{}': {message}", call.step_id("state")),
            "category": if code == "unavailable" { "transient" } else { "permanent" },
            "severity": "error",
            "retryable": code == "unavailable",
            "attributes": {"state_error": code},
        }))
    }

    /// A local state as it stands: what this launch has of it, or what the
    /// launches before kept. A checkpoint is written once, so each write of
    /// the state is kept under its own number, and the last one stands.
    fn local_state(key: &str, state_of: &StateOf) -> Result<LocalState, Stop> {
        if let Some(state) = LOCAL_STATE.with(|states| states.borrow().get(key).cloned()) {
            return Ok(state);
        }
        let mut state = (0, serde_json::Map::new());
        while settings(|settings| settings.durable)
            && let Some(write) = state_of.write_key(state.0)
        {
            let kept = checkpoints::get(&write).map_err(|refused| {
                host_failure("a local state could not be read", refusal(&refused))
            })?;
            let Some(kept) = kept else { break };
            state = (
                state.0 + 1,
                serde_json::from_slice(&kept).unwrap_or_default(),
            );
        }
        LOCAL_STATE.with(|states| states.borrow_mut().insert(key.to_string(), state.clone()));
        Ok(state)
    }

    /// `(wf/set-state patch)`: merge `patch` into the state, once. Each value
    /// is checked against the field declared for it (its type, its `enum`,
    /// its format) and kept in canonical form: a date-time in UTC with
    /// milliseconds. A field that is not declared is refused.
    fn set_state(call: &Call) -> Answer {
        let Some(patch) = call.input["patch"].as_object() else {
            return Err(state_refused(
                call,
                "SetState",
                "invalid-value",
                format!(
                    "a state patch is a map, and was given {}",
                    call.input["patch"]
                ),
            ));
        };
        let state = state_of(call);
        let mut canonical = serde_json::Map::new();
        for (field, value) in patch {
            let declared = &state.fields[field];
            let checked = match declared["type"].as_str() {
                None => Err(format!(
                    "state field '{field}' is not declared in stateSchema"
                )),
                Some(field_type) => runtara_dsl::state::check_value_parts(
                    field,
                    field_type,
                    declared["enum"].as_array().map(Vec::as_slice),
                    declared["format"].as_str(),
                    value,
                )
                .map_err(|issue| issue.to_string()),
            };
            match checked {
                Ok(value) => canonical.insert(field.clone(), value),
                Err(issue) => return Err(state_refused(call, "SetState", "invalid-value", issue)),
            };
        }
        let Some(key) = state.local.clone() else {
            let key = state_key(call);
            let patch = Value::Object(canonical).to_string();
            // The write is recorded under its key before it is made, and the
            // record is kept when the step around it is done: a retry from a
            // step finds the write by it, to clear.
            if settings(|settings| settings.durable) {
                checkpoint_put(&key, patch.as_bytes()).map_err(|refused| {
                    host_failure("a state write could not be recorded", refusal(&refused))
                })?;
            }
            return state::set(&key, patch.as_bytes())
                .map(|()| Value::Null)
                .map_err(|refused| {
                    state_refused(call, "SetState", &refused.code, refused.message)
                });
        };
        // A patch merges: a field given `null` is cleared.
        let (written, mut local) = local_state(&key, &state)?;
        for (field, value) in canonical {
            if value.is_null() {
                local.remove(&field);
            } else {
                local.insert(field, value);
            }
        }
        if settings(|settings| settings.durable)
            && let Some(write) = state.write_key(written)
        {
            checkpoint_put(&write, Value::Object(local.clone()).to_string().as_bytes()).map_err(
                |refused| host_failure("a local state could not be kept", refusal(&refused)),
            )?;
        }
        LOCAL_STATE.with(|states| states.borrow_mut().insert(key, (written + 1, local)));
        Ok(Value::Null)
    }

    /// `(wf/get-state)`: the state as it is now. The plug records it, so a
    /// replay reads what the first pass read.
    fn get_state(call: &Call) -> Answer {
        let state = state_of(call);
        if let Some(key) = &state.local {
            return local_state(key, &state).map(|(_, state)| Value::Object(state));
        }
        let read = state::get(&state_key(call))
            .map_err(|refused| state_refused(call, "GetState", &refused.code, refused.message))?;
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
    /// one suspends the run until it is due.
    const IN_LAUNCH_DELAY_MS: u64 = 1_000;

    /// Wait `ms` inside the launch, what the run reported so far sent first.
    /// The host may move its clock further than the guest's monotonic clock
    /// moved (a dry run moves a virtual clock and returns at once), so the
    /// next event's time is counted from the host's clock read anew.
    fn sleep(ms: u64) {
        flush_events();
        time::sleep(ms);
        CLOCK_BASE.set(None);
    }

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
        // A workflow that is not durable keeps its launch while it waits, as
        // the way in use has it: the host reports the run waiting in
        // process, and nothing of the delay is kept.
        if !settings(|settings| settings.durable) {
            sleep(ms);
            return Ok(Value::Null);
        }
        let now = clock()?;
        let key = call.key(Kind::Delay);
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
            sleep(left);
            return Ok(Value::Null);
        }
        Err(Stop::NotYet(vec![wake_at(due)]))
    }

    /// The key of a step's wait, `<frames>_w`: the same on every launch, and
    /// another's on every pass of a loop. It is the wait's record among the
    /// run's checkpoints (when the wait ends), the signal id of a wait for a
    /// signal, and the key a wait for other runs is registered under. The
    /// run's services keep each by its run, so it names no run.
    fn wait_key(call: &Call) -> String {
        call.key(Kind::Wait)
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
        let key = wait_key(call);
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

    /// Normalize `:assignee` from Lisp kebab-case keys (`:person-id`, `:team-id`, `:team-name`)
    /// into the camelCase descriptor shape expected by the server's decision router.
    fn normalize_wait_assignee(raw: &Value) -> Value {
        let Some(obj) = raw.as_object() else {
            return Value::Null;
        };
        let Some(kind) = obj.get("kind").and_then(Value::as_str) else {
            return Value::Null;
        };
        match kind {
            "person" => {
                let person_id = obj
                    .get("personId")
                    .or_else(|| obj.get("person-id"))
                    .or_else(|| obj.get("person_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(person_id) = person_id else {
                    return Value::Null;
                };
                let mut out = serde_json::Map::new();
                out.insert("kind".into(), json!("person"));
                out.insert("personId".into(), json!(person_id));
                if let Some(name) = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.insert("name".into(), json!(name));
                }
                Value::Object(out)
            }
            "team" => {
                let team_id = obj
                    .get("teamId")
                    .or_else(|| obj.get("team-id"))
                    .or_else(|| obj.get("team_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(team_id) = team_id else {
                    return Value::Null;
                };
                let mut out = serde_json::Map::new();
                out.insert("kind".into(), json!("team"));
                out.insert("teamId".into(), json!(team_id));
                if let Some(name) = obj
                    .get("teamName")
                    .or_else(|| obj.get("team-name"))
                    .or_else(|| obj.get("team_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.insert("teamName".into(), json!(name));
                }
                Value::Object(out)
            }
            _ => Value::Null,
        }
    }

    /// Make a wait's request, once: the id someone answers it under, and
    /// when it ends. A relaunch finds the request made.
    fn wait_request(call: &Call) -> Result<(String, Option<u64>), Stop> {
        let signal_id = wait_key(call);
        let (deadline, first) = wait_deadline(call, &call.input["timeout-ms"])?;
        if first {
            let action = &call.input["action"];
            let on_timeout = match call.input["__on_timeout"].as_str() {
                Some("fallback") => "fallback",
                _ => "fail",
            };
            let mut descriptor = json!({
                "type": "external_input_requested",
                "signal_id": signal_id,
                "step_id": call.step_id("wait"),
                // A wait written as one map is named there (`:name`), which
                // is how the way in use reads it, and is what whoever is
                // asked is told the run waits for.
                "step_name": match call.step.as_ref().and_then(|step| step.name.as_deref()) {
                    Some(name) => name,
                    None => call.input["name"].as_str().unwrap_or("Unnamed"),
                },
                "message": call.input["message"].as_str(),
                "response_schema": call.input["response-schema"],
                "action_key": action["key"],
                "correlation": action["correlation"],
                "context": action["context"],
                "warning": Value::Null,
                "assignee": normalize_wait_assignee(&call.input["assignee"]),
                "on_timeout": on_timeout,
                "timeout_ms": call.input["timeout-ms"],
            });
            let context_order = action
                .get("context-order")
                .or_else(|| action.get("context_order"))
                .filter(|value| value.is_array());
            if let Some(order) = context_order {
                descriptor
                    .as_object_mut()
                    .expect("descriptor is an object")
                    .insert("context_order".to_string(), order.clone());
            }
            // A wait begins here: its host knows the run's steps up to it.
            flush_events();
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
        let instance_id = INSTANCE.with(|id| id.borrow().clone());
        let decision_id = runtara_dsl::decision_request_id(&instance_id, &signal_id);
        Ok(json!({
            "decisionId": decision_id,
            "signalId": signal_id,
            "instanceId": instance_id,
            "deadlineMs": deadline,
        }))
    }

    /// `(wf/wait-for-signal {:timeout-ms .. :response-schema .. :action ..})`:
    /// the response someone gives to this request, once it is given. Until
    /// then the run suspends on the request.
    fn wait_for_signal(call: &Call) -> Answer {
        let (signal_id, deadline) = wait_request(call)?;
        let include_meta = call.input["include-meta"].as_bool() == Some(true)
            || call.options["include-meta"].as_bool() == Some(true);
        let accepted_value = |accepted: inputs::InputAccepted| -> Value {
            let value = outcome_json(&accepted.value);
            if !include_meta {
                return value;
            }
            let answered_by = accepted.answered_by.map(|actor| {
                json!({
                    "id": actor.id,
                    "name": actor.name,
                    "email": actor.email,
                })
            });
            json!({
                "value": value,
                "note": accepted.note,
                "answeredBy": answered_by,
                "acceptedAt": accepted.accepted_at,
            })
        };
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
            inputs::InputRead::Accepted(accepted) => Ok(accepted_value(accepted)),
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
                    inputs::InputRead::Accepted(accepted) => Ok(accepted_value(accepted)),
                    inputs::InputRead::Closed(reason) => Err(closed(&reason, true)),
                    inputs::InputRead::Open => Err(closed("expired", true)),
                }
            }
        }
    }

    /// `^{:mode :any :deadline-ms ..} (wf/wait-for-instances ids)`: how the
    /// runs named ended, once all of them have, or any of them under
    /// `:mode :any`. Until then the run suspends on the wait.
    fn wait_for_instances(call: &Call) -> Answer {
        let key = wait_key(call);
        let (deadline, _) = wait_deadline(call, &call.options["deadline-ms"])?;
        // Registered on every pass, as a child run's wait is: the host finds
        // a wait it registered before and reads it, and the module keeps no
        // record that a registration succeeded. A pass after one the host
        // refused, or after a launch that ended before its answer was
        // recorded, registers the wait a poll would not find.
        let request = json!({
            "instanceIds": call.input["instanceIds"],
            "mode": call.options["mode"].as_str().unwrap_or("all"),
            "deadlineMs": deadline,
        });
        // A wait begins here: its host knows the run's steps up to it.
        flush_events();
        let read = waits::register(&key, request.to_string().as_bytes());
        // A wait the host refuses fails the step with the host's reason in
        // its code, as a refused wait has always been named: `INSTANCE_WAIT_NOT_FOUND`
        // for a run that does not exist, `INSTANCE_WAIT_NOT_CHILD` for one
        // that is not the caller's. Only `unavailable` may be tried again.
        let wait = read.map(|wait| outcome_json(&wait)).map_err(|refused| {
            let reason = if !refused.code.is_empty()
                && refused
                    .code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
            {
                refused.code.as_str()
            } else {
                "failed"
            };
            let transient = reason == "unavailable";
            let mut error = json!({
                "code": format!("INSTANCE_WAIT_{}", reason.to_ascii_uppercase().replace('-', "_")),
                "message": format!(
                    "WaitForInstances step '{}': {}",
                    call.step_id("wait"),
                    refused.message
                ),
                "category": if transient { "transient" } else { "permanent" },
                "severity": "error",
                "retryable": transient,
                "attributes": {"wait_error": reason},
            });
            if let Some(after) = refused.retry_after_ms {
                error["retryAfterMs"] = json!(after);
            }
            Stop::Error(error)
        })?;
        if wait["resolution"].is_null() {
            // The host names the wait by an id of its own, which is what
            // wakes the run.
            return match wait["waitId"].as_str().or_else(|| wait["id"].as_str()) {
                Some(id) => Err(Stop::NotYet(vec![wake_instances(id)])),
                None => Err(host_failure("a wait for runs has no id", wait)),
            };
        }
        // Settled: released once this result is recorded.
        WAIT_RELEASES.with(|waits| waits.borrow_mut().push((call.site, call.path.clone(), key)));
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

    /// An agent's `invoke`, lowered asynchronously: the capability's id, the
    /// input, and where the result is written once the call has returned.
    /// What it gives is the call's state, and above the state's four bits
    /// the subtask to wait on while the call has not returned.
    type Invoke = unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut u8) -> u32;

    /// The state of a call lowered asynchronously, as the canonical ABI
    /// numbers it: the call has returned, and its result is written.
    const RETURNED: u32 = 2;

    /// The event a waitable set gives for a subtask.
    const EVENT_SUBTASK: u32 = 1;

    // What the canonical ABI gives a component to wait on several calls at
    // once.
    #[link(wasm_import_module = "$root")]
    unsafe extern "C" {
        #[link_name = "[waitable-set-new]"]
        fn waitable_set_new() -> u32;
        /// Blocks until one of the set's waitables has an event, and writes
        /// the event's two integers at `event`.
        #[link_name = "[waitable-set-wait]"]
        fn waitable_set_wait(set: u32, event: *mut u32) -> u32;
        #[link_name = "[waitable-set-drop]"]
        fn waitable_set_drop(set: u32);
        /// Puts a waitable in a set, or in none when `set` is 0.
        #[link_name = "[waitable-join]"]
        fn waitable_join(waitable: u32, set: u32);
        /// Asks a call to stop, and gives its state once it has.
        #[link_name = "[subtask-cancel]"]
        fn subtask_cancel(subtask: u32) -> u32;
        #[link_name = "[subtask-drop]"]
        fn subtask_drop(subtask: u32);
    }

    // The host's timer, lowered asynchronously: a call to wait on beside the
    // agents', so that a wait ends when a call's time is up.
    #[link(wasm_import_module = "runtara:api/time@1.0.0")]
    unsafe extern "C" {
        #[link_name = "[async-lower]sleep"]
        fn sleep_started(ms: u64) -> u32;
    }

    // The host's word that the run is cancelled, lowered asynchronously: a
    // call to wait on beside the agents', so that a cancel made while they
    // are under way ends them. It writes a `bool` at `cancelled`.
    #[link(wasm_import_module = "runtara:api/signals@1.0.0")]
    unsafe extern "C" {
        #[link_name = "[async-lower]await-cancel"]
        fn await_cancel_started(wait_ms: u64, cancelled: *mut u8) -> u32;
    }

    /// How long the run asks at a time whether it is cancelled, while it
    /// waits on its calls.
    const CANCEL_WATCH_MS: u64 = 10_000;

    thread_local! {
        /// The host could not say whether the run is cancelled: the run
        /// waits on its calls without asking again.
        static NO_CANCEL_WATCH: Cell<bool> = const { Cell::new(false) };
    }

    /// A wait for the run's cancel, beside the calls under way.
    struct CancelWatch {
        subtask: u32,
        /// When it was asked, by the clock.
        since: u64,
        cancelled: Box<u8>,
    }

    /// What asking whether the run is cancelled came to.
    enum Watched {
        /// It is being waited for.
        Waiting(CancelWatch),
        /// The run is cancelled, and the cancel acknowledged.
        Cancelled,
        /// No answer: the host could not say, or nothing came in time.
        Nothing,
    }

    impl CancelWatch {
        /// Ask, for up to [`CANCEL_WATCH_MS`], whether the run is cancelled;
        /// a wait under way joins `set`.
        ///
        /// # Safety
        ///
        /// The canonical ABI's: `set` is a waitable set of this module's.
        unsafe fn start(set: u32) -> Watched {
            if NO_CANCEL_WATCH.get() {
                return Watched::Nothing;
            }
            let mut cancelled = Box::new(0_u8);
            let since = now_or_fault();
            // SAFETY: the canonical ABI's: the result is written at
            // `cancelled`, which is kept until the call has returned.
            let status = unsafe { await_cancel_started(CANCEL_WATCH_MS, &mut *cancelled) };
            if status & 0xf == RETURNED {
                // Answered at once: a cancel was waiting, or the host could
                // not say, and is not asked again.
                if *cancelled != 0 {
                    return Watched::Cancelled;
                }
                NO_CANCEL_WATCH.set(true);
                return Watched::Nothing;
            }
            let subtask = status >> 4;
            // SAFETY: the subtask is this call's.
            unsafe { waitable_join(subtask, set) };
            Watched::Waiting(CancelWatch {
                subtask,
                since,
                cancelled,
            })
        }

        /// The wait has returned: what it said. One that said no long
        /// before its time came from a host that could not say, which is
        /// not asked again.
        ///
        /// # Safety
        ///
        /// The subtask is this wait's, has returned, and is in no set.
        unsafe fn answered(self) -> Watched {
            // SAFETY: the caller's promise.
            unsafe { subtask_drop(self.subtask) };
            if *self.cancelled != 0 {
                return Watched::Cancelled;
            }
            if now_or_fault().saturating_sub(self.since) < CANCEL_WATCH_MS / 2 {
                NO_CANCEL_WATCH.set(true);
            }
            Watched::Nothing
        }

        /// Stop waiting: the calls it was beside have answered. A cancel
        /// it acknowledged meanwhile still stops the run, at its next call.
        ///
        /// # Safety
        ///
        /// The subtask is this wait's, and is in no set.
        unsafe fn stop(self) {
            // SAFETY: the caller's promise.
            unsafe {
                if subtask_cancel(self.subtask) == RETURNED && *self.cancelled != 0 {
                    STOPPING.set(true);
                }
                subtask_drop(self.subtask);
            }
        }
    }

    /// Where `invoke` writes its `result<outcome, error-info>`: 88 bytes,
    /// aligned to 8.
    #[repr(C, align(8))]
    struct InvokeResult([u8; 88]);

    /// How an agent's call ended.
    enum Ended {
        Completed(Vec<u8>),
        /// The agent asks to be called again: at the soonest of these times,
        /// with this state. `only_times` is false where it named a wake that
        /// is no time, which no agent may.
        Suspended {
            at: Vec<u64>,
            only_times: bool,
            state: Vec<u8>,
        },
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

    /// How an agent's call ended, from the result `invoke` wrote.
    ///
    /// The result is `result<outcome, error-info>` as the canonical ABI lays
    /// it out (the same layout `runtara_agent_suspension::layout` names): a
    /// tag, and from byte 8 either the outcome (a tag, then from byte 12 a
    /// list, or a suspension's two lists) or the error's fields in order.
    ///
    /// # Safety
    ///
    /// `result` is what an agent's `invoke` wrote, and is read once: what it
    /// allocated is taken.
    unsafe fn ended(result: &InvokeResult) -> Ended {
        // SAFETY: the caller's promise; what is read is what was written.
        unsafe {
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
            // A suspension: its wakes (32 bytes each: a time from byte 8,
            // or a signal's id or a wait's there, which is freed) and its
            // state.
            let (wakes, count) = (at.u32(12) as *mut u8, at.u32(16) as usize);
            let (mut times, mut only_times) = (Vec::new(), true);
            for index in 0..count {
                let wake = Lowered(wakes.add(index * 32));
                match wake.u8(0) {
                    0 => times.push(wake.u64(8)),
                    tag => {
                        only_times = false;
                        if matches!(tag, 1 | 3) {
                            drop(wake.bytes(8));
                        }
                    }
                }
            }
            if count != 0 {
                std::alloc::dealloc(
                    wakes,
                    std::alloc::Layout::from_size_align_unchecked(count * 32, 8),
                );
            }
            Ended::Suspended {
                at: times,
                only_times,
                state: at.bytes(20),
            }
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

    /// The error of a call given up because the time limit of a form around
    /// it passed: the form's own timeout, as the way in use fails a mapping
    /// form or a loop past its `:timeout-ms`. The form is the nearest step
    /// around the call that has a limit. `None` where no such step is
    /// around it.
    fn form_timed_out(site: u32) -> Option<Stop> {
        let mut group = tables::site(site).and_then(|site| site.group);
        while let Some(id) = group {
            let step = tables::group(id)?;
            if settings(|settings| settings.deadlines.contains(&step.step_id)) {
                let (code, what) = match step.kind.as_str() {
                    "Each" => ("SPLIT_TIMEOUT", "Split"),
                    "Loop" => ("WHILE_TIMEOUT", "While"),
                    _ => return None,
                };
                return Some(Stop::Error(json!({
                    "code": code,
                    "message": format!("{what} step exceeded its configured timeout"),
                    "category": "timeout",
                    "severity": "error",
                    "retryable": false,
                })));
            }
            group = step.parent;
        }
        None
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

    /// A call of an agent that was started and has not returned.
    struct Running {
        /// The subtask to wait on.
        subtask: u32,
        agent: String,
        capability: String,
        /// When the call's time is up, in the clock's milliseconds, and how
        /// long it was given.
        limit: Option<(u64, u64)>,
        /// The operation the call was entered in, for an agent that may
        /// suspend or one whose calls are made inside an operation, and the
        /// call's place.
        operation: Option<String>,
        /// Whether the agent's metadata says it may suspend.
        suspends: bool,
        /// Whether the call's limit is the deadline of a form around it.
        under_deadline: bool,
        place: (u32, Vec<u32>),
        /// What `invoke` was given and where it writes its result: kept
        /// until the call has returned.
        _capability: Box<str>,
        _input: Box<[u8]>,
        result: Box<InvokeResult>,
    }

    /// A call that was started: under way, or answered and not yet taken.
    enum Started {
        Running(Running),
        Answered(Answer),
    }

    thread_local! {
        /// The calls started and not yet taken, by ticket.
        static STARTED: RefCell<std::collections::HashMap<u32, Started>> =
            RefCell::new(std::collections::HashMap::new());
        static NEXT_TICKET: Cell<u32> = const { Cell::new(0) };
    }

    /// A suspension that leaves less than this before the call's time is up
    /// would only wake to time out: the call fails instead.
    const SUSPENSION_MARGIN_MS: u64 = 1_000;

    /// Leave an operation: the call it was entered for has ended. One that
    /// failed keeps nothing, so another attempt starts afresh.
    fn leave(operation: &str, failed: bool) -> Result<(), Stop> {
        operations::exit(operation, failed)
            .map_err(|refused| host_failure("an operation could not be left", refusal(&refused)))
    }

    impl Running {
        /// What the call gave, from how it ended.
        ///
        /// An agent that may suspend was called inside an operation
        /// (`runtara:api/operations`), as the way in use calls one. Where it
        /// suspends, the operation keeps the state it asks to be given back,
        /// and the run suspends until the soonest time it named, or until
        /// the call's time is up; launched again, the run comes back to this
        /// call, enters the operation and gives the agent that state. Where
        /// it completes, the operation is left, and released once the
        /// outcome is recorded. Where it fails, the operation is left with
        /// nothing kept.
        fn ended(&self, ended: Ended, now: Option<u64>) -> Answer {
            let (agent, capability) = (self.agent.as_str(), self.capability.as_str());
            let Some(operation) = self.operation.as_deref() else {
                return match ended {
                    Ended::Completed(bytes) => serde_json::from_slice(&bytes)
                        .map_err(|reason| host_failure("the agent's output is not JSON", reason)),
                    Ended::Failed(info) => Err(Stop::Error(agent_error(info, agent, capability))),
                    // The agent's metadata does not say it suspends, so the
                    // call was entered in no operation.
                    Ended::Suspended { .. } => Err(error(
                        runtara_agent_suspension::AGENT_UNEXPECTED_SUSPEND,
                        format!(
                            "`{agent}/{capability}` asked to be called again later, and its \
                             metadata does not say it suspends"
                        ),
                        "permanent",
                    )),
                };
            };
            match ended {
                Ended::Completed(bytes) => {
                    leave(operation, false)?;
                    RELEASES.with(|releases| {
                        releases.borrow_mut().push((
                            self.place.0,
                            self.place.1.clone(),
                            operation.to_string(),
                        ));
                    });
                    serde_json::from_slice(&bytes)
                        .map_err(|reason| host_failure("the agent's output is not JSON", reason))
                }
                Ended::Failed(info) => {
                    leave(operation, true)?;
                    Err(Stop::Error(agent_error(info, agent, capability)))
                }
                // In an operation, and not one its metadata says suspends.
                Ended::Suspended { .. } if !self.suspends => {
                    leave(operation, true)?;
                    Err(error(
                        runtara_agent_suspension::AGENT_UNEXPECTED_SUSPEND,
                        format!(
                            "`{agent}/{capability}` asked to be called again later, and its \
                             metadata does not say it suspends"
                        ),
                        "permanent",
                    ))
                }
                Ended::Suspended {
                    at,
                    only_times,
                    state,
                } => {
                    let refused = |code: &str, message: String, category: &str| {
                        leave(operation, true)?;
                        Err(Stop::Error(json!({
                            "code": code,
                            "message": message,
                            "category": category,
                            "severity": "error",
                            "retryable": false,
                            "agentId": agent,
                            "capabilityId": capability,
                        })))
                    };
                    let Some(soonest) = at.iter().copied().min().filter(|_| only_times) else {
                        return refused(
                            runtara_agent_suspension::AGENT_INVALID_SUSPENSION,
                            format!(
                                "`{agent}/{capability}` suspended and named no time to be \
                                 called again at, or a wake that is no time"
                            ),
                            "permanent",
                        );
                    };
                    // An agent that may suspend always has a limit.
                    let (due, timeout) = self.limit.unwrap_or((u64::MAX, 0));
                    let now = match now {
                        Some(now) => now,
                        None => clock()?,
                    };
                    if due.saturating_sub(now) <= SUSPENSION_MARGIN_MS {
                        return refused(
                            "AGENT_TIMEOUT",
                            format!(
                                "`{agent}/{capability}` suspended with its {timeout} ms all \
                                 but up"
                            ),
                            "transient",
                        );
                    }
                    let wakes: Vec<operations::Wake> =
                        at.iter().map(|at| operations::Wake::At(*at)).collect();
                    if let Err(error) = operations::suspend(operation, &state, &wakes) {
                        return refused(
                            runtara_agent_suspension::AGENT_INVALID_SUSPENSION,
                            format!(
                                "the suspension of `{agent}/{capability}` was refused: {}",
                                refusal(&error)
                            ),
                            "permanent",
                        );
                    }
                    // When the call's time is up is kept with the run: a
                    // relaunch counts from the first call, not from its own.
                    let key = deadline_key(self.place.0, &self.place.1);
                    checkpoint_put(&key, due.to_string().as_bytes()).map_err(|refused| {
                        host_failure("a call's deadline could not be recorded", refusal(&refused))
                    })?;
                    Err(Stop::NotYet(vec![wake_at(soonest.min(due))]))
                }
            }
        }
    }

    /// Where a suspended call's deadline is kept: a record of the call's
    /// step on the call's pass, `<frames>_d`.
    fn deadline_key(site: u32, path: &[u32]) -> String {
        place_key(Kind::Deadline, site, path)
    }

    /// In a dry run, what the run's host answers for `call` of `agent`'s
    /// `capability`: the mock's output, or the agent's error. `None` where
    /// the call is to be made for real: the run is no dry run, or the host
    /// says to.
    ///
    /// This is the one place a dry run differs in the guest: every other
    /// effect is answered by the dry run's host through `runtara:api` as a
    /// run's host answers it.
    fn dry_run_answer(call: &Call, agent: &str, capability: &str) -> Option<Answer> {
        if !DRY_RUN.get() {
            return None;
        }
        // The host traces the call after what the run reported before it.
        flush_events();
        let mut request = json!({
            "agentId": agent,
            "capabilityId": capability,
            "input": call.input,
        });
        // The step, as its events name it: the host keys the mock by it.
        if let Some(step) = &call.step {
            let scope = tables::site(call.site)
                .and_then(|site| site.group)
                .and_then(|group| scopes(group, step, &call.path).0);
            let indices = &call.path[..call.path.len().min(step.path.len())];
            request["step"] = json!({
                "stepId": step.step_id,
                "stepType": step.kind,
                "scopeId": scope,
                "loopIndices": indices,
            });
        }
        let answer = match run::dry_run_answer(request.to_string().as_bytes()) {
            Ok(answer) => answer,
            Err(refused) => {
                // The dry run cannot answer the call (no mock, a bad one):
                // it ends here, as its host recorded, and no `try` in the
                // workflow catches it (the plug aborts the run).
                fault("the dry run refused an agent call", &refused);
                return Some(Err(host_failure(
                    "the dry run refused the call",
                    refusal(&refused),
                )));
            }
        };
        // An answer this module does not know ends the run as a refusal
        // does: it is never taken for "call it for real", nor for an error
        // the workflow could catch.
        let unknown = |what: &str, reason: String| {
            fault_for(format!("{what}: {reason}"));
            Some(Err(host_failure(what, reason)))
        };
        let mut answer: Value = match serde_json::from_slice(&answer) {
            Ok(answer) => answer,
            Err(reason) => return unknown("the dry-run answer is not JSON", reason.to_string()),
        };
        if let Some(output) = answer.get_mut("output") {
            return Some(Ok(output.take()));
        }
        if let Some(Value::Object(error)) = answer.get_mut("error") {
            let mut error = std::mem::take(error);
            error.insert("agentId".to_string(), json!(agent));
            error.insert("capabilityId".to_string(), json!(capability));
            error.entry("severity").or_insert_with(|| json!("error"));
            return Some(Err(Stop::Error(Value::Object(error))));
        }
        if answer["real"] == true {
            return None;
        }
        // The call the run was making when it parked, still under way (an
        // upgrade check's answer): the run suspends on it, as it would until
        // the call ends, and its other calls go on.
        if answer["underWay"] == true {
            return Some(Err(Stop::NotYet(vec![wake_on_resume()])));
        }
        unknown(
            "the dry-run answer is not one this run knows",
            answer.to_string(),
        )
    }

    /// Start `(<agent>/<capability> {..inputs} {:connection .. :timeout-ms ..})`:
    /// the call under way, or its answer where it has one already.
    ///
    /// The time is read only for a call that names a limit or is under a
    /// deadline; any other has no limit of its own.
    fn start_agent(call: &Call, invoke: Invoke) -> Started {
        let begun = || -> Result<Started, Stop> {
            let Some((agent, capability)) = call.effect.split_once('/') else {
                return Err(error(
                    "EFFECT_NOT_SUPPORTED",
                    format!("`{}` names no effect", call.effect),
                    "permanent",
                ));
            };
            // A dry run's host answers the call, unless it is to be made.
            if let Some(answer) = dry_run_answer(call, agent, capability) {
                return Ok(Started::Answered(answer));
            }
            // An agent that may suspend is called inside an operation, and
            // always has a time limit: its time may run over many launches.
            let suspends = settings(|settings| settings.suspending.contains(&call.effect));
            // A call that acts on other runs is made inside an operation
            // too: the host names what it does by the operation, so a
            // relaunch that makes the call again does it once.
            let scoped =
                suspends || settings(|settings| settings.operation_scoped.contains(&call.effect));
            // The sooner of the call's own limit and the deadline it is under.
            let own = call.options["timeout-ms"].as_u64();
            let mut limit = None;
            // Whether the limit is that of a form around the call, not the
            // call's own.
            let mut under_deadline = false;
            if own.is_some() || call.expiry.is_some() || suspends {
                let now = clock()?;
                let mut timeout = own.unwrap_or(DEFAULT_AGENT_TIMEOUT_MS);
                if let Some(expiry) = call.expiry {
                    let left = (expiry.max(0) as u64).saturating_sub(now);
                    if left == 0 {
                        return Err(form_timed_out(call.site).unwrap_or_else(|| {
                            error(
                                "STEP_TIMEOUT",
                                "the call's deadline had passed before it was made",
                                "transient",
                            )
                        }));
                    }
                    under_deadline = left <= timeout;
                    timeout = timeout.min(left);
                }
                limit = Some((now.saturating_add(timeout), timeout));
            }
            // A call that suspended before keeps the time it was first given.
            if suspends && let Some((due, timeout)) = limit {
                let recorded = checkpoints::get(&deadline_key(call.site, &call.path))
                    .map_err(|refused| {
                        host_failure("a call's deadline could not be read", refusal(&refused))
                    })?
                    .and_then(|bytes| serde_json::from_slice::<u64>(&bytes).ok());
                limit = Some((recorded.unwrap_or(due), timeout));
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
            // The operation is the call's place, under the key the way in
            // use gives an agent's step. What it kept of an earlier launch is
            // the agent's to have back, in place of anything the workflow
            // put under that name.
            let mut input = input;
            let mut operation = None;
            if scoped {
                let key = call.frame_key();
                let entered = operations::enter(&key, 1, suspends).map_err(|refused| {
                    error(
                        if suspends {
                            runtara_agent_suspension::SUSPENSION_UNSUPPORTED
                        } else {
                            "AGENT_OPERATION_SCOPE"
                        },
                        format!(
                            "`{agent}/{capability}` is called inside an operation, which could \
                             not be entered: {}",
                            refusal(&refused)
                        ),
                        "permanent",
                    )
                })?;
                // Only what the agent needs of the operation: its id where
                // the agent acts under it, what it kept where the agent
                // suspended. Nothing the workflow put there reaches the agent.
                if let Value::Object(fields) = &mut input {
                    let mut given = serde_json::Map::new();
                    if !suspends {
                        given.insert("id".to_string(), json!(entered.operation_id));
                    }
                    if let Some(kept) = &entered.continuation {
                        given.insert(
                            "continuation".to_string(),
                            json!(runtara_agent_suspension::encode_continuation(kept)),
                        );
                    }
                    if given.is_empty() {
                        fields.remove(runtara_agent_suspension::OPERATION_INPUT_KEY);
                    } else {
                        fields.insert(
                            runtara_agent_suspension::OPERATION_INPUT_KEY.to_string(),
                            Value::Object(given),
                        );
                    }
                }
                operation = Some(entered.operation_id);
            }
            let name: Box<str> = capability.into();
            let input: Box<[u8]> = input.to_string().into_bytes().into();
            let mut result = Box::new(InvokeResult([0; 88]));
            // SAFETY: the compiler hands this function an agent's `invoke`,
            // lowered asynchronously; what it is given and where it writes
            // are kept until the call has returned.
            let status = unsafe {
                invoke(
                    name.as_ptr(),
                    name.len(),
                    input.as_ptr(),
                    input.len(),
                    result.0.as_mut_ptr(),
                )
            };
            let call = Running {
                subtask: status >> 4,
                agent: agent.to_string(),
                capability: capability.to_string(),
                limit,
                operation,
                suspends,
                under_deadline,
                place: (call.site, call.path.clone()),
                _capability: name,
                _input: input,
                result,
            };
            if status & 0xf == RETURNED {
                // The agent answered without giving way: there is nothing
                // to wait on.
                let now = match limit {
                    Some(_) => Some(clock()?),
                    None => None,
                };
                // SAFETY: the call has returned, so its result is written.
                return Ok(Started::Answered(unsafe { call.answer(now) }));
            }
            Ok(Started::Running(call))
        };
        begun().unwrap_or_else(|stop| Started::Answered(Err(stop)))
    }

    impl Running {
        /// What the call gave, now that it has returned. One that took
        /// longer than its limit fails as one that timed out, whatever it
        /// answered: an agent that does not give way while it works cannot
        /// be asked to stop, and is only found late once it has returned.
        ///
        /// # Safety
        ///
        /// The call has returned, so its result is written; it is read once.
        unsafe fn answer(self, now: Option<u64>) -> Answer {
            // SAFETY: the caller's promise.
            let ended = unsafe { ended(&self.result) };
            match (self.limit, now) {
                (Some((due, _)), Some(now)) if now > due => {
                    if let Some(operation) = self.operation.as_deref() {
                        leave(operation, true)?;
                    }
                    Err(self.timed_out())
                }
                _ => self.ended(ended, now),
            }
        }

        fn timed_out(&self) -> Stop {
            if self.under_deadline
                && let Some(stop) = form_timed_out(self.place.0)
            {
                return stop;
            }
            let (agent, capability) = (&self.agent, &self.capability);
            let timeout = self.limit.map_or(0, |(_, timeout)| timeout);
            timed_out(
                agent,
                capability,
                format!("`{agent}/{capability}` did not answer within {timeout} ms"),
            )
        }

        /// Ask the call to stop, and give it up: its time is up. The call is
        /// in no waitable set.
        ///
        /// # Safety
        ///
        /// The canonical ABI's: the subtask is this call's, and is dropped
        /// here.
        unsafe fn cut_short(self) -> Answer {
            // SAFETY: the caller's promise. A call that returned while it
            // was being asked to stop wrote its result, which is freed.
            unsafe {
                if subtask_cancel(self.subtask) == RETURNED {
                    drop(ended(&self.result));
                }
                subtask_drop(self.subtask);
            }
            if let Some(operation) = self.operation.as_deref() {
                leave(operation, true)?;
            }
            Err(self.timed_out())
        }

        /// Ask the call to stop, and give it up: the run is cancelled. It
        /// answers as every effect does once the run is to stop, and never
        /// as an error of the call's. The call is in no waitable set.
        ///
        /// # Safety
        ///
        /// As [`Running::cut_short`].
        unsafe fn given_up(self) -> Answer {
            // SAFETY: the caller's promise, as in `cut_short`.
            unsafe {
                if subtask_cancel(self.subtask) == RETURNED {
                    drop(ended(&self.result));
                }
                subtask_drop(self.subtask);
            }
            if let Some(operation) = self.operation.as_deref() {
                leave(operation, true)?;
            }
            Err(Stop::NotYet(vec![wake_on_resume()]))
        }
    }

    /// The clock, or the end of time where it cannot be read: the run has
    /// faulted, and every call with a limit is given up.
    fn now_or_fault() -> u64 {
        now().unwrap_or(u64::MAX)
    }

    /// Wait until each of `tickets` has an answer. The calls under way are
    /// waited on together, so they overlap; where one has a time limit the
    /// host's timer is waited on beside them, and a call whose time is up is
    /// asked to stop and fails as one that timed out. The run's cancel is
    /// waited for beside them too: once it comes, every call under way is
    /// asked to stop and given up, and the run stops.
    ///
    /// The workflow's entry is an `async func`, which is why it may block
    /// here although it is lifted synchronously.
    fn wait_for(tickets: &[u32]) {
        STARTED.with(|started| {
            let mut started = started.borrow_mut();
            let under_way = |started: &std::collections::HashMap<u32, Started>| -> Vec<u32> {
                tickets
                    .iter()
                    .copied()
                    .filter(|ticket| matches!(started.get(ticket), Some(Started::Running(_))))
                    .collect()
            };
            if under_way(&started).is_empty() {
                return;
            }
            // The run waits: what it reported so far is sent first.
            flush_events();
            // SAFETY: the canonical ABI's own functions, called as it says:
            // a subtask is in the set while it is waited on, and is taken
            // out of it before it is asked to stop or dropped.
            unsafe {
                let set = waitable_set_new();
                for ticket in under_way(&started) {
                    if let Some(Started::Running(call)) = started.get(&ticket) {
                        waitable_join(call.subtask, set);
                    }
                }
                let mut watch = None;
                let mut cancelled = false;
                loop {
                    let running = under_way(&started);
                    if running.is_empty() {
                        break;
                    }
                    if cancelled {
                        // The run is cancelled: every call under way is
                        // given up, and the run stops at its next call.
                        STOPPING.set(true);
                        for ticket in running {
                            if let Some(Started::Running(call)) = started.remove(&ticket) {
                                waitable_join(call.subtask, 0);
                                started.insert(ticket, Started::Answered(call.given_up()));
                            }
                        }
                        break;
                    }
                    if watch.is_none() {
                        match CancelWatch::start(set) {
                            Watched::Waiting(waiting) => watch = Some(waiting),
                            Watched::Cancelled => {
                                cancelled = true;
                                continue;
                            }
                            Watched::Nothing => {}
                        }
                    }
                    // The soonest limit among the calls under way.
                    let due = running
                        .iter()
                        .filter_map(|ticket| match started.get(ticket) {
                            Some(Started::Running(call)) => call.limit.map(|(due, _)| due),
                            _ => None,
                        })
                        .min();
                    let mut timer = None;
                    if let Some(due) = due {
                        let now = now_or_fault();
                        if due <= now {
                            // Every call whose time is up is given up.
                            for ticket in running {
                                let overdue = matches!(started.get(&ticket),
                                    Some(Started::Running(call))
                                        if call.limit.is_some_and(|(due, _)| due <= now));
                                if overdue
                                    && let Some(Started::Running(call)) = started.remove(&ticket)
                                {
                                    waitable_join(call.subtask, 0);
                                    started.insert(ticket, Started::Answered(call.cut_short()));
                                }
                            }
                            continue;
                        }
                        let status = sleep_started(due - now);
                        if status & 0xf != RETURNED {
                            timer = Some(status >> 4);
                            waitable_join(status >> 4, set);
                        } else {
                            // The time passed as it was asked for.
                            continue;
                        }
                    }
                    let mut event = [0_u32; 2];
                    let code = waitable_set_wait(set, event.as_mut_ptr());
                    let (subtask, state) = (event[0], event[1]);
                    let watched = watch.as_ref().map(|watch| watch.subtask);
                    if code == EVENT_SUBTASK && state == RETURNED && Some(subtask) == watched {
                        waitable_join(subtask, 0);
                        if let Some(answered) = watch.take() {
                            cancelled = matches!(answered.answered(), Watched::Cancelled);
                        }
                    } else if code == EVENT_SUBTASK && state == RETURNED && Some(subtask) != timer {
                        let ticket = running.iter().copied().find(|ticket| {
                            matches!(started.get(ticket),
                                Some(Started::Running(call)) if call.subtask == subtask)
                        });
                        if let Some(ticket) = ticket
                            && let Some(Started::Running(call)) = started.remove(&ticket)
                        {
                            waitable_join(subtask, 0);
                            subtask_drop(subtask);
                            let now = call.limit.map(|_| now_or_fault());
                            started.insert(ticket, Started::Answered(call.answer(now)));
                        }
                    }
                    // The timer is stopped where it did not ring, and the
                    // limits are looked at again either way.
                    if let Some(timer) = timer {
                        waitable_join(timer, 0);
                        if !(code == EVENT_SUBTASK && subtask == timer && state == RETURNED) {
                            subtask_cancel(timer);
                        }
                        subtask_drop(timer);
                    }
                }
                if let Some(watch) = watch {
                    waitable_join(watch.subtask, 0);
                    watch.stop();
                }
                // A cancel that came as the last call answered still stops
                // the run, at its next call.
                if cancelled {
                    STOPPING.set(true);
                }
                waitable_set_drop(set);
            }
        });
    }

    /// Give up every call that was started and never waited for: none is
    /// left under way when the run ends.
    fn abandon_started() {
        let left: Vec<Started> =
            STARTED.with(|started| started.borrow_mut().drain().map(|(_, call)| call).collect());
        for call in left {
            if let Started::Running(call) = call {
                // SAFETY: the subtask is the call's, and is in no set.
                drop(unsafe { call.cut_short() });
            }
        }
    }

    /// The answer of a call that was started, once it has one.
    fn take(ticket: u32) -> Answer {
        match STARTED.with(|started| started.borrow_mut().remove(&ticket)) {
            Some(Started::Answered(answer)) => answer,
            Some(Started::Running(_)) | None => Err(host_failure(
                "a call's answer could not be taken",
                "the workflow took a call it had not started or waited for",
            )),
        }
    }

    fn ticket_for(started: Started) -> u32 {
        let ticket = NEXT_TICKET.get() + 1;
        NEXT_TICKET.set(ticket);
        STARTED.with(|calls| calls.borrow_mut().insert(ticket, started));
        ticket
    }

    /// The function every agent's call is answered by. The workflow's module
    /// imports the agent's `invoke` and holds it in the function table; the
    /// call hands over its place there, which on this target is what a
    /// function pointer is. The call is started, waited for and taken.
    ///
    /// # Safety
    ///
    /// The compiled workflow's promise, as for any effect; and `invoke` is
    /// the place in the table of an agent's `invoke`, lowered asynchronously.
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
                |call| {
                    let ticket = ticket_for(start_agent(call, invoke));
                    wait_for(&[ticket]);
                    take(ticket)
                },
            )
        }
    }

    /// Start an agent's call ahead of its turn, for parallel bodies: what it
    /// gives is the ticket the call's answer is taken under.
    ///
    /// # Safety
    ///
    /// As [`effect_agent`], without `out`.
    #[unsafe(export_name = "runtara_effect.agent!start")]
    pub unsafe extern "C" fn effect_agent_start(
        site: u32,
        path: *const u32,
        path_len: u32,
        args: *const u8,
        args_len: u32,
        expiry: i64,
        invoke: usize,
    ) -> i32 {
        // SAFETY: the compiled workflow's promise.
        let started = unsafe {
            let call = call_of((site, path, path_len), (args, args_len), expiry);
            match refused() {
                Some(stop) => Started::Answered(Err(stop)),
                None => start_agent(&call, std::mem::transmute::<usize, Invoke>(invoke)),
            }
        };
        ticket_for(started) as i32
    }

    /// Wait for the calls started under the `count` tickets at `tickets`.
    ///
    /// # Safety
    ///
    /// The compiled workflow's promise: `tickets` has `count` integers.
    #[unsafe(export_name = "runtara.wait")]
    pub unsafe extern "C" fn effect_wait(tickets: *const u32, count: u32) {
        // SAFETY: the compiled workflow's promise.
        wait_for(unsafe { std::slice::from_raw_parts(tickets, count as usize) });
    }

    /// The answer of the call started under `ticket`, as a call gives it.
    ///
    /// # Safety
    ///
    /// The compiled workflow's promise: `out` holds two integers.
    #[unsafe(export_name = "runtara.take")]
    pub unsafe extern "C" fn effect_take(ticket: u32, out: *mut u32) -> i32 {
        // SAFETY: the compiled workflow's promise.
        unsafe { write_answer(take(ticket), out) }
    }

    // ------------------------------------------------------------------
    // A workflow published as an agent
    // ------------------------------------------------------------------

    /// An error of a child run's call, with the call it came from.
    fn child_error(call: &Call, code: &str, message: String, category: &str) -> Stop {
        let (agent, capability) = call.effect.split_once('/').unwrap_or((&call.effect, ""));
        Stop::Error(json!({
            "code": code,
            "message": message,
            "category": category,
            "severity": "error",
            "retryable": false,
            "agentId": agent,
            "capabilityId": capability,
        }))
    }

    /// The child run could not be started or read: what the API said.
    fn child_unavailable(call: &Call, what: &str, refused: &ApiError) -> Stop {
        child_error(
            call,
            "CHILD_RUN_UNAVAILABLE",
            format!(
                "the child run of `{}` {what}: {}",
                call.effect,
                refusal(refused)
            ),
            "transient",
        )
    }

    /// What is kept of a child run's call across launches, at the place an
    /// agent's call keeps its deadline: when the call was first made, which
    /// names the child it started, and when its time is up. A retry from a
    /// step clears it, and the call then starts another child.
    fn child_call(call: &Call) -> Result<(u64, Option<u64>), Stop> {
        let key = deadline_key(call.site, &call.path);
        let recorded = checkpoints::get(&key).map_err(|refused| {
            host_failure("a child run's record could not be read", refusal(&refused))
        })?;
        if let Some(bytes) = recorded {
            let record: Value = serde_json::from_slice(&bytes)
                .map_err(|reason| host_failure("a child run's record is unreadable", reason))?;
            return match record["since"].as_u64() {
                Some(since) => Ok((since, record["due"].as_u64())),
                None => Err(host_failure(
                    "a child run's record is unreadable",
                    "it does not say when the call was made",
                )),
            };
        }
        let now = clock()?;
        // The sooner of the call's own limit and the deadline it is under.
        // A call that names neither has no limit: its child may wait long.
        let own = call.options["timeout-ms"]
            .as_u64()
            .map(|timeout| now.saturating_add(timeout));
        let under = call.expiry.map(|expiry| expiry.max(0) as u64);
        let due = match (own, under) {
            (Some(own), Some(under)) => Some(own.min(under)),
            (own, under) => own.or(under),
        };
        checkpoint_put(
            &key,
            json!({"since": now, "due": due}).to_string().as_bytes(),
        )
        .map_err(|refused| {
            host_failure(
                "a child run's call could not be recorded",
                refusal(&refused),
            )
        })?;
        Ok((now, due))
    }

    /// `(<agent>/<capability> {..inputs} {:timeout-ms ..})` where the agent
    /// is a workflow published as one: the output of the published workflow,
    /// run as a child run of this one.
    ///
    /// The child is started once for the call's place and pass, however often
    /// the run is launched: the host finds the child a launch before this one
    /// started. While it runs, the run suspends on a wait for it. When the
    /// call's time is up first, the child is cancelled and the call fails
    /// with `AGENT_TIMEOUT`. A start the tenant has no room for is tried
    /// again when the host says to.
    fn child_run(call: &Call) -> Answer {
        // A dry run's host answers the call, unless it is to be made.
        let (agent, capability) = call.effect.split_once('/').unwrap_or((&call.effect, ""));
        if let Some(answer) = dry_run_answer(call, agent, capability) {
            return answer;
        }
        let binding = settings(|settings| {
            settings
                .child_runs
                .iter()
                .find(|(effect, _)| *effect == call.effect)
                .map(|(_, binding)| binding.clone())
        });
        let Some(binding) = binding else {
            return Err(error(
                "EFFECT_NOT_SUPPORTED",
                format!("`{}` names no workflow published as an agent", call.effect),
                "permanent",
            ));
        };
        let key = call.frame_key();
        let (since, due) = child_call(call)?;
        // Given up at the deadline of a form around the call, the call
        // fails as that form's timeout; at its own limit, as its own.
        let under_deadline = call
            .expiry
            .zip(due)
            .is_some_and(|(expiry, due)| expiry.max(0) as u64 <= due);
        let timed_out = || {
            under_deadline
                .then(|| form_timed_out(call.site))
                .flatten()
                .unwrap_or_else(|| {
                    child_error(
                        call,
                        "AGENT_TIMEOUT",
                        format!(
                            "the child run of `{}` did not end within its time",
                            call.effect
                        ),
                        "timeout",
                    )
                })
        };
        let started = tasks::start(
            &binding,
            &tasks::Entry::Workflow,
            call.input.to_string().as_bytes(),
            &tasks::InvocationContext {
                path: format!("{key}#{since}"),
                attempt: 1,
            },
        );
        let task = match started {
            Ok(task) => task,
            // The tenant has no room for another run now: the run suspends,
            // and starts the child when it is launched again.
            Err(refused) if refused.code == "capacity" && refused.retry_after_ms.is_some() => {
                let now = clock()?;
                if due.is_some_and(|due| now >= due) {
                    return Err(timed_out());
                }
                let again = now.saturating_add(refused.retry_after_ms.unwrap_or(0));
                return Err(Stop::NotYet(vec![wake_at(
                    due.map_or(again, |due| again.min(due)),
                )]));
            }
            Err(refused) => return Err(child_unavailable(call, "could not be started", &refused)),
        };
        // The task (which cancels a child that still runs) and its wait go.
        let release = || -> Result<(), Stop> {
            tasks::release(&task)
                .map_err(|refused| child_unavailable(call, "could not be released", &refused))?;
            waits::release(&key)
                .map_err(|refused| child_unavailable(call, "could not be released", &refused))
        };
        let read = || {
            tasks::outcome(&task, 0)
                .map_err(|refused| child_unavailable(call, "could not be read", &refused))
        };
        // Given up at its own limit, the call cancels its child. Given up at
        // the limit of a form around it, it leaves the child be: the form
        // has failed, and the children still running are cancelled when the
        // run ends, as the way in use leaves a Split's. One that ends in
        // the meantime has completed.
        let give_up = || -> Result<(), Stop> {
            if under_deadline {
                waits::release(&key)
                    .map_err(|refused| child_unavailable(call, "could not be released", &refused))
            } else {
                release()
            }
        };
        let mut outcome = read()?;
        if outcome.is_none() {
            if due.is_some_and(|due| clock().is_ok_and(|now| now >= due)) {
                give_up()?;
                return Err(timed_out());
            }
            let request = json!({"instanceIds": [task], "mode": "all", "deadlineMs": due});
            // A wait begins here: its host knows the run's steps up to it.
            flush_events();
            let wait = waits::register(&key, request.to_string().as_bytes())
                .map(|wait| outcome_json(&wait))
                .map_err(|refused| child_unavailable(call, "could not be waited for", &refused))?;
            if wait["resolution"].is_null() {
                // The run is woken when the child ends, and when the call's
                // time is up, which is when the child is cancelled.
                return match wait["waitId"].as_str() {
                    Some(id) => Err(Stop::NotYet(
                        std::iter::once(wake_instances(id))
                            .chain(due.map(wake_at))
                            .collect(),
                    )),
                    None => Err(host_failure("a wait for a child run has no id", wait)),
                };
            }
            // The wait is over: the child ended meanwhile, or its time is up.
            outcome = read()?;
        }
        let Some(outcome) = outcome else {
            give_up()?;
            return Err(timed_out());
        };
        release()?;
        match outcome {
            tasks::TaskOutcome::Completed(output) => serde_json::from_slice(&output)
                .map_err(|reason| host_failure("a child run's output is not JSON", reason)),
            tasks::TaskOutcome::Failed(info) => {
                let (agent, capability) = call.effect.split_once('/').unwrap_or((&call.effect, ""));
                Err(Stop::Error(agent_error(info, agent, capability)))
            }
            tasks::TaskOutcome::Cancelled => Err(child_error(
                call,
                "CANCELLED",
                format!("the child run of `{}` was cancelled", call.effect),
                "cancellation",
            )),
            tasks::TaskOutcome::TimedOut => Err(timed_out()),
            // A child is a run of its own: one that suspends stays a run,
            // and is never reported as suspended here.
            tasks::TaskOutcome::Trapped(_) | tasks::TaskOutcome::Suspended(_) => Err(child_error(
                call,
                "CHILD_RUN_TRAPPED",
                format!("the child run of `{}` trapped", call.effect),
                "permanent",
            )),
        }
    }

    effect!(effect_child_run, "runtara_effect.child-run", child_run);

    /// Start a child run ahead of its turn, for parallel bodies: every body's
    /// child is started before the run suspends on any. What it gives is the
    /// ticket the call's answer is taken under.
    ///
    /// # Safety
    ///
    /// The compiled workflow's promise, as for any effect.
    #[unsafe(export_name = "runtara_effect.child-run!start")]
    pub unsafe extern "C" fn effect_child_run_start(
        site: u32,
        path: *const u32,
        path_len: u32,
        args: *const u8,
        args_len: u32,
        expiry: i64,
    ) -> i32 {
        // SAFETY: the compiled workflow's promise.
        let call = unsafe { call_of((site, path, path_len), (args, args_len), expiry) };
        let answer = match refused() {
            Some(stop) => Err(stop),
            None => child_run(&call),
        };
        ticket_for(Started::Answered(answer)) as i32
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

    /// The error an abort ends the run with: permanent and not to be
    /// retried, whatever it says (the durable plug's name no category).
    fn aborted(abort: Value) -> Value {
        let mut error = match abort {
            Value::Object(error) => error,
            other => {
                let mut error = serde_json::Map::new();
                error.insert("message".into(), other);
                error
            }
        };
        error
            .entry("code")
            .or_insert_with(|| json!("WORKFLOW_ABORTED"));
        error
            .entry("message")
            .or_insert_with(|| json!("the run was aborted"));
        error.insert("category".into(), json!("permanent"));
        error.insert("retryable".into(), json!(false));
        Value::Object(error)
    }

    struct Entry;

    fn execute_workflow(input: &[u8], info: &run::RunInfo) -> Outcome {
        let host_error =
            |message: String| error_info(&error_value("HOST_ERROR", message, "transient"));
        let input = match workflow_input(input, info) {
            Ok(value) => value.to_string(),
            Err(reason) => {
                return Outcome::Failed(error_info(&error_value(
                    "WORKFLOW_INPUT_INVALID",
                    reason,
                    "permanent",
                )));
            }
        };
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
        abandon_started();
        if let Some(reason) = faulted() {
            return Outcome::Failed(host_error(reason));
        }
        match status {
            1 => Outcome::Completed(text),
            0 => Outcome::Failed(error_info(&outcome_json(&text))),
            // Suspended: the run is launched again when any of these
            // comes about. What it has done is in its checkpoints.
            2 => match wakes_of(&outcome_json(&text)) {
                wakes if wakes.is_empty() => Outcome::Failed(error_info(&error_value(
                    "WORKFLOW_SUSPENSION_INVALID",
                    "the workflow suspended and named nothing that would wake it",
                    "permanent",
                ))),
                wakes => Outcome::Suspended(wakes),
            },
            // Aborted by the plug: the run's records are not this program's
            // to read. Launched again, it would abort again.
            3 => Outcome::Failed(error_info(&aborted(outcome_json(&text)))),
            other => Outcome::Failed(error_info(&error_value(
                "WORKFLOW_STATUS_INVALID",
                format!("the workflow ended with the status {other}"),
                "permanent",
            ))),
        }
    }

    impl Guest for Entry {
        fn run() -> Result<(), ()> {
            let host_error =
                |message: String| error_info(&error_value("HOST_ERROR", message, "transient"));
            // Read `run::info()` before `run::input()` so the fresh-launch
            // checkpoint-miss hint returned on `GET /v1/run/input` is not
            // cleared by `GET /v1/run`.
            let info = match run::info() {
                Ok(info) => info,
                Err(error) => {
                    let outcome = Outcome::Failed(host_error(format!(
                        "the run could not be read: {}",
                        error.message
                    )));
                    flush_events();
                    return run::post_outcome(&outcome).map_err(|_| ());
                }
            };
            INSTANCE.with(|id| id.borrow_mut().clone_from(&info.instance_id));
            DRY_RUN.set(info.dry_run);
            let input = run::input().map_err(|_| ())?;
            let outcome = execute_workflow(&input, &info);
            flush_events();
            run::post_outcome(&outcome).map_err(|_| ())
        }
    }

    crate::bindings::export!(Entry with_types_in crate::bindings);
}

#[cfg(test)]
mod tests {
    /// A dry run differs from a run in the guest in one place: the answer
    /// its host gives an agent's call. Every other effect is answered by the
    /// dry run's host as any run's host answers it, so nothing else reads
    /// whether the run is a dry run.
    #[test]
    fn only_an_agent_call_asks_whether_the_run_is_a_dry_run() {
        let source = include_str!("lib.rs");
        let body = |name: &str| {
            let start = source
                .find(&format!("fn {name}("))
                .unwrap_or_else(|| panic!("no `{name}`"));
            let end = source[start..]
                .find("\n    }\n")
                .map(|end| start + end)
                .unwrap_or_else(|| panic!("no end of `{name}`"));
            start..end
        };
        let reads: Vec<usize> = source
            // Spelled apart, so that this test is not one of the reads.
            .match_indices(concat!("DRY_RUN", ".get()"))
            .map(|(at, _)| at)
            .collect();
        let answer = body("dry_run_answer");
        assert_eq!(reads.len(), 1, "DRY_RUN is read at {reads:?}");
        assert!(
            answer.contains(&reads[0]),
            "DRY_RUN is read outside dry_run_answer"
        );
        // And it is set once, from what the run says of itself.
        assert_eq!(source.matches(concat!("DRY_RUN", ".set(")).count(), 1);
    }

    #[test]
    fn step_inputs_capture_preserves_fields_and_connection_id() {
        let args = serde_json::json!({
            "input": {
                "url": "https://service.test/orders",
                "method": "POST",
                "model": "gpt-4o",
                "prompt": "hello",
            },
            "options": {
                "connection": "conn_openai_1",
                "max-retries": 2,
                "timeout-ms": 5000,
            }
        })
        .to_string()
        .into_bytes();

        let inputs = super::step_inputs::from_args(&args).expect("inputs captured");
        assert_eq!(
            inputs,
            serde_json::json!({
                "url": "https://service.test/orders",
                "method": "POST",
                "model": "gpt-4o",
                "prompt": "hello",
                "connectionId": "conn_openai_1",
            })
        );
    }

    #[test]
    fn step_inputs_handles_null_and_missing_connection() {
        assert_eq!(super::step_inputs::from_args(br#"{"input": null}"#), None);
        assert_eq!(
            super::step_inputs::from_args(
                br#"{"input": null, "options": {"connection": "conn-1"}}"#
            ),
            Some(serde_json::json!({"connectionId": "conn-1"}))
        );
        assert_eq!(
            super::step_inputs::from_args(br#"{"input": {"n": 3}, "options": {"connection": ""}}"#),
            Some(serde_json::json!({"n": 3}))
        );
    }

    #[test]
    fn step_inputs_truncates_oversized_strings_preserving_utf8_and_scalars() {
        // Multi-byte UTF-8 characters ('🦀' is 4 bytes each): 1200 chars = 4800 bytes > 4 KiB.
        let oversized_utf8 = "🦀".repeat(1200);
        let oversized_b64 = "A".repeat(12_000);
        let args = serde_json::json!({
            "input": {
                "model": "gpt-4o",
                "url": "https://api.example.test/v1/chat",
                "method": "POST",
                "prompt": oversized_utf8,
                "messages": [
                    {"role": "user", "content": [{"type": "image", "data": oversized_b64}]}
                ]
            },
            "options": {
                "connection": "openai:prod"
            }
        })
        .to_string()
        .into_bytes();

        let inputs = super::step_inputs::from_args(&args).expect("bounded inputs");
        assert_eq!(inputs["connectionId"], "openai:prod");
        assert_eq!(inputs["model"], "gpt-4o");
        assert_eq!(inputs["url"], "https://api.example.test/v1/chat");
        assert_eq!(inputs["method"], "POST");
        assert_eq!(inputs["prompt"]["_truncated"], true);
        assert_eq!(inputs["prompt"]["originalBytes"], 4800);
        assert_eq!(
            inputs["prompt"]["preview"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            super::step_inputs::STEP_INPUT_STRING_PREVIEW_CHARS
        );
        assert_eq!(inputs["messages"][0]["role"], "user");
        assert_eq!(
            inputs["messages"][0]["content"][0]["data"]["_truncated"],
            true
        );
        assert_eq!(
            inputs["messages"][0]["content"][0]["data"]["originalBytes"],
            12_000
        );
        assert!(
            super::step_inputs::json_byte_len(&inputs) <= super::step_inputs::MAX_STEP_INPUT_BYTES
        );
    }

    #[test]
    fn step_inputs_emits_compact_summary_when_total_exceeds_32k() {
        let mut big_input = serde_json::Map::new();
        let chunk = "x".repeat(3_000); // Under 4 KiB per-string cap, but 15 * 3000 > 32 KiB.
        for i in 0..15 {
            big_input.insert(
                format!("field_{i:02}"),
                serde_json::Value::String(chunk.clone()),
            );
        }
        let args = serde_json::json!({
            "input": big_input,
            "options": {"connection": "conn-big"}
        })
        .to_string()
        .into_bytes();

        let inputs = super::step_inputs::from_args(&args).expect("compact summary");
        assert_eq!(inputs["_truncated"], true);
        assert!(
            inputs["originalBytes"].as_u64().unwrap()
                > super::step_inputs::MAX_STEP_INPUT_BYTES as u64
        );
        assert_eq!(inputs["connectionId"], "conn-big");
        let keys = inputs["keys"].as_array().expect("keys array");
        assert!(keys.contains(&serde_json::json!("field_00")));
        assert!(keys.contains(&serde_json::json!("connectionId")));
        assert!(
            super::step_inputs::json_byte_len(&inputs) <= super::step_inputs::MAX_STEP_INPUT_BYTES
        );

        // Even with thousands of keys, the compact summary never exceeds 32 KiB.
        let mut many_keys = serde_json::Map::new();
        for i in 0..5_000 {
            many_keys.insert(format!("very_long_field_name_{i:05}"), serde_json::json!(i));
        }
        let many_args = serde_json::json!({ "input": many_keys })
            .to_string()
            .into_bytes();
        let bounded = super::step_inputs::from_args(&many_args).expect("bounded summary");
        assert_eq!(bounded["_truncated"], true);
        assert!(bounded.get("connectionId").is_none());
        assert!(
            super::step_inputs::json_byte_len(&bounded) <= super::step_inputs::MAX_STEP_INPUT_BYTES
        );
    }

    #[test]
    fn step_inputs_excludes_options_secrets_and_bounds_nested_utf8_and_huge_keys() {
        let secret_args = serde_json::json!({
            "input": {"url": "https://service.test/orders"},
            "options": {
                "connection": "conn-1",
                "secret": "sk-live-should-never-appear",
                "api_key": "raw-api-key"
            }
        });
        let captured = super::step_inputs::from_args_value(&secret_args).expect("captured");
        assert_eq!(
            captured,
            serde_json::json!({"url": "https://service.test/orders", "connectionId": "conn-1"})
        );
        let serialized = captured.to_string();
        assert!(!serialized.contains("sk-live-should-never-appear"));
        assert!(!serialized.contains("raw-api-key"));

        // Huge multi-byte UTF-8 key (> 32 KiB) and oversized connection string are still bounded.
        let mut huge_key_map = serde_json::Map::new();
        huge_key_map.insert("🦀".repeat(9_000), serde_json::json!("ok"));
        let nested = serde_json::json!({
            "input": {
                "deep": { "a": { "b": huge_key_map } },
                "items": vec!["🦀".repeat(500); 25],
            },
            "options": {
                "connection": "🔑".repeat(2_000),
                "secret": "top-secret",
            }
        });
        let bounded = super::step_inputs::from_args_value(&nested).expect("bounded");
        assert_eq!(bounded["_truncated"], true);
        assert!(
            super::step_inputs::json_byte_len(&bounded) <= super::step_inputs::MAX_STEP_INPUT_BYTES
        );
        assert!(!bounded.to_string().contains("top-secret"));
    }
}
