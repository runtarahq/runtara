// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Forms as an embedder writes them: calls that are more than one call of an effect, given
//! their meaning through `runtara_lisp_forms::Forms`.
//!
//! None of these is the language's. They are here for the tests, and as examples:
//!
//! - **a call retried**: `^{:max-retries n :retry-delay-ms d}` on any call;
//! - **a call with a handler of its own**: `^{:on-error (fn [err] ...)}` on any call;
//! - **a child workflow run in place**: `(child/run {inputs})`, for a namespace the embedder
//!   has a source for.

use std::cell::RefCell;
use std::collections::BTreeMap;

use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::{EffectDeclarations, EffectName, FormKind, parse_workflow};
use runtara_lisp_forms::{
    Arg, EffectCall, FormCall, Forms, GBinding, GExpr, GPattern, Handler, IdFrom, LowerError, Step,
    lower_workflow_with,
};
use serde_json::json;

/// The forms of the test embedder.
pub struct TestForms<'a> {
    /// The effects, which a child workflow's own calls are lowered against.
    pub effects: &'a EffectDeclarations,
    /// The source of each workflow that can be run in place, by the namespace it is required
    /// under.
    pub children: BTreeMap<String, String>,
    /// Active child workflow namespaces currently being lowered (recursion cycle guard).
    visiting: RefCell<Vec<String>>,
}

impl<'a> TestForms<'a> {
    pub fn new(effects: &'a EffectDeclarations) -> Self {
        Self {
            effects,
            children: BTreeMap::new(),
            visiting: RefCell::new(Vec::new()),
        }
    }
}

/// The step ID of an attempt of the step `id`: `id-attempt`, with `id` cut so the whole
/// stays a step ID.
fn attempt_id(id: &str) -> String {
    const SUFFIX: &str = "-attempt";
    let keep = id
        .len()
        .min(runtara_durable_keys::MAX_STEP_ID_LEN - SUFFIX.len());
    format!("{}{SUFFIX}", id[..keep].trim_end_matches('-'))
}

fn local(name: &str) -> GExpr {
    GExpr::Local {
        name: name.to_string(),
    }
}

fn op(op: PureExprOp, args: Vec<GExpr>) -> GExpr {
    GExpr::Call { op, args }
}

fn number(n: i64) -> GExpr {
    GExpr::Lit { value: json!(n) }
}

fn refused(call: &FormCall<'_>, what: &str) -> LowerError {
    LowerError::Arguments {
        effect: call.effect.clone(),
        what: what.to_string(),
        at: call.at,
    }
}

impl TestForms<'_> {
    /// A call retried: the call again, up to `max` more times, while it fails, with a delay
    /// between attempts. The last failure is the call's.
    ///
    /// It is a loop around the call. Each attempt is an iteration, so it has its own place in
    /// the path and a durable plug records it apart from the others: a program that resumes
    /// does not repeat an attempt that failed.
    fn retried_body(
        &self,
        call: &FormCall<'_>,
        max: &GExpr,
        without: &[&str],
    ) -> Result<GExpr, LowerError> {
        let delay = match call.option("retry-delay-ms") {
            Some(Arg::Value(delay)) => delay.clone(),
            Some(Arg::Function { .. }) => {
                return Err(refused(call, "`:retry-delay-ms` is a number"));
            }
            None => number(0),
        };
        let attempt = call.call(without)?;
        let wait = GExpr::Effect(EffectCall {
            effect: EffectName::new("runtara.core", "delay"),
            input: Box::new(GExpr::map([("durationMs", delay)])),
            options: None,
            span: Some(call.at),
        });
        // When the attempt fails: wait and return `[false nil]` to signal retry, or raise the
        // failure when no attempt is left. Wrapping the result in `[ok val]` avoids any sentinel
        // collision with user values.
        let on_failure = GExpr::If {
            cond: Box::new(op(PureExprOp::Lt, vec![local("__attempt"), max.clone()])),
            then_branch: Box::new(GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Wildcard,
                    value: wait,
                }],
                body: Box::new(GExpr::Vector {
                    items: vec![
                        GExpr::Lit {
                            value: json!(false),
                        },
                        GExpr::Lit { value: json!(null) },
                    ],
                }),
            }),
            else_branch: Some(Box::new(op(PureExprOp::Fail, vec![local("__failure")]))),
        };
        let attempt_group = GExpr::Group {
            step: Some(Step {
                id: attempt_id(&call.step.id),
                kind: call.step.kind.clone(),
                effect: call.step.effect.clone(),
                name: None,
                id_from: IdFrom::Derived,
                span: call.step.span,
            }),
            handler: Some(Handler {
                error: "__failure".to_string(),
                body: Box::new(on_failure),
            }),
            body: Box::new(GExpr::Vector {
                items: vec![GExpr::Lit { value: json!(true) }, attempt],
            }),
        };
        Ok(GExpr::Loop {
            bindings: vec![GBinding {
                pattern: GPattern::Ident {
                    name: "__attempt".to_string(),
                },
                value: number(0),
            }],
            track_path: true,
            body: Box::new(GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Vector {
                        items: vec![
                            GPattern::Ident {
                                name: "__ok".to_string(),
                            },
                            GPattern::Ident {
                                name: "__val".to_string(),
                            },
                        ],
                        rest: None,
                        as_name: None,
                    },
                    value: attempt_group,
                }],
                body: Box::new(GExpr::If {
                    cond: Box::new(local("__ok")),
                    then_branch: Box::new(local("__val")),
                    else_branch: Some(Box::new(GExpr::Recur {
                        args: vec![op(PureExprOp::Add, vec![local("__attempt"), number(1)])],
                    })),
                }),
            }),
        })
    }

    /// A child workflow run in place: its body, with the call's input where the child reads
    /// its own. Its steps keep their ids. They are inside the call's step, so a durability
    /// key names them under it: the child's `send`, run by `notify`, is `notify.send`.
    fn embedded(&self, call: &FormCall<'_>, source: &str) -> Result<GExpr, LowerError> {
        let ns = call.effect.namespace();
        if self.visiting.borrow().iter().any(|active| active == ns) {
            return Err(LowerError::Unsupported {
                what: format!("cyclic child workflow `{ns}`"),
                at: call.at,
            });
        }
        let input = match call.args.as_slice() {
            [] => GExpr::map([]),
            [Arg::Value(input)] => input.clone(),
            _ => return Err(refused(call, "takes one map: the child's input")),
        };
        let child = parse_workflow(source).map_err(|diagnostic| LowerError::Unsupported {
            what: format!("the child workflow does not parse: {}", diagnostic.message),
            at: call.at,
        })?;
        self.visiting.borrow_mut().push(ns.to_string());
        let lowered = lower_workflow_with(&child, self.effects, self);
        self.visiting.borrow_mut().pop();
        let mut body = lowered?;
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

impl Forms for TestForms<'_> {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        if call.effect.member() == "run"
            && let Some(source) = self.children.get(call.effect.namespace())
        {
            return Some(self.embedded(call, source));
        }
        let on_error = match call.option("on-error") {
            Some(Arg::Function { params, body }) => {
                let [error] = params.as_slice() else {
                    return Some(Err(refused(call, "`:on-error` takes `(fn [err] ...)`")));
                };
                Some(Handler {
                    error: error.clone(),
                    body: Box::new(body.clone()),
                })
            }
            Some(Arg::Value(_)) => {
                return Some(Err(refused(call, "`:on-error` takes `(fn [err] ...)`")));
            }
            None => None,
        };
        let max_retries = match call.option("max-retries") {
            Some(Arg::Value(max)) => Some(max),
            Some(Arg::Function { .. }) => {
                return Some(Err(refused(call, "`:max-retries` is a number")));
            }
            None => None,
        };
        match (max_retries, on_error) {
            (Some(max), Some(handler)) => {
                let body = match self.retried_body(
                    call,
                    max,
                    &["max-retries", "retry-delay-ms", "on-error"],
                ) {
                    Ok(body) => body,
                    Err(e) => return Some(Err(e)),
                };
                Some(Ok(GExpr::Group {
                    step: Some(call.step.clone()),
                    handler: Some(handler),
                    body: Box::new(body),
                }))
            }
            (Some(max), None) => Some(
                self.retried_body(call, max, &["max-retries", "retry-delay-ms"])
                    .map(|body| call.as_step(body)),
            ),
            (None, Some(handler)) => Some(call.call(&["on-error"]).map(|attempt| GExpr::Group {
                step: Some(call.step.clone()),
                handler: Some(handler),
                body: Box::new(attempt),
            })),
            (None, None) => None,
        }
    }
}

/// How [`TestForms`] handles a call, for validation
/// (`runtara_lisp_analysis::ValidationOptions::forms`): a child workflow's `run` replaces the
/// call, while `:on-error` and `:max-retries` wrap a declared effect call.
pub fn form_kind<'a>(
    children: &'a BTreeMap<String, String>,
) -> impl Fn(&runtara_lisp::ast::EffectCallExpr) -> Option<FormKind> + 'a {
    const WRAPPED_OPTIONS: &[&str] = &["on-error", "max-retries", "retry-delay-ms"];
    |call| {
        if call.member == "run" && children.contains_key(&call.namespace) {
            return Some(FormKind::Replaces);
        }
        if call
            .options
            .iter()
            .any(|(key, _)| key == "on-error" || key == "max-retries")
        {
            return Some(FormKind::Wraps {
                consumed_options: WRAPPED_OPTIONS,
            });
        }
        None
    }
}
