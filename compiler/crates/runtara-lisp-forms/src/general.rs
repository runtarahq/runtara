// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The general kernel: the pure forms, an effect call and a group.
//!
//! This is what the compiler compiles. It knows nothing of the forms an author writes for
//! steps: a pass ([`crate::lower`]) rewrites each of those into these.
//!
//! With these the compiler compiles everything a workflow is; nothing else is a form to it.

use std::collections::BTreeMap;

use runtara_lisp::EffectName;
use runtara_lisp::pure_expr::{CollOp, PureExprIr, PureExprOp, PureLetPattern};
use runtara_lisp::span::Span;
use serde_json::Value;

pub use runtara_lisp::node_ids::IdFrom;

/// A call of a declared effect.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectCall {
    pub effect: EffectName,
    /// The effect's inputs: an expression that gives a map.
    pub input: Box<GExpr>,
    /// What the call asks of the host beside its inputs, such as a time limit: an expression
    /// that gives a map.
    pub options: Option<Box<GExpr>>,
    /// Source span of the call, when lowered from source. Kept off-Wasm for `Description`.
    pub span: Option<Span>,
}

/// The step a group is, when it has a name. Its effects belong to that step, and a plug may
/// record its outcome and skip it after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// A step ID as `runtara_durable_keys` has it: lowercase letters, digits and `-`.
    pub id: String,
    /// What kind of step it is, for a plug's events.
    pub kind: String,
    /// The primary effect this step calls (`namespace/member`), when the step is a call of an
    /// effect. `None` for composite control-flow steps (`Loop`, `Each`).
    pub effect: Option<String>,
    pub name: Option<String>,
    /// Where the id came from: a name (the step's `:id`, or the name it is bound to), or what
    /// the step does. A name to show is `name`.
    pub id_from: IdFrom,
    /// Source span of the step, when lowered from source. Kept off-Wasm for `Description`.
    pub span: Option<Span>,
}

/// A `fail` the author wrote: the place a plug is told of when it runs. It is no step, and
/// nothing records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailPlace {
    /// The `fail`'s id: the name it is bound to, or a number (`fail-1`). A step ID's
    /// characters, but no step's: it is never part of a key.
    pub id: String,
    pub id_from: IdFrom,
    /// Source span of the `fail`, when lowered from source. Kept off-Wasm for `Description`.
    pub span: Option<Span>,
}

/// What a group does when its body fails: `body` runs with the error bound to `error`, and
/// its value is the group's.
#[derive(Debug, Clone, PartialEq)]
pub struct Handler {
    pub error: String,
    pub body: Box<GExpr>,
}

/// The left side of a `let` binding.
#[derive(Debug, Clone, PartialEq)]
pub enum GPattern {
    Wildcard,
    Ident {
        name: String,
    },
    Keys {
        keys: Vec<String>,
        defaults: BTreeMap<String, GExpr>,
        as_name: Option<String>,
    },
    Vector {
        items: Vec<GPattern>,
        rest: Option<Box<GPattern>>,
        as_name: Option<String>,
    },
}

/// One binding of a `let` or `loop`.
#[derive(Debug, Clone, PartialEq)]
pub struct GBinding {
    pub pattern: GPattern,
    pub value: GExpr,
}

/// One body of a [`GExpr::Parallel`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParallelBody {
    pub name: String,
    pub body: GExpr,
    /// When `true` (a `future` branch), failures are captured as an `RValue::DeferredError`
    /// and surfaced when dereferenced (`@name`). When `false` (e.g. main-line bindings
    /// overlapped with futures), a failure fails the `Parallel` form immediately.
    pub defer_error: bool,
}

/// An expression of the general kernel. The pure forms are [`PureExprIr`]'s, with the same
/// meaning; any sub-expression may hold an effect.
#[derive(Debug, Clone, PartialEq)]
pub enum GExpr {
    Lit {
        value: Value,
    },
    Kw {
        name: String,
    },
    Big {
        digits: String,
    },
    /// A path into the program's input.
    Ref {
        path: String,
    },
    Local {
        name: String,
    },
    Vector {
        items: Vec<GExpr>,
    },
    Set {
        items: Vec<GExpr>,
    },
    /// A map: each key, then its value, in order.
    Entries {
        entries: Vec<(GExpr, GExpr)>,
    },
    Call {
        op: PureExprOp,
        args: Vec<GExpr>,
    },
    /// `(fail args...)` at a place of its own: what [`PureExprOp::Fail`] does, and a plug is
    /// told the error first. A `fail` with no place (one a program was given as a pure
    /// expression, or one the compiler made) is a [`GExpr::Call`].
    Fail {
        place: FailPlace,
        args: Vec<GExpr>,
    },
    /// A collection form. Its function's body holds no effect.
    Coll {
        op: CollOp,
        params: Vec<String>,
        body: Box<GExpr>,
        collection: Box<GExpr>,
        init: Option<Box<GExpr>>,
    },
    Let {
        bindings: Vec<GBinding>,
        body: Box<GExpr>,
    },
    /// A `loop`: bindings are bound as a `let`'s on pass 0; the body's value is the loop's
    /// unless a tail of it is a [`GExpr::Recur`], which re-binds the patterns and runs the
    /// body again.
    ///
    /// When `track_path` is `true`, each pass is an entry in the path of the effects inside
    /// it (so the loop must sit inside a step `Group`). When `false`, the loop is pure and
    /// has no place in the path.
    Loop {
        bindings: Vec<GBinding>,
        body: Box<GExpr>,
        track_path: bool,
    },
    /// In tail position of a [`GExpr::Loop`]: its bindings are bound again, one to each
    /// argument, and the body runs again.
    Recur {
        args: Vec<GExpr>,
    },
    If {
        cond: Box<GExpr>,
        then_branch: Box<GExpr>,
        else_branch: Option<Box<GExpr>>,
    },
    Effect(EffectCall),
    /// A body that must finish within `millis` milliseconds. The clock, an effect the
    /// embedder declares as such, is read once on entry; every effect call inside is given
    /// the time it expires, and it is the call's import that fails a call made too late.
    /// Inside another deadline, the sooner expiry holds.
    Deadline {
        millis: Box<GExpr>,
        body: Box<GExpr>,
    },
    /// One run of the body for each item of a collection, in order, with `item` bound and
    /// `index` to the item's position. Its value is the vector of the bodies' values.
    ///
    /// Each item is an entry in the path. With `overlap`, the runs are parallel bodies: see
    /// [`GExpr::Parallel`]. At most `limit` of them overlap: the items are taken that many at
    /// a time.
    Each {
        item: String,
        index: Option<String>,
        collection: Box<GExpr>,
        overlap: bool,
        limit: Option<u32>,
        body: Box<GExpr>,
    },
    /// Bodies that may overlap, each under a name. Its value is a map from each name to its
    /// body's value, and is what running the bodies in order gives.
    ///
    /// Each body is an entry in the path. A body that suspends does not stop the others:
    /// every body runs until it ends or suspends, and then the form suspends with what would
    /// wake each of those waiting. A body with `defer_error == true` captures its failure as
    /// a deferred error; one with `defer_error == false` fails the form at once.
    ///
    /// Where the embedder's effects can be started, the calls of the bodies overlap: the
    /// bodies first run ahead of their turn, each as far as a call whose outcome is not
    /// known, which is started; the form waits for those, and goes round again until nothing
    /// more starts. Then the bodies run in order, each call answered by what was started.
    Parallel {
        bodies: Vec<ParallelBody>,
    },
    /// The one container: a body, with an optional name and an optional handler.
    ///
    /// - With a `step`, the group is that step: a plug is told when it is entered and when
    ///   it ends, and may skip it with a recorded outcome.
    /// - With a `handler`, a failure of the body runs it. A suspension is not a failure and
    ///   is not handled.
    /// - The outcome a plug is told is the one after the handler, so a recorded group skips
    ///   its body and its handler together.
    Group {
        step: Option<Step>,
        handler: Option<Handler>,
        body: Box<GExpr>,
    },
}

impl GExpr {
    /// A map with string keys, in the order given.
    pub fn map(entries: impl IntoIterator<Item = (&'static str, GExpr)>) -> Self {
        Self::Entries {
            entries: entries
                .into_iter()
                .map(|(key, value)| (Self::string(key), value))
                .collect(),
        }
    }

    pub fn string(text: &str) -> Self {
        Self::Lit {
            value: Value::String(text.to_string()),
        }
    }

    /// Whether this expression is a step, maybe inside groups that are no step (a `try`): a
    /// parallel body that is one names itself after it.
    pub fn is_step(&self) -> bool {
        match self {
            Self::Group { step: Some(_), .. } => true,
            Self::Group {
                step: None, body, ..
            } => body.is_step(),
            _ => false,
        }
    }

    /// Whether this expression is, or holds, an effect call or a deadline (which reads the clock effect).
    pub fn has_effect(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| found |= matches!(e, Self::Effect(_) | Self::Deadline { .. }));
        found
    }

    /// Call `f` on this expression and every expression inside it, outermost first.
    pub fn walk(&self, f: &mut dyn FnMut(&GExpr)) {
        f(self);
        let mut each = |e: &GExpr| e.walk(f);
        fn pattern(p: &GPattern, each: &mut dyn FnMut(&GExpr)) {
            match p {
                GPattern::Wildcard | GPattern::Ident { .. } => {}
                GPattern::Keys { defaults, .. } => defaults.values().for_each(each),
                GPattern::Vector { items, rest, .. } => {
                    for item in items {
                        pattern(item, each);
                    }
                    if let Some(rest) = rest {
                        pattern(rest, each);
                    }
                }
            }
        }
        match self {
            Self::Lit { .. }
            | Self::Kw { .. }
            | Self::Big { .. }
            | Self::Ref { .. }
            | Self::Local { .. } => {}
            Self::Vector { items } | Self::Set { items } => items.iter().for_each(each),
            Self::Entries { entries } => {
                for (key, value) in entries {
                    each(key);
                    each(value);
                }
            }
            Self::Call { args, .. } | Self::Fail { args, .. } => args.iter().for_each(each),
            Self::Coll {
                body,
                collection,
                init,
                ..
            } => {
                each(collection);
                init.iter().for_each(|i| each(i));
                each(body);
            }
            Self::Let { bindings, body } | Self::Loop { bindings, body, .. } => {
                for binding in bindings {
                    each(&binding.value);
                    pattern(&binding.pattern, &mut each);
                }
                each(body);
            }
            Self::Recur { args } => args.iter().for_each(each),
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                each(cond);
                each(then_branch);
                else_branch.iter().for_each(|e| each(e));
            }
            Self::Effect(call) => {
                each(&call.input);
                call.options.iter().for_each(|o| each(o));
            }
            Self::Deadline { millis, body } => {
                each(millis);
                each(body);
            }
            Self::Each {
                collection, body, ..
            } => {
                each(collection);
                each(body);
            }
            Self::Parallel { bodies } => bodies.iter().for_each(|b| each(&b.body)),
            Self::Group { body, handler, .. } => {
                each(body);
                handler.iter().for_each(|h| each(&h.body));
            }
        }
    }
}

impl GExpr {
    /// Call `f` on this expression and every expression inside it, outermost first, to
    /// change them. `f` is called on what it left: an expression it replaces is then walked.
    pub fn walk_mut(&mut self, f: &mut dyn FnMut(&mut GExpr)) {
        f(self);
        fn pattern(p: &mut GPattern, f: &mut dyn FnMut(&mut GExpr)) {
            match p {
                GPattern::Wildcard | GPattern::Ident { .. } => {}
                GPattern::Keys { defaults, .. } => {
                    defaults.values_mut().for_each(|d| d.walk_mut(f));
                }
                GPattern::Vector { items, rest, .. } => {
                    for item in items {
                        pattern(item, f);
                    }
                    if let Some(rest) = rest {
                        pattern(rest, f);
                    }
                }
            }
        }
        match self {
            Self::Lit { .. }
            | Self::Kw { .. }
            | Self::Big { .. }
            | Self::Ref { .. }
            | Self::Local { .. } => {}
            Self::Vector { items } | Self::Set { items } => {
                items.iter_mut().for_each(|i| i.walk_mut(f));
            }
            Self::Entries { entries } => {
                for (key, value) in entries {
                    key.walk_mut(f);
                    value.walk_mut(f);
                }
            }
            Self::Call { args, .. } | Self::Fail { args, .. } => {
                args.iter_mut().for_each(|a| a.walk_mut(f))
            }
            Self::Coll {
                body,
                collection,
                init,
                ..
            } => {
                collection.walk_mut(f);
                init.iter_mut().for_each(|i| i.walk_mut(f));
                body.walk_mut(f);
            }
            Self::Let { bindings, body } | Self::Loop { bindings, body, .. } => {
                for binding in bindings {
                    binding.value.walk_mut(f);
                    pattern(&mut binding.pattern, f);
                }
                body.walk_mut(f);
            }
            Self::Recur { args } => args.iter_mut().for_each(|a| a.walk_mut(f)),
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                cond.walk_mut(f);
                then_branch.walk_mut(f);
                else_branch.iter_mut().for_each(|e| e.walk_mut(f));
            }
            Self::Effect(call) => {
                call.input.walk_mut(f);
                call.options.iter_mut().for_each(|o| o.walk_mut(f));
            }
            Self::Deadline { millis, body } => {
                millis.walk_mut(f);
                body.walk_mut(f);
            }
            Self::Each {
                collection, body, ..
            } => {
                collection.walk_mut(f);
                body.walk_mut(f);
            }
            Self::Parallel { bodies } => bodies.iter_mut().for_each(|b| b.body.walk_mut(f)),
            Self::Group { body, handler, .. } => {
                body.walk_mut(f);
                handler.iter_mut().for_each(|h| h.body.walk_mut(f));
            }
        }
    }

    /// Give every step inside a new id: what `rename` makes of the one it has, and every
    /// `fail` too. A program brought into another, such as a child workflow's body, keeps its
    /// steps apart from the other's this way.
    pub fn rename_steps(&mut self, rename: &dyn Fn(&str) -> String) {
        self.walk_mut(&mut |e| match e {
            Self::Group {
                step: Some(step), ..
            } => step.id = rename(&step.id),
            Self::Fail { place, .. } => place.id = rename(&place.id),
            _ => {}
        });
    }

    /// Put `with(path)` in place of each reference into the program's input for which it
    /// gives an expression. A program brought into another reads the other's values where it
    /// read its own input.
    ///
    /// Replacements are not walked again, so mapping `Ref("data")` to an expression that
    /// itself references `Ref("data")` terminates.
    pub fn replace_refs(&mut self, with: &dyn Fn(&str) -> Option<GExpr>) {
        fn pattern(p: &mut GPattern, with: &dyn Fn(&str) -> Option<GExpr>) {
            match p {
                GPattern::Wildcard | GPattern::Ident { .. } => {}
                GPattern::Keys { defaults, .. } => {
                    defaults.values_mut().for_each(|d| d.replace_refs(with));
                }
                GPattern::Vector { items, rest, .. } => {
                    for item in items {
                        pattern(item, with);
                    }
                    if let Some(rest) = rest {
                        pattern(rest, with);
                    }
                }
            }
        }
        match self {
            Self::Ref { path } => {
                if let Some(replacement) = with(path) {
                    *self = replacement;
                }
            }
            Self::Lit { .. } | Self::Kw { .. } | Self::Big { .. } | Self::Local { .. } => {}
            Self::Vector { items } | Self::Set { items } => {
                items.iter_mut().for_each(|i| i.replace_refs(with));
            }
            Self::Entries { entries } => {
                for (key, value) in entries {
                    key.replace_refs(with);
                    value.replace_refs(with);
                }
            }
            Self::Call { args, .. } | Self::Fail { args, .. } => {
                args.iter_mut().for_each(|a| a.replace_refs(with))
            }
            Self::Coll {
                body,
                collection,
                init,
                ..
            } => {
                collection.replace_refs(with);
                init.iter_mut().for_each(|i| i.replace_refs(with));
                body.replace_refs(with);
            }
            Self::Let { bindings, body } | Self::Loop { bindings, body, .. } => {
                for binding in bindings {
                    binding.value.replace_refs(with);
                    pattern(&mut binding.pattern, with);
                }
                body.replace_refs(with);
            }
            Self::Recur { args } => args.iter_mut().for_each(|a| a.replace_refs(with)),
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                cond.replace_refs(with);
                then_branch.replace_refs(with);
                else_branch.iter_mut().for_each(|e| e.replace_refs(with));
            }
            Self::Effect(call) => {
                call.input.replace_refs(with);
                call.options.iter_mut().for_each(|o| o.replace_refs(with));
            }
            Self::Deadline { millis, body } => {
                millis.replace_refs(with);
                body.replace_refs(with);
            }
            Self::Each {
                collection, body, ..
            } => {
                collection.replace_refs(with);
                body.replace_refs(with);
            }
            Self::Parallel { bodies } => bodies.iter_mut().for_each(|b| b.body.replace_refs(with)),
            Self::Group { body, handler, .. } => {
                body.replace_refs(with);
                handler.iter_mut().for_each(|h| h.body.replace_refs(with));
            }
        }
    }
}

impl From<&PureLetPattern> for GPattern {
    fn from(pattern: &PureLetPattern) -> Self {
        match pattern {
            PureLetPattern::Wildcard => Self::Wildcard,
            PureLetPattern::Ident { name } => Self::Ident { name: name.clone() },
            PureLetPattern::Keys {
                keys,
                defaults,
                as_name,
            } => Self::Keys {
                keys: keys.clone(),
                defaults: defaults
                    .iter()
                    .map(|(key, default)| (key.clone(), default.into()))
                    .collect(),
                as_name: as_name.clone(),
            },
            PureLetPattern::Vector {
                items,
                rest,
                as_name,
            } => Self::Vector {
                items: items.iter().map(Into::into).collect(),
                rest: rest.as_deref().map(|rest| Box::new(rest.into())),
                as_name: as_name.clone(),
            },
        }
    }
}

impl From<&PureExprIr> for GExpr {
    fn from(expr: &PureExprIr) -> Self {
        let boxed = |e: &PureExprIr| Box::new(Self::from(e));
        let all = |items: &[PureExprIr]| items.iter().map(Self::from).collect();
        match expr {
            PureExprIr::Lit { value } => Self::Lit {
                value: value.clone(),
            },
            PureExprIr::Kw { name } => Self::Kw { name: name.clone() },
            PureExprIr::Big { digits } => Self::Big {
                digits: digits.clone(),
            },
            PureExprIr::Ref { path } => Self::Ref { path: path.clone() },
            PureExprIr::Local { name } => Self::Local { name: name.clone() },
            PureExprIr::Vector { items } => Self::Vector { items: all(items) },
            PureExprIr::Set { items } => Self::Set { items: all(items) },
            PureExprIr::Entries { entries } => Self::Entries {
                entries: entries
                    .iter()
                    .map(|(key, value)| (key.into(), value.into()))
                    .collect(),
            },
            PureExprIr::Call { op, args } => Self::Call {
                op: *op,
                args: all(args),
            },
            PureExprIr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => Self::Coll {
                op: op.clone(),
                params: params.clone(),
                body: boxed(body),
                collection: boxed(collection),
                init: init.as_deref().map(boxed),
            },
            PureExprIr::Let { bindings, body } => Self::Let {
                bindings: bindings
                    .iter()
                    .map(|binding| GBinding {
                        pattern: (&binding.pattern).into(),
                        value: (&binding.value).into(),
                    })
                    .collect(),
                body: boxed(body),
            },
            PureExprIr::If {
                cond,
                then_branch,
                else_branch,
            } => Self::If {
                cond: boxed(cond),
                then_branch: boxed(then_branch),
                else_branch: else_branch.as_deref().map(boxed),
            },
            PureExprIr::Loop { bindings, body } => Self::Loop {
                bindings: bindings
                    .iter()
                    .map(|binding| GBinding {
                        pattern: (&binding.pattern).into(),
                        value: (&binding.value).into(),
                    })
                    .collect(),
                body: boxed(body),
                track_path: false,
            },
            PureExprIr::Recur { args } => Self::Recur { args: all(args) },
            PureExprIr::Try {
                body,
                error_var,
                handler,
            } => Self::Group {
                step: None,
                handler: Some(Handler {
                    error: error_var.clone(),
                    body: boxed(handler),
                }),
                body: boxed(body),
            },
        }
    }
}
