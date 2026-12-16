// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's forms for the Runtara Lisp compiler: what a call means here
//! when it means more than one call of an effect.
//!
//! The language knows a call of an effect, a loop, and a group with a
//! handler. What Runtara builds of them is written here, as general kernel
//! (`runtara_lisp_forms::GExpr`), and given to the compiler through
//! `runtara_lisp_forms::Forms`.
//!
//! - **A call of an agent is retried.** While it fails with an error that
//!   another attempt may fix, it is made again after a delay, up to
//!   `:max-retries` more times. With no options a call is retried 3 times,
//!   1 s apart at first; a rate-limited capability 5 times, from 2 s.
//!
//! - **A child workflow runs in place.** `(child/run input)`, where `child`
//!   is required as `workflow.<id>`, is the child's own body with `input`
//!   where the child reads its own. Its steps keep their ids, under the
//!   call's.
//!
//! - **A wait for a signal has handlers.** `:on-wait (fn [request] ..)` runs
//!   once the request is made and before the run suspends, with how the
//!   request is answered; `:on-timeout (fn [] ..)` gives the wait's value
//!   when nobody answered in time.
//!
//! Every attempt is a pass of a loop, so it has its own place in the run's
//! record: a relaunch does not repeat an attempt that failed, and waits out
//! only what is left of a delay.

use std::collections::{HashMap, HashSet};

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::{EffectDeclarations, EffectName, parse_workflow};
use runtara_lisp_forms::{
    Arg, EffectCall, FormCall, Forms, GBinding, GExpr, GPattern, Handler, LowerError,
    lower_workflow_with,
};
use serde_json::json;

use crate::lisp_declarations::CORE_NAMESPACE;

/// How many more times a failed call is made, when its options do not say.
pub const DEFAULT_MAX_RETRIES: i64 = 3;
/// The delay before the first retry, when its options do not say.
pub const DEFAULT_RETRY_DELAY_MS: i64 = 1_000;
/// How many more times a failed call of a rate-limited capability is made.
pub const RATE_LIMITED_MAX_RETRIES: i64 = 5;
/// The delay before the first retry of a rate-limited capability.
pub const RATE_LIMITED_RETRY_DELAY_MS: i64 = 2_000;
/// No delay between attempts is longer than this.
pub const MAX_RETRY_DELAY_MS: i64 = 60_000;

/// The options the retry form acts on itself: they are not the effect's.
const RETRY_OPTIONS: [&str; 2] = ["max-retries", "retry-delay-ms"];

/// The key under which a failed attempt leaves its marker: the loop goes
/// round again while the last attempt's value has it.
const RETRY: &str = "__runtara_retry";

/// Runtara's forms.
pub struct RuntaraForms<'a> {
    /// The agents, for what a capability says of itself.
    pub catalog: &'a AgentCatalog,
    /// The effects, which a child workflow's own calls are lowered against.
    pub effects: &'a EffectDeclarations,
    /// The source of each workflow that may be run in place, by its id.
    pub children: &'a HashMap<String, String>,
}

fn local(name: &str) -> GExpr {
    GExpr::Local {
        name: name.to_string(),
    }
}

fn op(op: PureExprOp, args: Vec<GExpr>) -> GExpr {
    GExpr::Call { op, args }
}

fn lit(value: serde_json::Value) -> GExpr {
    GExpr::Lit { value }
}

fn when(cond: GExpr, then: GExpr, otherwise: GExpr) -> GExpr {
    GExpr::If {
        cond: Box::new(cond),
        then_branch: Box::new(then),
        else_branch: Some(Box::new(otherwise)),
    }
}

/// `(get map "key")`.
fn field(map: &str, key: &str) -> GExpr {
    op(PureExprOp::Get, vec![local(map), GExpr::string(key)])
}

/// An option that is a value, or `default` when the call does not give it.
fn value_option(call: &FormCall<'_>, name: &str, default: i64) -> Result<GExpr, LowerError> {
    match call.option(name) {
        Some(Arg::Value(value)) => Ok(value.clone()),
        Some(Arg::Function { .. }) => Err(LowerError::Arguments {
            effect: call.effect.clone(),
            what: format!("`:{name}` is a number, and was given a function"),
            at: call.at,
        }),
        None => Ok(lit(json!(default))),
    }
}

impl RuntaraForms<'_> {
    /// A call of an agent, made again while it fails with an error another
    /// attempt may fix.
    ///
    /// ```text
    /// step
    ///   loop [attempt 0]
    ///     let last = group, on error e:
    ///                  if attempt < max and e may be retried
    ///                    delay; give the retry marker
    ///                  else fail e
    ///                body: the call
    ///     if last is the retry marker: recur (attempt + 1)
    ///     else last
    /// ```
    fn retried(&self, call: &FormCall<'_>, rate_limited: bool) -> Result<GExpr, LowerError> {
        let max = value_option(
            call,
            "max-retries",
            if rate_limited {
                RATE_LIMITED_MAX_RETRIES
            } else {
                DEFAULT_MAX_RETRIES
            },
        )?;
        let base = value_option(
            call,
            "retry-delay-ms",
            if rate_limited {
                RATE_LIMITED_RETRY_DELAY_MS
            } else {
                DEFAULT_RETRY_DELAY_MS
            },
        )?;
        let attempt = call.call(&RETRY_OPTIONS)?;
        // A call that is never retried is the call.
        if matches!(&max, GExpr::Lit { value } if value.as_i64() == Some(0)) {
            return Ok(call.as_step(attempt));
        }

        // An error may be retried when it says so and is not permanent.
        let may_retry = when(
            op(
                PureExprOp::Eq,
                vec![field("__failure", "retryable"), lit(json!(true))],
            ),
            op(
                PureExprOp::Ne,
                vec![field("__failure", "category"), GExpr::string("permanent")],
            ),
            lit(json!(false)),
        );
        // What the error asks for when it names a wait, else the base delay
        // doubled for every attempt already made; never more than the cap.
        let backoff = op(
            PureExprOp::Mul,
            vec![
                base,
                op(
                    PureExprOp::IntCast,
                    vec![op(
                        PureExprOp::MathPow,
                        vec![lit(json!(2)), local("__attempt")],
                    )],
                ),
            ],
        );
        let delay = op(
            PureExprOp::Min,
            vec![
                when(
                    op(
                        PureExprOp::IntegerPred,
                        vec![field("__failure", "retryAfterMs")],
                    ),
                    field("__failure", "retryAfterMs"),
                    backoff,
                ),
                lit(json!(MAX_RETRY_DELAY_MS)),
            ],
        );
        let wait = GExpr::Effect(EffectCall {
            effect: EffectName::new(CORE_NAMESPACE, "delay"),
            input: Box::new(GExpr::map([("durationMs", delay)])),
            options: None,
            span: None,
        });
        let on_failure = when(
            when(
                op(PureExprOp::Lt, vec![local("__attempt"), max]),
                may_retry,
                lit(json!(false)),
            ),
            GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Wildcard,
                    value: wait,
                }],
                body: Box::new(GExpr::map([(RETRY, lit(json!(true)))])),
            },
            op(PureExprOp::Fail, vec![local("__failure")]),
        );
        let marked = when(
            op(PureExprOp::MapPred, vec![local("__last")]),
            op(
                PureExprOp::Contains,
                vec![local("__last"), GExpr::string(RETRY)],
            ),
            lit(json!(false)),
        );
        // The attempt is no step of its own: the step is the call, and an
        // error it ends with names that step.
        let attempted = GExpr::Group {
            step: None,
            handler: Some(Handler {
                error: "__failure".to_string(),
                body: Box::new(on_failure),
            }),
            body: Box::new(attempt),
        };
        // Each attempt is a pass of the loop, and an entry in the path of
        // the calls in it.
        Ok(call.as_step(GExpr::Loop {
            bindings: vec![GBinding {
                pattern: GPattern::Ident {
                    name: "__attempt".to_string(),
                },
                value: lit(json!(0)),
            }],
            body: Box::new(GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Ident {
                        name: "__last".to_string(),
                    },
                    value: attempted,
                }],
                body: Box::new(when(
                    marked,
                    GExpr::Recur {
                        args: vec![op(PureExprOp::Add, vec![local("__attempt"), lit(json!(1))])],
                    },
                    local("__last"),
                )),
            }),
            track_path: true,
        }))
    }
}

pub use crate::lisp_declarations::WORKFLOW_NAMESPACE_PREFIX;

impl RuntaraForms<'_> {
    /// A child workflow run in place: its body, with the call's input where
    /// the child reads its own.
    fn embedded(&self, call: &FormCall<'_>, id: &str, source: &str) -> Result<GExpr, LowerError> {
        let refused = |what: String| LowerError::Arguments {
            effect: call.effect.clone(),
            what,
            at: call.at,
        };
        let input = match call.args.as_slice() {
            [] => GExpr::map([]),
            [Arg::Value(input)] => input.clone(),
            _ => return Err(refused("takes one map: the child's input".to_string())),
        };
        let child = parse_workflow(source).map_err(|diagnostic| {
            refused(format!(
                "names the workflow `{id}`, which does not parse: {diagnostic}"
            ))
        })?;
        let mut body = lower_workflow_with(&child, self.effects, self)?;
        // The child's steps are the call's: `<call>-<step>`, each an ID of
        // its own among the run's steps. Their records are kept inside the
        // call's frame whatever their IDs.
        let prefix = call.step.id.clone();
        body.rename_steps(&|step| runtara_dsl::lisp_steps::inner_step_id(&prefix, step));
        body.replace_refs(&|path| (path == "data").then(|| local("__child_input")));
        Ok(call.as_step(GExpr::Let {
            bindings: vec![GBinding {
                pattern: GPattern::Ident {
                    name: "__child_input".to_string(),
                },
                value: input,
            }],
            body: Box::new(body),
        }))
    }
}

/// The options a wait's form acts on itself.
const WAIT_OPTIONS: [&str; 2] = ["on-wait", "on-timeout"];

impl RuntaraForms<'_> {
    /// A wait for a signal with `:on-wait` or `:on-timeout`.
    ///
    /// ```text
    /// step, on error e: if e is the wait's timeout, the timeout's body; else fail e
    ///   let request = the request, made
    ///       _ = on-wait's body, given the request
    ///   the wait
    /// ```
    fn wait(&self, call: &FormCall<'_>) -> Result<GExpr, LowerError> {
        let refused = |what: &str| LowerError::Arguments {
            effect: call.effect.clone(),
            what: what.to_string(),
            at: call.at,
        };
        let mut waited = call.call(&WAIT_OPTIONS)?;
        // `:on-timeout` written as a key of the wait's map, as the way in use
        // also reads it: it is the form's, and no input of the wait.
        let in_map = match &mut waited {
            GExpr::Effect(wait) => take_key(&mut wait.input, "on-timeout"),
            _ => None,
        };
        // What the wait gives when nobody answered in time: written as
        // itself, or as a function of nothing that gives it.
        let on_timeout = match call.option("on-timeout") {
            None => in_map,
            Some(Arg::Function { params, body }) if params.is_empty() => Some(body.clone()),
            Some(Arg::Value(value)) => Some(value.clone()),
            Some(_) => return Err(refused("`:on-timeout` takes a value, or `(fn [] ...)`")),
        };
        if let GExpr::Effect(wait) = &mut waited {
            if on_timeout.is_some() {
                set_map_key(&mut wait.input, "__on_timeout", GExpr::string("fallback"));
            }
            preserve_action_context_order(&mut wait.input);
        }
        let mut body = waited.clone();
        if let Some(on_wait) = call.option("on-wait") {
            let Arg::Function { params, body: told } = on_wait else {
                return Err(refused("`:on-wait` takes `(fn [request] ...)`"));
            };
            let [request] = params.as_slice() else {
                return Err(refused("`:on-wait` takes `(fn [request] ...)`"));
            };
            // The same call, of the effect that makes the request and does
            // not wait: it is in the same step, so it is the same request.
            let GExpr::Effect(wait) = &waited else {
                return Err(refused("is not a call of an effect"));
            };
            let opened = GExpr::Effect(EffectCall {
                effect: EffectName::new(CORE_NAMESPACE, "wait-request"),
                input: wait.input.clone(),
                options: None,
                span: wait.span,
            });
            body = GExpr::Let {
                bindings: vec![
                    GBinding {
                        pattern: GPattern::Ident {
                            name: request.clone(),
                        },
                        value: opened,
                    },
                    GBinding {
                        pattern: GPattern::Wildcard,
                        value: told.clone(),
                    },
                ],
                body: Box::new(body),
            };
        }
        let handler = on_timeout.map(|value| Handler {
            error: "__failure".to_string(),
            body: Box::new(when(
                op(
                    PureExprOp::Eq,
                    vec![field("__failure", "code"), GExpr::string("WAIT_TIMEOUT")],
                ),
                value,
                op(PureExprOp::Fail, vec![local("__failure")]),
            )),
        });
        Ok(GExpr::Group {
            step: Some(call.step.clone()),
            handler,
            body: Box::new(body),
        })
    }
}

/// Whether `key` is a key of a map as it is written.
fn is_key(written: &GExpr, key: &str) -> bool {
    match written {
        GExpr::Kw { name } => name == key,
        GExpr::Lit {
            value: serde_json::Value::String(text),
        } => text == key,
        _ => false,
    }
}

fn static_key_name(written: &GExpr) -> Option<&str> {
    match written {
        GExpr::Kw { name } => Some(name.as_str()),
        GExpr::Lit {
            value: serde_json::Value::String(text),
        } => Some(text.as_str()),
        _ => None,
    }
}

/// Set `key` on a map expression, mutating literal maps in place and wrapping
/// dynamic expressions with `assoc`.
fn set_map_key(map: &mut GExpr, key: &str, value: GExpr) {
    match map {
        GExpr::Entries { entries } => {
            if let Some((_, existing)) =
                entries.iter_mut().find(|(written, _)| is_key(written, key))
            {
                *existing = value;
            } else {
                entries.push((GExpr::string(key), value));
            }
        }
        GExpr::Lit {
            value: serde_json::Value::Object(fields),
        } => {
            if let GExpr::Lit { value: lit_value } = value {
                fields.insert(key.to_string(), lit_value);
            } else {
                let mut entries: Vec<(GExpr, GExpr)> = fields
                    .iter()
                    .map(|(k, v)| (GExpr::string(k), lit(v.clone())))
                    .collect();
                if let Some((_, existing)) =
                    entries.iter_mut().find(|(written, _)| is_key(written, key))
                {
                    *existing = value;
                } else {
                    entries.push((GExpr::string(key), value));
                }
                *map = GExpr::Entries { entries };
            }
        }
        other => {
            let taken = std::mem::replace(other, lit(serde_json::Value::Null));
            *other = op(PureExprOp::Assoc, vec![taken, GExpr::string(key), value]);
        }
    }
}

/// Preserve the authored key order of `action.context` in `action.context-order`
/// when both `action` and `action.context` are map literals and `context-order`
/// was not explicitly provided.
fn preserve_action_context_order(input: &mut GExpr) {
    let GExpr::Entries { entries } = input else {
        return;
    };
    let Some((_, action_expr)) = entries
        .iter_mut()
        .find(|(written, _)| is_key(written, "action"))
    else {
        return;
    };
    let GExpr::Entries {
        entries: action_entries,
    } = action_expr
    else {
        return;
    };
    if action_entries
        .iter()
        .any(|(written, _)| is_key(written, "context-order") || is_key(written, "context_order"))
    {
        return;
    }
    let Some((_, context_expr)) = action_entries
        .iter()
        .find(|(written, _)| is_key(written, "context"))
    else {
        return;
    };
    let GExpr::Entries {
        entries: context_entries,
    } = context_expr
    else {
        return;
    };
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for (written, _) in context_entries {
        let Some(key) = static_key_name(written) else {
            return;
        };
        if seen.insert(key.to_string()) {
            order.push(serde_json::Value::String(key.to_string()));
        }
    }
    if !order.is_empty() {
        action_entries.push((
            GExpr::string("context-order"),
            lit(serde_json::Value::Array(order)),
        ));
    }
}

/// Take `key` out of a map as it is written: its value, when the map has it.
fn take_key(map: &mut GExpr, key: &str) -> Option<GExpr> {
    match map {
        GExpr::Entries { entries } => {
            let at = entries
                .iter()
                .position(|(written, _)| is_key(written, key))?;
            Some(entries.remove(at).1)
        }
        GExpr::Lit {
            value: serde_json::Value::Object(fields),
        } => fields.remove(key).map(lit),
        _ => None,
    }
}

impl Forms for RuntaraForms<'_> {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        if call.effect.namespace() == CORE_NAMESPACE && call.effect.member() == "wait-for-signal" {
            return Some(self.wait(call));
        }
        if let Some(id) = call
            .effect
            .namespace()
            .strip_prefix(WORKFLOW_NAMESPACE_PREFIX)
            && call.effect.member() == "run"
        {
            return Some(match self.children.get(id) {
                Some(source) => self.embedded(call, id, source),
                None => Err(LowerError::Arguments {
                    effect: call.effect.clone(),
                    what: format!("names the workflow `{id}`, whose source was not given"),
                    at: call.at,
                }),
            });
        }
        // An effect nobody declared is refused where it is lowered.
        call.declared?;
        if call.effect.namespace() == CORE_NAMESPACE {
            return None;
        }
        let rate_limited = self
            .catalog
            .capability(call.effect.namespace(), call.effect.member())
            .is_some_and(|capability| capability.rate_limited);
        Some(self.retried(call, rate_limited))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp_declarations::effect_declarations;

    fn lower_source(source: &str) -> GExpr {
        let catalog = AgentCatalog::default();
        let declarations = effect_declarations(&catalog, false);
        let children = HashMap::new();
        let forms = RuntaraForms {
            catalog: &catalog,
            effects: &declarations,
            children: &children,
        };
        let workflow = parse_workflow(source).expect("workflow parses");
        lower_workflow_with(&workflow, &declarations, &forms).expect("workflow lowers")
    }

    fn wait_calls(expr: &GExpr) -> Vec<(String, GExpr)> {
        let mut found = Vec::new();
        expr.walk(&mut |node| {
            if let GExpr::Effect(call) = node
                && call.effect.namespace() == CORE_NAMESPACE
                && matches!(call.effect.member(), "wait-for-signal" | "wait-request")
            {
                found.push((
                    call.effect.member().to_string(),
                    call.input.as_ref().clone(),
                ));
            }
        });
        found
    }

    fn entry_value<'a>(map: &'a GExpr, key: &str) -> Option<&'a GExpr> {
        let GExpr::Entries { entries } = map else {
            return None;
        };
        entries
            .iter()
            .find(|(written, _)| is_key(written, key))
            .map(|(_, value)| value)
    }

    #[test]
    fn wait_preserves_context_order_without_and_with_on_wait() {
        let plain = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review" :context {:z 1 :a 2 :m 3}}}))"#,
        );
        let calls = wait_calls(&plain);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "wait-for-signal");
        assert!(entry_value(&calls[0].1, "__on_timeout").is_none());
        let action = entry_value(&calls[0].1, "action").expect("action");
        assert_eq!(
            entry_value(action, "context-order"),
            Some(&lit(json!(["z", "a", "m"])))
        );

        let with_handlers = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  ^{:on-wait (fn [req] req)
     :on-timeout (fn [] {:decision "nobody"})} (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review" :context {:z 1 :a 2 :m 3}}}))"#,
        );
        let calls = wait_calls(&with_handlers);
        assert_eq!(calls.len(), 2);
        for (member, input) in &calls {
            assert!(
                matches!(member.as_str(), "wait-request" | "wait-for-signal"),
                "{member}"
            );
            assert_eq!(
                entry_value(input, "__on_timeout"),
                Some(&GExpr::string("fallback")),
                "{member}"
            );
            let action = entry_value(input, "action").expect("action");
            assert_eq!(
                entry_value(action, "context-order"),
                Some(&lit(json!(["z", "a", "m"]))),
                "{member}"
            );
        }
    }

    #[test]
    fn wait_keeps_explicit_context_order_and_skips_dynamic_context() {
        let explicit = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review"
              :context {:z 1 :a 2 :m 3}
              :context-order [:m :z]}}))"#,
        );
        let calls = wait_calls(&explicit);
        let action = entry_value(&calls[0].1, "action").expect("action");
        assert_eq!(
            entry_value(action, "context-order"),
            Some(&GExpr::Vector {
                items: vec![
                    GExpr::Kw {
                        name: "m".to_string()
                    },
                    GExpr::Kw {
                        name: "z".to_string()
                    },
                ]
            })
        );

        let dynamic_ctx = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [data]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review" :context data}}))"#,
        );
        let calls = wait_calls(&dynamic_ctx);
        let action = entry_value(&calls[0].1, "action").expect("action");
        assert!(entry_value(action, "context-order").is_none());

        let dynamic_input = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [data]
  ^{:on-timeout {:decision "auto"}}
  (wf/wait-for-signal (assoc data :timeout-ms 1000)))"#,
        );
        let calls = wait_calls(&dynamic_input);
        assert!(matches!(
            &calls[0].1,
            GExpr::Call {
                op: PureExprOp::Assoc,
                args
            } if args.len() == 3
                && args[1] == GExpr::string("__on_timeout")
                && args[2] == GExpr::string("fallback")
        ));
    }

    #[test]
    fn wait_injects_on_timeout_fallback_for_in_map_spelling() {
        let lowered = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :on-timeout {:decision "auto"}}))"#,
        );
        let calls = wait_calls(&lowered);
        assert_eq!(calls.len(), 1);
        assert!(entry_value(&calls[0].1, "on-timeout").is_none());
        assert_eq!(
            entry_value(&calls[0].1, "__on_timeout"),
            Some(&GExpr::string("fallback"))
        );
    }

    #[test]
    fn wait_edge_cases_dynamic_context_with_explicit_order_duplicate_keys_and_options_timeout() {
        // 1. Dynamic :context with explicit :context-order preserves explicit order.
        let dynamic_with_order = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [data]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review"
              :context data
              :context-order [:b :a]}}))"#,
        );
        let calls = wait_calls(&dynamic_with_order);
        let action = entry_value(&calls[0].1, "action").expect("action");
        assert_eq!(
            entry_value(action, "context-order"),
            Some(&GExpr::Vector {
                items: vec![
                    GExpr::Kw {
                        name: "b".to_string()
                    },
                    GExpr::Kw {
                        name: "a".to_string()
                    },
                ]
            })
        );

        // 2. Duplicate keys in :context are rejected at parse time (L012), while direct
        //    `preserve_action_context_order` on lowered entries deduplicates in first-seen order.
        let dup_err = parse_workflow(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review"
              :context {:z 1 "a" 2 :a 3 :m 4}}}))"#,
        )
        .unwrap_err();
        assert_eq!(dup_err.code, "L012");

        let mut dup_input = GExpr::Entries {
            entries: vec![(
                GExpr::Kw {
                    name: "action".to_string(),
                },
                GExpr::Entries {
                    entries: vec![(
                        GExpr::Kw {
                            name: "context".to_string(),
                        },
                        GExpr::Entries {
                            entries: vec![
                                (GExpr::Kw { name: "z".into() }, lit(json!(1))),
                                (GExpr::string("a"), lit(json!(2))),
                                (GExpr::Kw { name: "a".into() }, lit(json!(3))),
                                (GExpr::Kw { name: "m".into() }, lit(json!(4))),
                                (GExpr::Kw { name: "z".into() }, lit(json!(5))),
                            ],
                        },
                    )],
                },
            )],
        };
        preserve_action_context_order(&mut dup_input);
        let action = entry_value(&dup_input, "action").expect("action");
        assert_eq!(
            entry_value(action, "context-order"),
            Some(&lit(json!(["z", "a", "m"])))
        );

        // 3. :on-timeout inside wait options without :on-wait injects __on_timeout = "fallback".
        let options_timeout = lower_source(
            r#"(ns demo.wait (:require [runtara.core :as wf]))
(defn run [_]
  ^{:on-timeout (fn [] {:decision "auto"})} (wf/wait-for-signal
    {:timeout-ms 1000}))"#,
        );
        let calls = wait_calls(&options_timeout);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "wait-for-signal");
        assert_eq!(
            entry_value(&calls[0].1, "__on_timeout"),
            Some(&GExpr::string("fallback"))
        );
    }
}
