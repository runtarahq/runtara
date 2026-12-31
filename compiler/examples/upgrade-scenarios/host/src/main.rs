// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mock effects provider and shadow-replay host demonstrating workflow upgrade scenarios.
//!
//! Runs 12 real Runtara Lisp `.rt` workflow pairs (`cases/<scenario>/{v1.rt, v2.rt}`) through:
//! 1. Live v1 execution until suspension (parking on a delay or signal wait).
//! 2. Read-only shadow replay of v2 against v1's durable store, producing a typed verdict
//!    (`Pass`, `Warn`, `Decision`, or `Refused`) while guaranteeing zero side effects run.
//! 3. Decision application (`skip`, `map`, or `run`) where applicable, shadow re-check, and
//!    live wake/completion on v2 with assertions on every call, key, and final value.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runtara_compiler::workflow::{Compiled, Description, compile_with};
use runtara_durable_keys::{
    Group as KeyGroup, KeyTables, Site as KeySite, Tables, group_key, inside, own_records,
    parse as parse_key, site_key as format_site_key,
};
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName, EffectSignature,
    ImportName,
};
use runtara_lisp_forms::{Arg, EffectCall, FormCall, Forms, GBinding, GExpr, GPattern, LowerError};
use runtara_plug_durable::{decode_record, encode_skipped};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

// ---------------------------------------------------------------------------
// Custom `:confirm-delay-ms` form (used by case 11 for an in-progress multi-effect step)
// ---------------------------------------------------------------------------

struct ConfirmDelayForm;

impl Forms for ConfirmDelayForm {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        let Arg::Value(delay_ms) = call.option("confirm-delay-ms")? else {
            return None;
        };
        let inner = match call.call(&["confirm-delay-ms"]) {
            Ok(expr) => expr,
            Err(err) => return Some(Err(err)),
        };
        let delay = GExpr::Effect(EffectCall {
            effect: EffectName::parse("runtara.core/delay").expect("valid effect name"),
            input: Box::new(GExpr::map([("durationMs", delay_ms.clone())])),
            options: None,
            span: Some(call.at),
        });
        let body = GExpr::Let {
            bindings: vec![
                GBinding {
                    pattern: GPattern::Ident {
                        name: "__confirmed".to_string(),
                    },
                    value: inner,
                },
                GBinding {
                    pattern: GPattern::Wildcard,
                    value: delay,
                },
            ],
            body: Box::new(GExpr::Local {
                name: "__confirmed".to_string(),
            }),
        };
        Some(Ok(call.as_step(body)))
    }
}

// ---------------------------------------------------------------------------
// Effect declarations & durability key helper over `Description`
// ---------------------------------------------------------------------------

fn decl(
    name: &str,
    module: &str,
    import: &str,
    positional: &[&str],
    required: &[&str],
) -> EffectDeclaration {
    let mut sig = EffectSignature::default();
    for req in required {
        sig.inputs.push(EffectInput::new(*req, None, true));
    }
    EffectDeclaration {
        name: EffectName::parse(name).expect("valid effect name"),
        imports: EffectImports {
            handed: None,
            call: ImportName::new(module, import),
            start: None,
        },
        signature: sig,
        positional: positional.iter().map(|s| (*s).to_string()).collect(),
        kind: None,
        clock: false,
        starts_run: None,
    }
}

fn mock_declarations(require_order_region: bool) -> EffectDeclarations {
    let mut effects = EffectDeclarations::new();
    let order_req: &[&str] = if require_order_region {
        &["id", "region"]
    } else {
        &["id"]
    };
    let all = [
        decl("store/get-order", "mock", "store_get_order", &[], order_req),
        decl("mail/send", "mock", "mail_send", &[], &["to", "subject"]),
        decl("billing/charge", "mock", "billing_charge", &[], &["amount"]),
        decl(
            "billing/charge-full",
            "mock",
            "billing_charge_full",
            &[],
            &["amount"],
        ),
        decl(
            "crm/record-followup",
            "mock",
            "crm_record_followup",
            &[],
            &[],
        ),
        decl("crm/add-vip-tag", "mock", "crm_add_vip_tag", &[], &[]),
        decl("crm/flag-review", "mock", "crm_flag_review", &[], &[]),
        decl("crm/notify-sales", "mock", "crm_notify_sales", &[], &[]),
        decl(
            "support/create-ticket",
            "mock",
            "support_create_ticket",
            &[],
            &[],
        ),
        decl("shipping/create", "mock", "shipping_create", &[], &[]),
        decl(
            "runtara.core/delay",
            "core",
            "delay",
            &["durationMs"],
            &["durationMs"],
        ),
        decl(
            "runtara.core/wait-for-signal",
            "core",
            "wait_for_signal",
            &[],
            &[],
        ),
    ];
    for e in all {
        effects.declare(e).expect("unique effect");
    }
    effects
}

struct DescTables<'a>(&'a Description);

impl Tables for DescTables<'_> {
    fn group(&self, group: u32) -> Option<KeyGroup<'_>> {
        self.0.steps.get(group as usize).map(|g| KeyGroup {
            step_id: &g.step_id,
            parent: g.parent,
            path: &g.path,
        })
    }

    fn site(&self, site: u32) -> Option<KeySite<'_>> {
        self.0.sites.get(site as usize).map(|s| KeySite {
            group: s.group,
            ordinal: s.ordinal,
            path: &s.path,
        })
    }
}

fn describe_wait_key(desc: &Description, site: u32, path: &[u32]) -> (Option<String>, String) {
    let tables = KeyTables::new(&DescTables(desc));
    if let Some(site_info) = desc.sites.get(site as usize)
        && let Some(gid) = site_info.group
    {
        let step_id = desc.steps.get(gid as usize).map(|g| g.step_id.clone());
        if let Ok(key) = group_key(gid, path, &tables, None) {
            return (step_id, key.to_string());
        }
    }
    let key = format_site_key(site, path, &tables)
        .map(|k| k.to_string())
        .unwrap_or_else(|_| format!("_e{site}"));
    (None, key)
}

// ---------------------------------------------------------------------------
// Mock Effects Provider & Wasmtime Host
// ---------------------------------------------------------------------------

type DurableStore = BTreeMap<Vec<u8>, Vec<u8>>;

#[derive(Debug, Clone, PartialEq)]
enum RunOutcome {
    Value(Value),
    Error(Value),
    Suspended(Vec<Value>),
    Aborted(Value),
}

struct HostState {
    description: Description,
    shadow: bool,
    waits_released: bool,
    /// Persistent durable store (cloned into an overlay in shadow mode).
    store: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Keys looked up via `store.get` during this run.
    visited_keys: BTreeSet<Vec<u8>>,
    /// Side-effect calls actually invoked on the mock provider during this run.
    calls: Vec<(String, Value)>,
    /// Lifecycle events emitted by the runtime module.
    events: Vec<Value>,
    /// Counter for deterministic mock IDs.
    next_id: u32,
}

impl HostState {
    fn new(
        description: Description,
        store: BTreeMap<Vec<u8>, Vec<u8>>,
        shadow: bool,
        waits_released: bool,
        next_id: u32,
    ) -> Self {
        Self {
            description,
            shadow,
            waits_released,
            store,
            visited_keys: BTreeSet::new(),
            calls: Vec::new(),
            events: Vec::new(),
            next_id,
        }
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}-{}", self.next_id)
    }

    fn side_effect_names(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|(e, _)| {
                !matches!(
                    e.as_str(),
                    "runtara.core/delay" | "runtara.core/wait-for-signal"
                )
            })
            .map(|(e, _)| e.clone())
            .collect()
    }
}

fn memory(caller: &mut Caller<'_, HostState>) -> wasmtime::Memory {
    match caller.get_export("memory") {
        Some(Extern::Memory(m)) => m,
        _ => panic!("module exports no memory"),
    }
}

fn read_bytes(caller: &mut Caller<'_, HostState>, at: i32, len: i32) -> Vec<u8> {
    let mut buf = vec![0; len as usize];
    memory(caller)
        .read(&*caller, at as usize, &mut buf)
        .expect("read in bounds");
    buf
}

fn read_path(caller: &mut Caller<'_, HostState>, at: i32, len: i32) -> Vec<u32> {
    if len == 0 {
        return Vec::new();
    }
    let bytes = read_bytes(caller, at, len * 4);
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect()
}

fn write_answer(caller: &mut Caller<'_, HostState>, bytes: &[u8], out: i32) {
    let alloc = match caller.get_export("alloc") {
        Some(Extern::Func(f)) => f.typed::<i32, i32>(&*caller).expect("alloc signature"),
        _ => panic!("module exports no alloc"),
    };
    let at = alloc.call(&mut *caller, bytes.len() as i32).expect("alloc");
    let mem = memory(caller);
    mem.write(&mut *caller, at as usize, bytes)
        .expect("write answer");
    let mut pair = [0_u8; 8];
    pair[..4].copy_from_slice(&at.to_le_bytes());
    pair[4..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
    mem.write(&mut *caller, out as usize, &pair)
        .expect("write out pair");
}

fn register_side_effect(
    linker: &mut Linker<HostState>,
    import_name: &str,
    effect_name: &'static str,
    handler: fn(&mut HostState, &Value) -> Value,
) {
    linker
        .func_wrap(
            "mock",
            import_name,
            move |mut caller: Caller<'_, HostState>,
                  _site: i32,
                  _path: i32,
                  _path_len: i32,
                  args: i32,
                  args_len: i32,
                  _expiry: i64,
                  out: i32|
                  -> i32 {
                assert!(
                    !caller.data().shadow,
                    "defense-in-depth violation: side effect `{effect_name}` reached host in shadow mode!"
                );
                let raw = read_bytes(&mut caller, args, args_len);
                let parsed: Value = serde_json::from_slice(&raw).expect("args JSON");
                let input = parsed.get("input").cloned().unwrap_or(Value::Null);
                let answer = handler(caller.data_mut(), &input);
                caller
                    .data_mut()
                    .calls
                    .push((effect_name.to_string(), input));
                write_answer(&mut caller, answer.to_string().as_bytes(), out);
                0
            },
        )
        .expect("define side effect");
}

fn build_linker(engine: &Engine) -> Linker<HostState> {
    let mut linker = Linker::new(engine);

    // Durable store imports
    linker
        .func_wrap(
            "store",
            "get",
            |mut caller: Caller<'_, HostState>, key: i32, key_len: i32, out: i32| -> i32 {
                let key = read_bytes(&mut caller, key, key_len);
                caller.data_mut().visited_keys.insert(key.clone());
                let Some(value) = caller.data().store.get(&key).cloned() else {
                    return 0;
                };
                write_answer(&mut caller, &value, out);
                1
            },
        )
        .expect("store.get");
    linker
        .func_wrap(
            "store",
            "put",
            |mut caller: Caller<'_, HostState>, key: i32, key_len: i32, val: i32, val_len: i32| {
                let key = read_bytes(&mut caller, key, key_len);
                let val = read_bytes(&mut caller, val, val_len);
                // Shadow mode writes only into its throwaway cloned store, never the real one.
                caller.data_mut().store.insert(key, val);
            },
        )
        .expect("store.put");

    // Host mode + step event sink
    linker
        .func_wrap("host", "shadow", |caller: Caller<'_, HostState>| -> i32 {
            i32::from(caller.data().shadow)
        })
        .expect("host.shadow");
    linker
        .func_wrap(
            "events",
            "emit",
            |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
                let bytes = read_bytes(&mut caller, ptr, len);
                let ev: Value = serde_json::from_slice(&bytes).expect("event JSON");
                caller.data_mut().events.push(ev);
            },
        )
        .expect("events.emit");

    // Parkable waits (`delay` and `wait-for-signal`)
    linker
        .func_wrap(
            "core",
            "delay",
            |mut caller: Caller<'_, HostState>,
             site: i32,
             path: i32,
             path_len: i32,
             args: i32,
             args_len: i32,
             _expiry: i64,
             out: i32|
             -> i32 {
                let path = read_path(&mut caller, path, path_len);
                let raw = read_bytes(&mut caller, args, args_len);
                let parsed: Value = serde_json::from_slice(&raw).expect("delay args");
                let duration_ms = parsed["input"]["durationMs"].as_i64().unwrap_or(0);
                if caller.data().waits_released && !caller.data().shadow {
                    caller
                        .data_mut()
                        .calls
                        .push(("runtara.core/delay".to_string(), parsed["input"].clone()));
                    write_answer(&mut caller, b"null", out);
                    return 0;
                }
                let (step_id, key) =
                    describe_wait_key(&caller.data().description, site as u32, &path);
                let wake = json!({
                    "kind": "delay",
                    "stepId": step_id,
                    "key": key,
                    "durationMs": duration_ms,
                });
                write_answer(&mut caller, wake.to_string().as_bytes(), out);
                2
            },
        )
        .expect("core.delay");

    linker
        .func_wrap(
            "core",
            "wait_for_signal",
            |mut caller: Caller<'_, HostState>,
             site: i32,
             path: i32,
             path_len: i32,
             args: i32,
             args_len: i32,
             _expiry: i64,
             out: i32|
             -> i32 {
                let path = read_path(&mut caller, path, path_len);
                let raw = read_bytes(&mut caller, args, args_len);
                let parsed: Value = serde_json::from_slice(&raw).expect("signal args");
                let topic = parsed["input"]["topic"]
                    .as_str()
                    .unwrap_or("signal")
                    .to_string();
                if caller.data().waits_released && !caller.data().shadow {
                    caller.data_mut().calls.push((
                        "runtara.core/wait-for-signal".to_string(),
                        parsed["input"].clone(),
                    ));
                    let answer = json!({"approver": "alice", "topic": topic});
                    write_answer(&mut caller, answer.to_string().as_bytes(), out);
                    return 0;
                }
                let (step_id, key) =
                    describe_wait_key(&caller.data().description, site as u32, &path);
                let wake = json!({
                    "kind": "signal",
                    "stepId": step_id,
                    "key": key,
                    "topic": topic,
                });
                write_answer(&mut caller, wake.to_string().as_bytes(), out);
                2
            },
        )
        .expect("core.wait_for_signal");

    // Mock side-effect providers
    register_side_effect(
        &mut linker,
        "store_get_order",
        "store/get-order",
        |_h, input| {
            let id = input["id"].as_str().unwrap_or("ord-0");
            json!({
                "id": id,
                "email": format!("{id}@example.test"),
                "total": 120,
            })
        },
    );
    register_side_effect(&mut linker, "mail_send", "mail/send", |h, input| {
        json!({
            "messageId": h.alloc_id("msg"),
            "to": input["to"],
            "subject": input["subject"],
        })
    });
    register_side_effect(
        &mut linker,
        "billing_charge",
        "billing/charge",
        |h, input| {
            json!({
                "chargeId": h.alloc_id("ch"),
                "amount": input["amount"],
            })
        },
    );
    register_side_effect(
        &mut linker,
        "billing_charge_full",
        "billing/charge-full",
        |h, input| {
            json!({
                "chargeId": h.alloc_id("chfull"),
                "amount": input["amount"],
            })
        },
    );
    register_side_effect(
        &mut linker,
        "crm_record_followup",
        "crm/record-followup",
        |h, _input| json!({"entryId": h.alloc_id("crm")}),
    );
    register_side_effect(
        &mut linker,
        "crm_add_vip_tag",
        "crm/add-vip-tag",
        |_h, input| json!({"tagged": input["customer"]}),
    );
    register_side_effect(
        &mut linker,
        "crm_flag_review",
        "crm/flag-review",
        |h, _input| json!({"chargeId": h.alloc_id("review")}),
    );
    register_side_effect(
        &mut linker,
        "crm_notify_sales",
        "crm/notify-sales",
        |h, _input| json!({"notified": h.alloc_id("sales")}),
    );
    register_side_effect(
        &mut linker,
        "support_create_ticket",
        "support/create-ticket",
        |h, _input| json!({"ticketId": h.alloc_id("tkt")}),
    );
    register_side_effect(
        &mut linker,
        "shipping_create",
        "shipping/create",
        |h, _input| json!({"trackingId": h.alloc_id("trk")}),
    );

    linker
}

struct CompiledWorkflow {
    compiled: Compiled,
    module: Module,
}

fn execute(
    linker: &Linker<HostState>,
    wf: &CompiledWorkflow,
    host: HostState,
    data: &Value,
) -> (RunOutcome, HostState) {
    let mut store = Store::new(linker.engine(), host);
    let instance = linker
        .instantiate(&mut store, &wf.module)
        .expect("instantiate workflow");
    let mem = instance.get_memory(&mut store, "memory").expect("memory");
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .expect("alloc");
    let input = json!({"data": data}).to_string();
    let at = alloc.call(&mut store, input.len() as i32).expect("alloc");
    mem.write(&mut store, at as usize, input.as_bytes())
        .expect("write input");
    let run = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "run")
        .expect("run");
    let record = run
        .call(&mut store, (at, input.len() as i32))
        .expect("run does not trap") as usize;
    let bytes = mem.data(&store);
    let word = |off: usize| u32::from_le_bytes(bytes[off..off + 4].try_into().expect("4 bytes"));
    let (status, ptr, len) = (
        word(record),
        word(record + 4) as usize,
        word(record + 8) as usize,
    );
    let text: Value = serde_json::from_slice(&bytes[ptr..ptr + len]).expect("result is JSON");
    let outcome = match status {
        1 => RunOutcome::Value(text),
        0 => RunOutcome::Error(text),
        2 => RunOutcome::Suspended(text.as_array().cloned().unwrap_or_default()),
        3 => RunOutcome::Aborted(text),
        other => panic!("unexpected run status {other}: {text}"),
    };
    (outcome, store.into_data())
}

// ---------------------------------------------------------------------------
// Shadow Upgrade Checker & Decision Appliers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum UpgradeVerdict {
    Pass {
        wakes: Vec<Value>,
    },
    WarnWakeChanged {
        v1_wakes: Vec<Value>,
        v2_wakes: Vec<Value>,
    },
    WarnOrphanedEffects {
        wakes: Vec<Value>,
        orphaned_keys: Vec<String>,
    },
    Decision {
        step_id: String,
        group_key: String,
        effect: String,
        result_used: bool,
        caught: bool,
        rename_candidates: Vec<String>,
    },
    Refused {
        code: String,
        detail: Value,
    },
}

/// Group keys recorded in `v1_store` that shadow never visited (excluding sub-records and
/// groups nested inside an already-visited ancestor group).
fn unvisited_group_keys(
    v1_store: &BTreeMap<Vec<u8>, Vec<u8>>,
    visited: &BTreeSet<Vec<u8>>,
) -> Vec<String> {
    let mut result = Vec::new();
    for raw_key in v1_store.keys() {
        let Ok(key_str) = std::str::from_utf8(raw_key) else {
            continue;
        };
        let Ok(parsed) = parse_key(key_str) else {
            continue;
        };
        if parsed.record().is_some() {
            continue;
        }
        if visited.contains(raw_key) {
            continue;
        }
        // If an ancestor group was already replayed as a unit, its inner group keys aren't orphans.
        let ancestor_visited = visited.iter().any(|v| {
            let Ok(vs) = std::str::from_utf8(v) else {
                return false;
            };
            let Ok(vp) = parse_key(vs) else {
                return false;
            };
            vp.record().is_none()
                && inside(&vp.frame_path())
                    .iter()
                    .any(|prefix| prefix.contains(key_str))
        });
        if !ancestor_visited {
            result.push(key_str.to_string());
        }
    }
    result
}

fn check_upgrade(
    linker: &Linker<HostState>,
    v2: &CompiledWorkflow,
    v1_store: &BTreeMap<Vec<u8>, Vec<u8>>,
    v1_wakes: &[Value],
    data: &Value,
) -> UpgradeVerdict {
    // Shadow runs over a cloned snapshot; real `v1_store` is never mutated.
    let shadow_host = HostState::new(
        v2.compiled.description.clone(),
        v1_store.clone(),
        true,
        false,
        100,
    );
    let (outcome, shadow_host) = execute(linker, v2, shadow_host, data);
    assert!(
        shadow_host.side_effect_names().is_empty(),
        "shadow replay must execute zero side effects, ran: {:?}",
        shadow_host.side_effect_names()
    );

    match outcome {
        RunOutcome::Suspended(v2_wakes) => {
            if v2_wakes != v1_wakes {
                return UpgradeVerdict::WarnWakeChanged {
                    v1_wakes: v1_wakes.to_vec(),
                    v2_wakes,
                };
            }
            let orphaned = unvisited_group_keys(v1_store, &shadow_host.visited_keys);
            if !orphaned.is_empty() {
                return UpgradeVerdict::WarnOrphanedEffects {
                    wakes: v2_wakes,
                    orphaned_keys: orphaned,
                };
            }
            UpgradeVerdict::Pass { wakes: v2_wakes }
        }
        RunOutcome::Aborted(detail) => {
            let code = detail["code"].as_str().unwrap_or("ABORTED").to_string();
            if code == "SHADOW_UNRECORDED_EFFECT" {
                let effect = detail["effect"].as_str().unwrap_or_default().to_string();
                let group_key = detail["groupKey"]
                    .as_str()
                    .or_else(|| detail["siteKey"].as_str())
                    .unwrap_or_default()
                    .to_string();
                let step_id = detail["stepId"].as_str().unwrap_or_default().to_string();
                let result_used = detail["resultUsed"].as_bool().unwrap_or(true);
                let caught = detail["caught"].as_bool().unwrap_or(false);

                // Find unvisited v1 group records whose provenance matches `effect`.
                let rename_candidates: Vec<String> =
                    unvisited_group_keys(v1_store, &shadow_host.visited_keys)
                        .into_iter()
                        .filter(|candidate| {
                            v1_store
                                .get(candidate.as_bytes())
                                .and_then(|bytes| decode_record(bytes).ok())
                                .is_some_and(|view| view.meta == effect)
                        })
                        .collect();

                UpgradeVerdict::Decision {
                    step_id,
                    group_key,
                    effect,
                    result_used,
                    caught,
                    rename_candidates,
                }
            } else {
                UpgradeVerdict::Refused { code, detail }
            }
        }
        RunOutcome::Value(v) => UpgradeVerdict::Refused {
            code: "SHADOW_COMPLETED_WITHOUT_PARKING".to_string(),
            detail: v,
        },
        RunOutcome::Error(e) => UpgradeVerdict::Refused {
            code: "SHADOW_FAILED".to_string(),
            detail: e,
        },
    }
}

fn apply_skip(store: &mut BTreeMap<Vec<u8>, Vec<u8>>, group_key: &str, effect: &str) {
    store.insert(group_key.as_bytes().to_vec(), encode_skipped(effect));
}

fn apply_map(store: &mut BTreeMap<Vec<u8>, Vec<u8>>, from_key: &str, to_key: &str) {
    let record = store
        .remove(from_key.as_bytes())
        .unwrap_or_else(|| panic!("missing source key `{from_key}` to map"));
    // Remove any sub-records belonging to `from_key` so no stale orphans remain.
    if let Ok(parsed) = parse_key(from_key) {
        let fp = parsed.frame_path();
        let own = own_records(&fp);
        let inner = inside(&fp);
        store.retain(|k, _| {
            let Ok(ks) = std::str::from_utf8(k) else {
                return true;
            };
            !own.contains(ks) && !inner.iter().any(|p| p.contains(ks))
        });
    }
    store.insert(to_key.as_bytes().to_vec(), record);
}

// ---------------------------------------------------------------------------
// Scenario Harness
// ---------------------------------------------------------------------------

struct Env<'a> {
    engine: &'a Engine,
    linker: &'a Linker<HostState>,
    runtime: &'a [u8],
    cases_dir: PathBuf,
}

impl<'a> Env<'a> {
    fn compile_case(
        &self,
        case_dir: &str,
        file: &str,
        require_order_region: bool,
    ) -> CompiledWorkflow {
        let path = self.cases_dir.join(case_dir).join(file);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let effects = mock_declarations(require_order_region);
        let compiled = compile_with(&source, &effects, &ConfirmDelayForm, self.runtime)
            .unwrap_or_else(|e| panic!("failed to compile {}: {e}", path.display()));
        let module = Module::new(self.engine, &compiled.module).expect("valid compiled module");
        CompiledWorkflow { compiled, module }
    }

    fn run_v1_until_park(
        &self,
        v1: &CompiledWorkflow,
        data: &Value,
    ) -> (Vec<Value>, DurableStore, Vec<String>) {
        let host = HostState::new(
            v1.compiled.description.clone(),
            BTreeMap::new(),
            false,
            false,
            0,
        );
        let (outcome, host) = execute(self.linker, v1, host, data);
        let RunOutcome::Suspended(wakes) = outcome else {
            panic!("expected v1 to park on wait, got {outcome:?}");
        };
        let calls = host.side_effect_names();
        (wakes, host.store, calls)
    }

    fn wake_and_finish(
        &self,
        wf: &CompiledWorkflow,
        store: DurableStore,
        data: &Value,
    ) -> (Value, Vec<String>, DurableStore) {
        let host = HostState::new(wf.compiled.description.clone(), store, false, true, 50);
        let (outcome, host) = execute(self.linker, wf, host, data);
        let RunOutcome::Value(val) = outcome else {
            panic!("expected resumed run to complete with value, got {outcome:?}");
        };
        let calls = host.side_effect_names();
        (val, calls, host.store)
    }
}

fn store_keys(store: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<String> {
    store
        .keys()
        .map(|k| String::from_utf8_lossy(k).into_owned())
        .collect()
}

fn print_header(id: &str, title: &str) {
    println!("\n=== [{id}] {title} ===");
}

fn run_all_scenarios(env: &Env<'_>, filter: Option<&str>) -> usize {
    let mut ran = 0;
    let should_run = |id: &str| filter.is_none_or(|f| id.contains(f));

    // 01: Post-wait change -> PASS
    if should_run("01_post_wait_change") {
        ran += 1;
        print_header("01", "Post-wait change -> PASS");
        let v1 = env.compile_case("01_post_wait_change", "v1.rt", false);
        let v2 = env.compile_case("01_post_wait_change", "v2.rt", false);
        let data = json!({"id": "ord-1"});
        let (wakes, store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls, ["store/get-order", "mail/send"]);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  v1 store keys : {:?}", store_keys(&store));
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(verdict, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        // Only post-wait steps ran; pre-wait `store/get-order` and `send-welcome` replayed.
        assert_eq!(v2_calls, ["mail/send", "crm/record-followup"]);
        assert_eq!(result["version"], 2);
        assert_eq!(result["welcome"], "msg-1");
    }

    // 02: Finished step inputs changed + new pure edits before wait -> PASS
    if should_run("02_finished_step_inputs_and_pure_edit") {
        ran += 1;
        print_header("02", "Finished step inputs changed + pure edits -> PASS");
        let v1 = env.compile_case("02_finished_step_inputs_and_pure_edit", "v1.rt", false);
        let v2 = env.compile_case("02_finished_step_inputs_and_pure_edit", "v2.rt", false);
        let data = json!({"id": "ord-2"});
        let (wakes, store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls, ["store/get-order", "mail/send"]);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(verdict, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        assert!(v2_calls.is_empty(), "finished email must not be resent");
        assert_eq!(
            result,
            json!({"welcome": "msg-1", "tier": "gold", "payable": 105})
        );
    }

    // 03: Parallel branches reordered inside a loop -> PASS (C1)
    if should_run("03_parallel_reordered_in_loop") {
        ran += 1;
        print_header("03", "Parallel branches reordered inside loop -> PASS (C1)");
        let v1 = env.compile_case("03_parallel_reordered_in_loop", "v1.rt", false);
        let v2 = env.compile_case("03_parallel_reordered_in_loop", "v2.rt", false);
        let data = json!({"ids": ["o1", "o2"]});
        let (wakes, store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls.len(), 4);
        println!("  v1 store keys : {:?}", store_keys(&store));
        // C1 check: keys are `rows~0.a` / `rows~0.b`, never `rows~0~0.a`.
        assert!(store.contains_key(b"rows~0.a".as_slice()));
        assert!(store.contains_key(b"rows~0.b".as_slice()));

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(verdict, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        assert!(v2_calls.is_empty());
        assert_eq!(result["version"], 2);
        assert_eq!(result["count"], 2);
    }

    // 04a: New pure branch before wait, matching arm -> PASS
    if should_run("04a_new_pure_branch_matching_arm") {
        ran += 1;
        print_header("04a", "New pure branch before wait (matching arm) -> PASS");
        let v1 = env.compile_case("04a_new_pure_branch_matching_arm", "v1.rt", false);
        let v2 = env.compile_case("04a_new_pure_branch_matching_arm", "v2.rt", false);
        let data = json!({"amount": 500});
        let (wakes, store, _) = env.run_v1_until_park(&v1, &data);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(verdict, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        assert_eq!(v2_calls, ["shipping/create"]);
        assert_eq!(result["fraud"], false);
        assert_eq!(result["charge"], "ch-1");
    }

    // 04b: Pure threshold change flips branch and orphans v1 side effect -> WARN
    if should_run("04b_pure_branch_flipped_orphaned_effect") {
        ran += 1;
        print_header(
            "04b",
            "Pure branch flipped (orphaned v1 side effect) -> WARN",
        );
        let v1 = env.compile_case("04b_pure_branch_flipped_orphaned_effect", "v1.rt", false);
        let v2 = env.compile_case("04b_pure_branch_flipped_orphaned_effect", "v2.rt", false);
        let data = json!({"customer": "cust-1", "total": 150});
        let (wakes, store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls, ["crm/add-vip-tag"]);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(
            verdict,
            UpgradeVerdict::WarnOrphanedEffects {
                wakes,
                orphaned_keys: vec!["add-vip-tag".to_string()],
            }
        );
    }

    // 05: New side effect before wait with unused result -> DECISION (skip or run)
    if should_run("05_new_side_effect_unused_result") {
        ran += 1;
        print_header(
            "05",
            "New side effect (unused result) -> DECISION (skip or run)",
        );
        let v1 = env.compile_case("05_new_side_effect_unused_result", "v1.rt", false);
        let v2 = env.compile_case("05_new_side_effect_unused_result", "v2.rt", false);
        let data = json!({"id": "ord-5", "amount": 250});
        let (wakes, store, _) = env.run_v1_until_park(&v1, &data);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(
            verdict,
            UpgradeVerdict::Decision {
                step_id: "notify-sales".to_string(),
                group_key: "notify-sales".to_string(),
                effect: "crm/notify-sales".to_string(),
                result_used: false,
                caught: false,
                rename_candidates: vec![],
            }
        );

        // Path A: operator picks `skip` -> writes v1 Skipped record -> re-check PASS -> never called.
        let mut skipped_store = store.clone();
        apply_skip(&mut skipped_store, "notify-sales", "crm/notify-sales");
        let recheck = check_upgrade(env.linker, &v2, &skipped_store, &wakes, &data);
        println!("  after skip    : {recheck:?}");
        assert_eq!(
            recheck,
            UpgradeVerdict::Pass {
                wakes: wakes.clone()
            }
        );
        let (res_skip, calls_skip, _) = env.wake_and_finish(&v2, skipped_store, &data);
        println!("  skip calls    : {calls_skip:?}, result: {res_skip}");
        assert_eq!(calls_skip, ["shipping/create"]);

        // Path B: operator picks `run` -> executes `crm/notify-sales` live, parks, then finishes.
        let run_host = HostState::new(v2.compiled.description.clone(), store, false, false, 20);
        let (parked, run_host) = execute(env.linker, &v2, run_host, &data);
        assert_eq!(parked, RunOutcome::Suspended(wakes));
        assert_eq!(run_host.side_effect_names(), ["crm/notify-sales"]);
        let (res_run, calls_run, _) = env.wake_and_finish(&v2, run_host.store, &data);
        println!("  run-now calls : [crm/notify-sales] then {calls_run:?}, result: {res_run}");
        assert_eq!(calls_run, ["shipping/create"]);
    }

    // 06: New side effect before wait whose result IS read later -> DECISION (run only, skip forbidden)
    if should_run("06_new_side_effect_used_result") {
        ran += 1;
        print_header(
            "06",
            "New side effect (used result) -> DECISION (run only, skip forbidden)",
        );
        let v1 = env.compile_case("06_new_side_effect_used_result", "v1.rt", false);
        let v2 = env.compile_case("06_new_side_effect_used_result", "v2.rt", false);
        let data = json!({"id": "ord-6", "amount": 300, "email": "buyer@example.test"});
        let (wakes, store, _) = env.run_v1_until_park(&v1, &data);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(
            verdict,
            UpgradeVerdict::Decision {
                step_id: "create-ticket".to_string(),
                group_key: "create-ticket".to_string(),
                effect: "support/create-ticket".to_string(),
                result_used: true,
                caught: false,
                rename_candidates: vec![],
            }
        );

        // Only `run` is allowed: run live until wait, then wake to finish with the created ticketId.
        let run_host = HostState::new(v2.compiled.description.clone(), store, false, false, 30);
        let (parked, run_host) = execute(env.linker, &v2, run_host, &data);
        assert_eq!(parked, RunOutcome::Suspended(wakes));
        assert_eq!(run_host.side_effect_names(), ["support/create-ticket"]);
        let (result, wake_calls, _) = env.wake_and_finish(&v2, run_host.store, &data);
        println!("  v2 result     : {result} (wake calls: {wake_calls:?})");
        assert_eq!(wake_calls, ["mail/send"]);
        assert_eq!(result["ticket"], "tkt-31");
        assert_eq!(result["charge"], "ch-1");
    }

    // 07: Step renamed -> DECISION (map old record to new key)
    if should_run("07_step_renamed_map_record") {
        ran += 1;
        print_header(
            "07",
            "Step renamed -> DECISION (map send-welcome -> welcome-email)",
        );
        let v1 = env.compile_case("07_step_renamed_map_record", "v1.rt", false);
        let v2 = env.compile_case("07_step_renamed_map_record", "v2.rt", false);
        let data = json!({"email": "user@example.test"});
        let (wakes, mut store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls, ["mail/send"]);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(
            verdict,
            UpgradeVerdict::Decision {
                step_id: "welcome-email".to_string(),
                group_key: "welcome-email".to_string(),
                effect: "mail/send".to_string(),
                result_used: true,
                caught: false,
                rename_candidates: vec!["send-welcome".to_string()],
            }
        );

        apply_map(&mut store, "send-welcome", "welcome-email");
        let recheck = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  after map     : {recheck:?}");
        assert_eq!(recheck, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        // Only the post-wait follow-up email ran; welcome email was NOT resent.
        assert_eq!(v2_calls, ["mail/send"]);
        assert_eq!(result["welcome"], "msg-1");
    }

    // 08: Same step ID, different capability (even inside `try`) -> REFUSED (C4 + C5)
    if should_run("08_capability_changed_same_id") {
        ran += 1;
        print_header(
            "08",
            "Same ID, different capability (inside try) -> REFUSED (C4/C5)",
        );
        let v1 = env.compile_case("08_capability_changed_same_id", "v1.rt", false);
        let v2 = env.compile_case("08_capability_changed_same_id", "v2.rt", false);
        let data = json!({"amount": 400});
        let (wakes, store, _) = env.run_v1_until_park(&v1, &data);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        match verdict {
            UpgradeVerdict::Refused { code, .. } => {
                assert_eq!(code, "RECORD_PROVENANCE_MISMATCH");
            }
            other => panic!("expected Refused(RECORD_PROVENANCE_MISMATCH), got {other:?}"),
        }
    }

    // 09: Legacy v0 / corrupt record (even inside `try`) -> REFUSED (C5 fail closed)
    if should_run("09_legacy_or_corrupt_record") {
        ran += 1;
        print_header(
            "09",
            "Legacy v0 / corrupt record (inside try) -> REFUSED (C5)",
        );
        let v1 = env.compile_case("09_legacy_or_corrupt_record", "v1.rt", false);
        let v2 = env.compile_case("09_legacy_or_corrupt_record", "v2.rt", false);
        let data = json!({"amount": 400});
        let (wakes, mut store, _) = env.run_v1_until_park(&v1, &data);
        // Simulate a legacy unversioned v0 record in the store.
        store.insert(
            b"charge-deposit".to_vec(),
            br#"v{"chargeId":"ch-legacy"}"#.to_vec(),
        );

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        match verdict {
            UpgradeVerdict::Refused { code, .. } => {
                assert_eq!(code, "RECORD_FORMAT_INCOMPATIBLE");
            }
            other => panic!("expected Refused(RECORD_FORMAT_INCOMPATIBLE), got {other:?}"),
        }
    }

    // 10: Different wake point -> WARN
    if should_run("10_different_wake_point") {
        ran += 1;
        print_header("10", "Different wake point -> WARN");
        let v1 = env.compile_case("10_different_wake_point", "v1.rt", false);
        let v2 = env.compile_case("10_different_wake_point", "v2.rt", false);
        let data = json!({"amount": 400});
        let (wakes, store, _) = env.run_v1_until_park(&v1, &data);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        match verdict {
            UpgradeVerdict::WarnWakeChanged { v1_wakes, v2_wakes } => {
                assert_eq!(v1_wakes[0]["stepId"], "wait-followup");
                assert_eq!(v2_wakes[0]["stepId"], "wait-approval");
            }
            other => panic!("expected WarnWakeChanged, got {other:?}"),
        }
    }

    // 11: In-progress multi-effect step + newly tightened required input -> PASS (C1 + C4)
    if should_run("11_in_progress_step_and_required_input") {
        ran += 1;
        print_header(
            "11",
            "In-progress step + tightened required input -> PASS (C1 + C4)",
        );
        // v1 does not require `region`; v2 tightens `store/get-order` to require `region`.
        let v1 = env.compile_case("11_in_progress_step_and_required_input", "v1.rt", false);
        let v2 = env.compile_case("11_in_progress_step_and_required_input", "v2.rt", true);
        let data = json!({"id": "ord-11", "audit": false});
        let (wakes, store, v1_calls) = env.run_v1_until_park(&v1, &data);
        assert_eq!(v1_calls, ["store/get-order"]);
        println!("  v1 store keys : {:?}", store_keys(&store));
        // `order` itself is still in progress: `_c` and `order_e0` are recorded, not `order`.
        assert_eq!(store_keys(&store), ["_c", "order_e0"]);

        let verdict = check_upgrade(env.linker, &v2, &store, &wakes, &data);
        println!("  shadow verdict: {verdict:?}");
        assert_eq!(verdict, UpgradeVerdict::Pass { wakes });

        let (result, v2_calls, _) = env.wake_and_finish(&v2, store, &data);
        println!("  v2 wake calls : {v2_calls:?}");
        println!("  v2 result     : {result}");
        // `order_e0` replayed before `required::check` ran; `store/get-order` was not re-called.
        assert!(v2_calls.is_empty());
        assert_eq!(result, json!({"version": 2, "total": 240}));
    }

    ran
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(runtime_path) = args.next() else {
        eprintln!("usage: upgrade-scenarios-host <runtime-module.wasm> [case-filter]");
        return ExitCode::from(2);
    };
    let filter = args.next();
    let runtime = match std::fs::read(&runtime_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("{runtime_path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let engine = Engine::default();
    let linker = build_linker(&engine);
    let cases_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cases");
    let env = Env {
        engine: &engine,
        linker: &linker,
        runtime: &runtime,
        cases_dir,
    };

    let ran = run_all_scenarios(&env, filter.as_deref());
    assert!(ran > 0, "no scenarios matched filter `{filter:?}`");
    println!("\n{ran} upgrade scenario(s) verified — ok");
    ExitCode::SUCCESS
}
