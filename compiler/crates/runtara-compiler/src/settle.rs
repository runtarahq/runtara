// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Effects where nothing is pending: a pass over the general kernel before it is emitted.
//!
//! The arguments of a call, the items of a collection, a `recur`'s new values and the like
//! are evaluated into the stack of handles one after another (see [`crate::emit`]). Where an
//! effect is one of them, the values evaluated before it are held there while it runs, and a
//! suspension leaves them in no place a binding names. This pass binds each such argument,
//! and every one evaluated before it, in a `let` around the form:
//!
//! ```text
//! (+ (:a x) (store/get ...))   =>   (let [#1 (:a x) #2 (store/get ...)] (+ #1 #2))
//! ```
//!
//! The arguments are still evaluated once each and in the same order, so the program means
//! what it meant: the same calls, the same errors, the same value. After it, an effect,
//! a deadline or a parallel form is evaluated with nothing on the stack of handles, and every
//! value live while it runs is in a binding, a loop's or a form's own state.
//!
//! What it leaves: a default of a `:keys` pattern that calls an effect is evaluated with the
//! destructured value held. No place to bind it is earlier, since the default runs only when
//! the key is missing.

use runtara_lisp_forms::{EffectCall, GBinding, GExpr, GPattern, Handler, ParallelBody};

/// A name no source binds: `#` begins a reader dispatch, never a symbol.
const PREFIX: &str = "#";

/// `expr` with every effect in an argument position bound in a `let` around its form.
pub(crate) fn settle(expr: &GExpr) -> GExpr {
    Settle { next: 0 }.expr(expr)
}

/// Whether evaluating `expr` can call an effect or suspend.
fn effectful(expr: &GExpr) -> bool {
    let mut found = false;
    expr.walk(&mut |e| {
        found |= matches!(
            e,
            GExpr::Effect(_) | GExpr::Deadline { .. } | GExpr::Parallel { .. }
        )
    });
    found
}

/// An argument that needs no binding: evaluating it can neither fail nor call anything, so
/// when it runs relative to the others makes no difference.
fn trivial(expr: &GExpr) -> bool {
    matches!(
        expr,
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Local { .. }
    )
}

struct Settle {
    next: u32,
}

impl Settle {
    fn fresh(&mut self) -> String {
        self.next += 1;
        format!("{PREFIX}{}", self.next)
    }

    /// Settle each of `args`, which are evaluated in order, and bind them, up to the last that
    /// is effectful, in `bindings`: what is left in their places reads the bindings.
    fn args(&mut self, args: &[GExpr], bindings: &mut Vec<GBinding>) -> Vec<GExpr> {
        let mut settled: Vec<GExpr> = args.iter().map(|a| self.expr(a)).collect();
        let Some(last) = settled.iter().rposition(effectful) else {
            return settled;
        };
        for arg in settled.iter_mut().take(last + 1) {
            if trivial(arg) {
                continue;
            }
            let name = self.fresh();
            let value = std::mem::replace(arg, GExpr::Local { name: name.clone() });
            bindings.push(GBinding {
                pattern: GPattern::Ident { name },
                value,
            });
        }
        settled
    }

    fn wrap(bindings: Vec<GBinding>, body: GExpr) -> GExpr {
        if bindings.is_empty() {
            body
        } else {
            GExpr::Let {
                bindings,
                body: Box::new(body),
            }
        }
    }

    fn boxed(&mut self, expr: &GExpr) -> Box<GExpr> {
        Box::new(self.expr(expr))
    }

    fn pattern(&mut self, pattern: &GPattern) -> GPattern {
        match pattern {
            GPattern::Wildcard | GPattern::Ident { .. } => pattern.clone(),
            GPattern::Keys {
                keys,
                defaults,
                as_name,
            } => GPattern::Keys {
                keys: keys.clone(),
                defaults: defaults
                    .iter()
                    .map(|(k, v)| (k.clone(), self.expr(v)))
                    .collect(),
                as_name: as_name.clone(),
            },
            GPattern::Vector {
                items,
                rest,
                as_name,
            } => GPattern::Vector {
                items: items.iter().map(|p| self.pattern(p)).collect(),
                rest: rest.as_ref().map(|r| Box::new(self.pattern(r))),
                as_name: as_name.clone(),
            },
        }
    }

    fn bindings(&mut self, bindings: &[GBinding]) -> Vec<GBinding> {
        bindings
            .iter()
            .map(|b| GBinding {
                pattern: self.pattern(&b.pattern),
                value: self.expr(&b.value),
            })
            .collect()
    }

    fn expr(&mut self, expr: &GExpr) -> GExpr {
        let mut bound = Vec::new();
        let settled = match expr {
            GExpr::Lit { .. }
            | GExpr::Kw { .. }
            | GExpr::Big { .. }
            | GExpr::Ref { .. }
            | GExpr::Local { .. } => return expr.clone(),
            GExpr::Vector { items } => GExpr::Vector {
                items: self.args(items, &mut bound),
            },
            GExpr::Set { items } => GExpr::Set {
                items: self.args(items, &mut bound),
            },
            GExpr::Entries { entries } => {
                let flat: Vec<GExpr> = entries
                    .iter()
                    .flat_map(|(k, v)| [k.clone(), v.clone()])
                    .collect();
                let mut flat = self.args(&flat, &mut bound).into_iter();
                let mut entries = Vec::new();
                while let (Some(k), Some(v)) = (flat.next(), flat.next()) {
                    entries.push((k, v));
                }
                GExpr::Entries { entries }
            }
            GExpr::Call { op, args } => GExpr::Call {
                op: *op,
                args: self.args(args, &mut bound),
            },
            GExpr::Fail { place, args } => GExpr::Fail {
                place: place.clone(),
                args: self.args(args, &mut bound),
            },
            GExpr::Recur { args } => GExpr::Recur {
                args: self.args(args, &mut bound),
            },
            GExpr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => {
                // The collection is evaluated first, then the initial value.
                let mut first: Vec<GExpr> = vec![(**collection).clone()];
                first.extend(init.iter().map(|i| (**i).clone()));
                let mut settled = self.args(&first, &mut bound).into_iter();
                let collection = Box::new(settled.next().expect("the collection"));
                let init = settled.next().map(Box::new);
                GExpr::Coll {
                    op: op.clone(),
                    params: params.clone(),
                    body: self.boxed(body),
                    collection,
                    init,
                }
            }
            GExpr::Let { bindings, body } => GExpr::Let {
                bindings: self.bindings(bindings),
                body: self.boxed(body),
            },
            GExpr::Loop {
                bindings,
                body,
                track_path,
            } => GExpr::Loop {
                bindings: self.bindings(bindings),
                body: self.boxed(body),
                track_path: *track_path,
            },
            GExpr::If {
                cond,
                then_branch,
                else_branch,
            } => GExpr::If {
                cond: self.boxed(cond),
                then_branch: self.boxed(then_branch),
                else_branch: else_branch.as_ref().map(|e| self.boxed(e)),
            },
            GExpr::Effect(call) => {
                // The input is evaluated with nothing held; the options after it, with the
                // input held. Where the options are effectful, both are bound.
                let input = self.expr(&call.input);
                let options = call.options.as_ref().map(|o| self.expr(o));
                let (input, options) = match options {
                    Some(options) if effectful(&options) => {
                        let mut settled = self.args(&[input, options], &mut bound).into_iter();
                        (settled.next().unwrap(), settled.next())
                    }
                    options => (input, options),
                };
                GExpr::Effect(EffectCall {
                    effect: call.effect.clone(),
                    input: Box::new(input),
                    options: options.map(Box::new),
                    span: call.span,
                })
            }
            GExpr::Deadline { millis, body } => {
                let millis = self.args(std::slice::from_ref(millis), &mut bound);
                GExpr::Deadline {
                    millis: Box::new(millis.into_iter().next().unwrap()),
                    body: self.boxed(body),
                }
            }
            GExpr::Each {
                item,
                index,
                collection,
                overlap,
                limit,
                body,
            } => {
                let collection = self.args(std::slice::from_ref(collection), &mut bound);
                GExpr::Each {
                    item: item.clone(),
                    index: index.clone(),
                    collection: Box::new(collection.into_iter().next().unwrap()),
                    overlap: *overlap,
                    limit: *limit,
                    body: self.boxed(body),
                }
            }
            GExpr::Parallel { bodies } => GExpr::Parallel {
                bodies: bodies
                    .iter()
                    .map(|b| ParallelBody {
                        name: b.name.clone(),
                        body: self.expr(&b.body),
                        defer_error: b.defer_error,
                    })
                    .collect(),
            },
            GExpr::Group {
                step,
                handler,
                body,
            } => GExpr::Group {
                step: step.clone(),
                handler: handler.as_ref().map(|h| Handler {
                    error: h.error.clone(),
                    body: self.boxed(&h.body),
                }),
                body: self.boxed(body),
            },
        };
        Self::wrap(bound, settled)
    }
}

/// Whether every effect, deadline and parallel form in `expr` is in a place where nothing is
/// pending: in no argument position of a form that evaluates its arguments one after
/// another, nor in a call's options.
#[cfg(test)]
pub(crate) fn is_settled(expr: &GExpr) -> bool {
    fn pure(args: &[GExpr]) -> bool {
        !args.iter().any(effectful)
    }
    let mut ok = true;
    expr.walk(&mut |e| {
        ok &= match e {
            GExpr::Vector { items } | GExpr::Set { items } => pure(items),
            GExpr::Entries { entries } => {
                entries.iter().all(|(k, v)| !effectful(k) && !effectful(v))
            }
            GExpr::Call { args, .. } | GExpr::Fail { args, .. } | GExpr::Recur { args } => {
                pure(args)
            }
            GExpr::Coll {
                collection, init, ..
            } => !effectful(collection) && init.as_ref().is_none_or(|i| !effectful(i)),
            GExpr::Effect(call) => call.options.as_ref().is_none_or(|o| !effectful(o)),
            GExpr::Deadline { millis, .. } => !effectful(millis),
            GExpr::Each { collection, .. } => !effectful(collection),
            _ => true,
        }
    });
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::EffectName;
    use runtara_lisp::pure_expr::PureExprOp;
    use serde_json::json;

    fn effect(name: &str) -> GExpr {
        GExpr::Effect(EffectCall {
            effect: EffectName::parse(name).unwrap(),
            input: Box::new(GExpr::map([])),
            options: None,
            span: None,
        })
    }

    fn local(name: &str) -> GExpr {
        GExpr::Local {
            name: name.to_string(),
        }
    }

    fn field(name: &str) -> GExpr {
        GExpr::Ref {
            path: format!("data.{name}"),
        }
    }

    fn call(op: PureExprOp, args: Vec<GExpr>) -> GExpr {
        GExpr::Call { op, args }
    }

    fn bind(name: &str, value: GExpr) -> GBinding {
        GBinding {
            pattern: GPattern::Ident {
                name: name.to_string(),
            },
            value,
        }
    }

    #[test]
    fn an_effect_and_the_arguments_before_it_are_bound_in_order() {
        let before = call(
            PureExprOp::Add,
            vec![field("a"), effect("store/get"), field("b")],
        );
        let after = settle(&before);
        assert_eq!(
            after,
            GExpr::Let {
                bindings: vec![bind("#1", field("a")), bind("#2", effect("store/get"))],
                body: Box::new(call(
                    PureExprOp::Add,
                    vec![local("#1"), local("#2"), field("b")]
                )),
            }
        );
        assert!(!is_settled(&before));
        assert!(is_settled(&after));
    }

    #[test]
    fn an_argument_that_cannot_fail_is_left_in_place() {
        let lit = GExpr::Lit { value: json!(1) };
        let before = call(
            PureExprOp::Add,
            vec![lit.clone(), local("x"), effect("store/get")],
        );
        assert_eq!(
            settle(&before),
            GExpr::Let {
                bindings: vec![bind("#1", effect("store/get"))],
                body: Box::new(call(PureExprOp::Add, vec![lit, local("x"), local("#1")])),
            }
        );
    }

    #[test]
    fn a_form_with_no_effect_in_its_arguments_is_unchanged() {
        let pure = call(PureExprOp::Add, vec![field("a"), field("b")]);
        assert_eq!(settle(&pure), pure);
        let first = GExpr::Let {
            bindings: vec![bind("x", effect("store/get"))],
            body: Box::new(call(PureExprOp::Add, vec![local("x"), field("b")])),
        };
        assert_eq!(settle(&first), first);
    }

    #[test]
    fn nested_effects_are_bound_where_they_are() {
        // (+ 1 (:k (store/get))) and (recur (inc n) (+ t (:k (store/get))))
        let inner = call(
            PureExprOp::Get,
            vec![effect("store/get"), GExpr::Kw { name: "k".into() }],
        );
        let recur = GExpr::Recur {
            args: vec![
                call(PureExprOp::Inc, vec![local("n")]),
                call(PureExprOp::Add, vec![local("t"), inner]),
            ],
        };
        let after = settle(&recur);
        assert!(is_settled(&after));
        let GExpr::Let { bindings, body } = &after else {
            panic!("{after:?}")
        };
        assert_eq!(
            bindings.len(),
            2,
            "the first argument is bound before the second"
        );
        assert!(matches!(**body, GExpr::Recur { .. }));
    }

    #[test]
    fn effectful_options_bind_the_input_before_them() {
        let call = GExpr::Effect(EffectCall {
            effect: EffectName::parse("mail/send").unwrap(),
            input: Box::new(field("to")),
            options: Some(Box::new(effect("store/get"))),
            span: None,
        });
        let after = settle(&call);
        assert!(is_settled(&after));
        let GExpr::Let { bindings, .. } = &after else {
            panic!("{after:?}")
        };
        assert_eq!(bindings[0].value, field("to"));
        assert_eq!(bindings[1].value, effect("store/get"));
    }

    #[test]
    fn a_collection_a_deadline_and_each_bind_what_they_evaluate_first() {
        let each = GExpr::Each {
            item: "x".into(),
            index: None,
            collection: Box::new(effect("store/list")),
            overlap: false,
            limit: None,
            body: Box::new(effect("store/get")),
        };
        let deadline = GExpr::Deadline {
            millis: Box::new(effect("store/limit")),
            body: Box::new(effect("store/get")),
        };
        for before in [each, deadline] {
            assert!(!is_settled(&before));
            assert!(is_settled(&settle(&before)));
        }
    }
}
