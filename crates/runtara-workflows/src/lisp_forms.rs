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
//! - **The AI agent is a loop.** `(wf/ai-agent {..})` asks a model in turns,
//!   and calls the tools it asks for, until it answers (`ai_agent`).
//!
//! Every attempt is a pass of a loop, so it has its own place in the run's
//! record: a relaunch does not repeat an attempt that failed, and waits out
//! only what is left of a delay.

mod ai_agent;

use std::collections::HashMap;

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
    ///   loop [last, attempt] while attempt = 0 or last is the retry marker
    ///     group, on error e:
    ///       if attempt < max and e may be retried
    ///         delay; give the retry marker
    ///       else fail e
    ///     body: the call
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
        Ok(call.as_step(GExpr::Loop {
            prev: "__last".to_string(),
            index: Some("__attempt".to_string()),
            condition: Box::new(when(
                op(PureExprOp::Eq, vec![local("__attempt"), lit(json!(0))]),
                lit(json!(true)),
                marked,
            )),
            limit: None,
            // The attempt is no step of its own: the step is the call, and
            // an error it ends with names that step.
            body: Box::new(GExpr::Group {
                step: None,
                handler: Some(Handler {
                    error: "__failure".to_string(),
                    body: Box::new(on_failure),
                }),
                body: Box::new(attempt),
            }),
        }))
    }
}

/// The prefix of the namespace a child workflow is required under:
/// `[workflow.<id> :as child]`.
pub const WORKFLOW_NAMESPACE_PREFIX: &str = "workflow.";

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
        // What the wait gives when nobody answered in time: written as
        // itself, or as a function of nothing that gives it.
        let on_timeout = match call.option("on-timeout") {
            None => in_map,
            Some(Arg::Function { params, body }) if params.is_empty() => Some(body.clone()),
            Some(Arg::Value(value)) => Some(value.clone()),
            Some(_) => return Err(refused("`:on-timeout` takes a value, or `(fn [] ...)`")),
        };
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

/// Whether `map` is a map written with `key`.
fn has_key(map: &GExpr, key: &str) -> bool {
    match map {
        GExpr::Entries { entries } => entries.iter().any(|(written, _)| is_key(written, key)),
        GExpr::Lit {
            value: serde_json::Value::Object(fields),
        } => fields.contains_key(key),
        _ => false,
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
        if call.effect.namespace() == CORE_NAMESPACE
            && call.effect.member() == "wait-for-signal"
            && (WAIT_OPTIONS.iter().any(|name| call.option(name).is_some())
                || call
                    .args
                    .first()
                    .and_then(Arg::value)
                    .is_some_and(|map| has_key(map, "on-timeout")))
        {
            return Some(self.wait(call));
        }
        if call.effect.namespace() == CORE_NAMESPACE && call.effect.member() == "ai-agent" {
            return Some(self.ai_agent(call));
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
