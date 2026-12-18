// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The kernel: what a workflow means, with every piece of sugar expanded.
//!
//! Parsing produces the surface tree ([`Expr`]): the forms as written, which the studio
//! projects, edits and formats. [`expand`] turns it into a [`KExpr`], the small language every
//! pass that decides what a program means works on (pure IR, evaluation, dry-run, dataflow,
//! validation, compilation).
//!
//! The kernel's special forms are `let`, `if` and `fn` (a [`Lambda`], only ever in a callback
//! position). Everything else is a call: a pure op, a collection op taking a [`Lambda`], a
//! `defn-` helper, or an operation of one durability kind ([`Effect`], [`Await`],
//! [`Control`]). `cond`, `case` and `do` do not exist here: they are nested `if`s and `let`s.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::Value;

use runtara_lisp::ast::{
    CaseLiteral, EffectCallExpr, Expr, LetBinding, LetPattern, LispHelper, MapKey, ParallelBinding,
    PureOp,
};

use super::model::{
    AgentExpr, Await as StepAwait, DelayExpr, Effect as StepEffect, EmbedWorkflowExpr, ErrorExpr,
    JournalExpr, LispWaitForSignalAction, LogExpr, OnWaitClause, SetStateExpr, SplitExpr, StepNode,
    WaitForInstancesExpr, WaitForSignalExpr, WhileExpr,
};
use super::read::{read_fail, read_step};
use runtara_lisp::Diagnostic;
use runtara_lisp::span::{Span, Spanned};

/// A literal value.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Nil,
    Bool(bool),
    Int(i64),
    /// An integer literal too large for `i64`, as written (`12345678901234567890` or `1N`).
    BigInt(String),
    Float(f64),
    Str(String),
    Keyword(String),
}

/// `(fn [params] body)` in a callback position. A lambda never escapes: it is only ever an
/// argument of a collection op or a control op.
#[derive(Debug, Clone, PartialEq)]
pub struct Lambda {
    pub params: Vec<Spanned<String>>,
    pub body: Box<Spanned<KExpr>>,
}

/// A pure higher-order collection op: the IR's. Its lambda's parameters, in order:
/// `[item]`, except `MapIndexed` (`[index item]`) and `Reduce` (`[acc item]`).
pub use runtara_lisp::pure_expr::CollOp;

/// An operation that asks the outside world for something: its result is recorded the first
/// time and replayed after.
pub type Effect = super::model::Effect<KExpr>;

/// An operation that suspends until something external happens.
pub type Await = super::model::Await<KExpr>;

/// An operation that arranges other code and has no durability of its own.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Split(SplitExpr<KExpr>),
    While(WhileExpr<KExpr>),
    Parallel(Vec<ParallelBinding<KExpr>>),
    /// `(try (fn [] body) (fn [error_var] handler))`. The handler is an ordinary
    /// expression: it runs whenever the body fails, and its value is the try's value.
    Try {
        body: Box<Spanned<KExpr>>,
        error_var: Spanned<String>,
        handler: Box<Spanned<KExpr>>,
    },
}

/// A kernel expression.
#[derive(Debug, Clone, PartialEq)]
pub enum KExpr {
    Lit(Lit),
    /// A name, with an optional static key path (`data.orderId`): `get-in` on the name.
    Ref(String),
    Vector(Vec<Spanned<KExpr>>),
    Set(Vec<Spanned<KExpr>>),
    Map(Vec<(Spanned<MapKey>, Spanned<KExpr>)>),
    Let {
        bindings: Vec<LetBinding<KExpr>>,
        body: Box<Spanned<KExpr>>,
    },
    If {
        cond: Box<Spanned<KExpr>>,
        then_branch: Box<Spanned<KExpr>>,
        else_branch: Option<Box<Spanned<KExpr>>>,
    },
    /// A call of a pure op.
    Pure {
        op: PureOp,
        args: Vec<Spanned<KExpr>>,
    },
    /// A call of a pure collection op with its callback.
    Coll {
        op: CollOp,
        f: Lambda,
        collection: Box<Spanned<KExpr>>,
        /// `reduce`'s initial value.
        init: Option<Box<Spanned<KExpr>>>,
    },
    /// A call of a `defn-` helper: `args` as written, `inlined` the body with them substituted.
    Helper {
        name: String,
        args: Vec<Spanned<KExpr>>,
        inlined: Box<Spanned<KExpr>>,
    },
    Effect(Effect),
    Await(Await),
    Control(Control),
    /// A `loop` with no effect in it, which is a pure expression and not a step: the
    /// bindings, as a `let`'s, and a body whose tails are its value or a [`KExpr::Recur`]
    /// that starts the next pass.
    Loop {
        bindings: Vec<LetBinding<KExpr>>,
        body: Box<Spanned<KExpr>>,
    },
    /// `(recur args...)`. In a loop that is a step, the loop's tail rewrite replaces every
    /// one; in a pure [`KExpr::Loop`] it stays, in tail position.
    Recur(Vec<Spanned<KExpr>>),
}

impl KExpr {
    /// Whether this expression is, or contains, an effect, await or control op.
    pub fn is_effectful(&self) -> bool {
        match self {
            Self::Lit(_) | Self::Ref(_) => false,
            Self::Vector(items) | Self::Set(items) => items.iter().any(|i| i.node.is_effectful()),
            Self::Map(entries) => entries.iter().any(|(_, v)| v.node.is_effectful()),
            Self::Let { bindings, body } | Self::Loop { bindings, body } => {
                bindings.iter().any(|b| {
                    b.value.node.is_effectful()
                        || b.pattern
                            .default_exprs()
                            .iter()
                            .any(|d| d.node.is_effectful())
                }) || body.node.is_effectful()
            }
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                cond.node.is_effectful()
                    || then_branch.node.is_effectful()
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            Self::Pure { args, .. } => args.iter().any(|a| a.node.is_effectful()),
            Self::Coll {
                f,
                collection,
                init,
                ..
            } => {
                f.body.node.is_effectful()
                    || collection.node.is_effectful()
                    || init.as_ref().is_some_and(|i| i.node.is_effectful())
            }
            Self::Helper { args, inlined, .. } => {
                args.iter().any(|a| a.node.is_effectful()) || inlined.node.is_effectful()
            }
            Self::Effect(_) | Self::Await(_) | Self::Control(_) => true,
            Self::Recur(args) => args.iter().any(|a| a.node.is_effectful()),
        }
    }
}

impl KExpr {
    /// Every direct sub-expression, in source order, including those in a step's options and
    /// a callback's body.
    pub fn children(&self) -> Vec<&Spanned<KExpr>> {
        let mut out: Vec<&Spanned<KExpr>> = Vec::new();
        fn opt<'a>(out: &mut Vec<&'a Spanned<KExpr>>, e: &'a Option<Box<Spanned<KExpr>>>) {
            if let Some(e) = e {
                out.push(e);
            }
        }
        fn pattern<'a>(out: &mut Vec<&'a Spanned<KExpr>>, p: &'a LetPattern<KExpr>) {
            out.extend(p.default_exprs());
        }
        match self {
            Self::Lit(_) | Self::Ref(_) => {}
            Self::Vector(items) | Self::Set(items) => out.extend(items),
            Self::Map(entries) => out.extend(entries.iter().map(|(_, v)| v)),
            Self::Let { bindings, body } | Self::Loop { bindings, body } => {
                for b in bindings {
                    pattern(&mut out, &b.pattern);
                    out.push(&b.value);
                }
                out.push(body);
            }
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                out.push(cond);
                out.push(then_branch);
                opt(&mut out, else_branch);
            }
            Self::Pure { args, .. } => out.extend(args),
            Self::Coll {
                f,
                collection,
                init,
                ..
            } => {
                opt(&mut out, init);
                out.push(collection);
                out.push(&f.body);
            }
            Self::Helper { args, .. } | Self::Recur(args) => out.extend(args),
            Self::Effect(Effect::Agent(a)) => {
                opt(&mut out, &a.connection);
                out.extend(a.input.values());
                opt(&mut out, &a.timeout_ms);
            }
            Self::Effect(Effect::EmbedWorkflow(w)) => {
                out.extend(w.input.values());
                opt(&mut out, &w.timeout_ms);
            }
            Self::Effect(Effect::SetState(st)) => out.extend(st.values.values()),
            Self::Effect(Effect::GetState(_)) => {}
            Self::Effect(Effect::Journal(j)) => opt(&mut out, &j.bound),
            Self::Effect(Effect::Log(l)) => {
                out.push(&l.message);
                out.extend(l.context.values());
            }
            Self::Effect(Effect::Fail(e)) => {
                out.push(&e.message);
                out.extend(e.context.values());
            }
            Self::Await(Await::Delay(d)) => out.push(&d.duration_ms),
            Self::Await(Await::WaitForSignal(w)) => {
                opt(&mut out, &w.timeout_ms);
                opt(&mut out, &w.message);
                opt(&mut out, &w.assignee);
                if let Some(act) = &w.action {
                    out.extend(act.correlation.values());
                    out.extend(act.context.values());
                    opt(&mut out, &act.context_order);
                }
                if let Some(ow) = &w.on_wait {
                    out.push(&ow.body);
                }
            }
            Self::Await(Await::WaitForInstances(w)) => {
                out.push(&w.instance_ids);
                opt(&mut out, &w.deadline_ms);
            }
            Self::Control(Control::Split(sp)) => {
                out.push(&sp.collection);
                opt(&mut out, &sp.timeout_ms);
                out.push(&sp.body);
            }
            Self::Control(Control::While(w)) => {
                out.push(&w.condition);
                opt(&mut out, &w.timeout_ms);
                out.push(&w.body);
            }
            Self::Control(Control::Parallel(branches)) => {
                out.extend(branches.iter().map(|b| &b.value));
            }
            Self::Control(Control::Try { body, handler, .. }) => {
                out.push(body);
                out.push(handler);
            }
        }
        out
    }

    /// Whether this expression is, or contains, a node `pred` holds for.
    pub fn any(&self, pred: &dyn Fn(&KExpr) -> bool) -> bool {
        pred(self) || self.children().iter().any(|c| c.node.any(pred))
    }

    /// Whether this is a single step: an effect, an await, or a split or while.
    pub fn is_effect_step(&self) -> bool {
        matches!(
            self,
            Self::Effect(_) | Self::Await(_) | Self::Control(Control::Split(_) | Control::While(_))
        )
    }

    /// Whether this step keeps a checkpoint: every one except a `wf/log` or `fail` without
    /// a breakpoint.
    pub fn keeps_checkpoint(&self) -> bool {
        match self {
            Self::Effect(Effect::Log(l)) => l.breakpoint == Some(true),
            Self::Effect(Effect::Fail(e)) => e.breakpoint == Some(true),
            other => other.is_effect_step(),
        }
    }

    /// The step's `:id` option, when it has one.
    pub fn explicit_id(&self) -> Option<&str> {
        self.step_meta().0
    }

    /// The step's `:name` option, when it has one.
    pub fn step_name(&self) -> Option<&str> {
        self.step_meta().1
    }

    /// The step's `:id` option, to set; `None` when this is not a step.
    fn id_mut(&mut self) -> Option<&mut Option<String>> {
        Some(match self {
            Self::Effect(Effect::Agent(s)) => &mut s.id,
            Self::Effect(Effect::EmbedWorkflow(s)) => &mut s.id,
            Self::Effect(Effect::SetState(s)) => &mut s.id,
            Self::Effect(Effect::GetState(s)) => &mut s.id,
            Self::Effect(Effect::Journal(s)) => &mut s.id,
            Self::Effect(Effect::Log(s)) => &mut s.id,
            Self::Effect(Effect::Fail(s)) => &mut s.id,
            Self::Await(Await::Delay(s)) => &mut s.id,
            Self::Await(Await::WaitForSignal(s)) => &mut s.id,
            Self::Await(Await::WaitForInstances(s)) => &mut s.id,
            Self::Control(Control::Split(s)) => &mut s.id,
            Self::Control(Control::While(s)) => &mut s.id,
            _ => return None,
        })
    }

    fn step_meta(&self) -> (Option<&str>, Option<&str>) {
        fn pair<'a>(
            id: &'a Option<String>,
            name: &'a Option<String>,
        ) -> (Option<&'a str>, Option<&'a str>) {
            (id.as_deref(), name.as_deref())
        }
        match self {
            Self::Effect(Effect::Agent(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::EmbedWorkflow(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::SetState(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::GetState(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::Journal(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::Log(s)) => pair(&s.id, &s.name),
            Self::Effect(Effect::Fail(s)) => pair(&s.id, &s.name),
            Self::Await(Await::Delay(s)) => pair(&s.id, &s.name),
            Self::Await(Await::WaitForSignal(s)) => pair(&s.id, &s.name),
            Self::Await(Await::WaitForInstances(s)) => pair(&s.id, &s.name),
            Self::Control(Control::Split(s)) => pair(&s.id, &s.name),
            Self::Control(Control::While(s)) => pair(&s.id, &s.name),
            _ => (None, None),
        }
    }
}

thread_local! {
    /// The `defn-` helpers of the expansion under way, whose calls it inlines.
    static HELPERS: RefCell<Vec<LispHelper>> = const { RefCell::new(Vec::new()) };
    /// The number of the next name an expansion makes.
    static FRESH: Cell<usize> = const { Cell::new(0) };
}

/// A name no source can bind (it starts with `__`), new in this expansion.
fn fresh(prefix: &str) -> String {
    let n = FRESH.with(|next| {
        let n = next.get();
        next.set(n + 1);
        n
    });
    format!("{prefix}_{n}")
}

/// Expand a surface expression into the kernel, with no `defn-` helpers: a
/// call of one fails, naming it.
pub fn expand(e: &Spanned<Expr>) -> Spanned<KExpr> {
    expand_with_helpers(e, &[])
}

/// Expand a surface expression into the kernel, inlining each call of one of
/// `helpers` (a workflow's `defn-`s).
pub fn expand_with_helpers(e: &Spanned<Expr>, helpers: &[LispHelper]) -> Spanned<KExpr> {
    let kept = HELPERS.with(|h| std::mem::replace(&mut *h.borrow_mut(), helpers.to_vec()));
    let counted = FRESH.with(|next| next.replace(0));
    let out = ex(e);
    HELPERS.with(|h| *h.borrow_mut() = kept);
    FRESH.with(|next| next.set(counted));
    out
}

fn ex(e: &Spanned<Expr>) -> Spanned<KExpr> {
    Spanned::new(expand_node(&e.node, e.span), e.span)
}

fn exb(e: &Spanned<Expr>) -> Box<Spanned<KExpr>> {
    Box::new(ex(e))
}

/// Parameters as names, with a `let` around `body` that destructures each one
/// that is a pattern from a name made for it.
fn expand_params(
    params: &[LetPattern],
    body: Spanned<KExpr>,
) -> (Vec<Spanned<String>>, Spanned<KExpr>) {
    let mut names = Vec::with_capacity(params.len());
    let mut bindings = Vec::new();
    for p in params {
        match p {
            LetPattern::Wildcard(span) => names.push(Spanned::new("_".to_string(), *span)),
            LetPattern::Ident(name) => names.push(name.clone()),
            LetPattern::Keys { .. } | LetPattern::Vector { .. } => {
                let name = fresh("__arg");
                let span = p.span();
                names.push(Spanned::new(name.clone(), span));
                bindings.push(LetBinding {
                    pattern: expand_pattern(p),
                    value: Spanned::new(KExpr::Ref(name), span),
                });
            }
        }
    }
    if bindings.is_empty() {
        return (names, body);
    }
    let span = body.span;
    let body = Spanned::new(
        KExpr::Let {
            bindings,
            body: Box::new(body),
        },
        span,
    );
    (names, body)
}

/// A call of a `defn-` helper, as its body with the arguments bound to its
/// parameters. The arguments are bound first to names of their own, so the
/// body's names cannot capture a name an argument reads.
fn inline_helper(name: &str, args: &[Spanned<Expr>], span: Span) -> Spanned<KExpr> {
    let Some(helper) = HELPERS.with(|h| h.borrow().iter().find(|h| h.name.node == name).cloned())
    else {
        // A helper this expansion was not given: the call has no meaning here.
        return Spanned::new(
            KExpr::Pure {
                op: PureOp::Fail,
                args: vec![Spanned::new(
                    KExpr::Lit(Lit::Str(format!(
                        "`{name}` is a `defn-` helper, and this expansion was not given it"
                    ))),
                    span,
                )],
            },
            span,
        );
    };
    let mut arg_bindings = Vec::with_capacity(args.len());
    let mut param_bindings = Vec::with_capacity(args.len());
    for (param, arg) in helper.params.iter().zip(args) {
        let value = ex(arg);
        if let LetPattern::Wildcard(at) = param {
            arg_bindings.push(LetBinding {
                pattern: LetPattern::Wildcard(*at),
                value,
            });
            continue;
        }
        let bound = fresh("__harg");
        arg_bindings.push(LetBinding {
            pattern: LetPattern::Ident(Spanned::new(bound.clone(), param.span())),
            value,
        });
        param_bindings.push(LetBinding {
            pattern: expand_pattern(param),
            value: Spanned::new(KExpr::Ref(bound), arg.span),
        });
    }
    let mut body = ex(&helper.body);
    for bindings in [param_bindings, arg_bindings] {
        if !bindings.is_empty() {
            body = Spanned::new(
                KExpr::Let {
                    bindings,
                    body: Box::new(body),
                },
                span,
            );
        }
    }
    body
}

/// `(if-let [pattern value] then else)`: the value bound once, and the
/// pattern bound to it where it is truthy.
fn expand_if_let(
    binding: &LetBinding,
    then_branch: &Spanned<Expr>,
    else_branch: Option<&Spanned<Expr>>,
    span: Span,
) -> KExpr {
    let value = ex(&binding.value);
    let tmp = fresh("__if_let");
    let at = binding.pattern.span();
    let tmp_ref = Spanned::new(KExpr::Ref(tmp.clone()), at);
    let then_k = ex(then_branch);
    let then_bound = if matches!(binding.pattern, LetPattern::Wildcard(_)) {
        then_k
    } else {
        Spanned::new(
            KExpr::Let {
                bindings: vec![LetBinding {
                    pattern: expand_pattern(&binding.pattern),
                    value: tmp_ref.clone(),
                }],
                body: Box::new(then_k),
            },
            then_branch.span,
        )
    };
    let else_k = else_branch.map(ex);
    KExpr::Let {
        bindings: vec![LetBinding {
            pattern: LetPattern::Ident(Spanned::new(tmp, at)),
            value,
        }],
        body: Box::new(Spanned::new(if_node(tmp_ref, then_bound, else_k), span)),
    }
}

/// `(and ...)` and `(or ...)` as nested `if`s, each value that is no literal
/// or name bound once.
fn expand_and_or(args: &[Spanned<Expr>], is_and: bool, span: Span) -> KExpr {
    let Some((last, init)) = args.split_last() else {
        return if is_and {
            KExpr::Lit(Lit::Bool(true))
        } else {
            KExpr::Lit(Lit::Nil)
        };
    };
    let prefix = if is_and { "__and" } else { "__or" };
    let mut acc = ex(last);
    for (idx, arg) in init.iter().enumerate().rev() {
        let value = ex(arg);
        let node_span = if idx == 0 { span } else { arg.span };
        if matches!(value.node, KExpr::Lit(_) | KExpr::Ref(_)) {
            let (then_branch, else_branch) = if is_and {
                (acc, value.clone())
            } else {
                (value.clone(), acc)
            };
            acc = Spanned::new(if_node(value, then_branch, Some(else_branch)), node_span);
            continue;
        }
        let tmp = fresh(prefix);
        let at = value.span;
        let tmp_ref = Spanned::new(KExpr::Ref(tmp.clone()), at);
        let (then_branch, else_branch) = if is_and {
            (acc, tmp_ref.clone())
        } else {
            (tmp_ref.clone(), acc)
        };
        let branch = Spanned::new(if_node(tmp_ref, then_branch, Some(else_branch)), at);
        acc = Spanned::new(
            KExpr::Let {
                bindings: vec![LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(tmp, at)),
                    value,
                }],
                body: Box::new(branch),
            },
            node_span,
        );
    }
    acc.node
}

fn not(cond: &Spanned<Expr>) -> Spanned<KExpr> {
    Spanned::new(
        KExpr::Pure {
            op: PureOp::Not,
            args: vec![ex(cond)],
        },
        cond.span,
    )
}

fn ex_opt(e: &Option<Box<Spanned<Expr>>>) -> Option<Box<Spanned<KExpr>>> {
    e.as_deref().map(exb)
}

fn ex_map<K: Ord + Clone>(
    m: &std::collections::BTreeMap<K, Spanned<Expr>>,
) -> std::collections::BTreeMap<K, Spanned<KExpr>> {
    m.iter().map(|(k, v)| (k.clone(), ex(v))).collect()
}

fn lit_of_case(lit: &CaseLiteral) -> Lit {
    match lit {
        CaseLiteral::Nil => Lit::Nil,
        CaseLiteral::Bool(b) => Lit::Bool(*b),
        CaseLiteral::Int(n) => Lit::Int(*n),
        CaseLiteral::BigInt(n) => Lit::BigInt(n.clone()),
        CaseLiteral::Float(f) => Lit::Float(*f),
        CaseLiteral::Str(s) => Lit::Str(s.clone()),
        CaseLiteral::Keyword(k) => Lit::Keyword(k.clone()),
    }
}

fn if_node(
    cond: Spanned<KExpr>,
    then_branch: Spanned<KExpr>,
    else_branch: Option<Spanned<KExpr>>,
) -> KExpr {
    KExpr::If {
        cond: Box::new(cond),
        then_branch: Box::new(then_branch),
        else_branch: else_branch.map(Box::new),
    }
}

/// `(cond t1 a1 t2 a2 ... d)` as `(if t1 a1 (if t2 a2 ... d))`. Every `if` it expands to
/// carries the form's span, so what the compiler makes of them maps back onto the form.
fn expand_cond(
    arms: &[(Spanned<Expr>, Spanned<Expr>)],
    else_branch: Option<Spanned<KExpr>>,
    span: Span,
) -> KExpr {
    let mut acc = else_branch;
    for (test, arm) in arms.iter().rev() {
        let node = if_node(ex(test), ex(arm), acc);
        acc = Some(Spanned::new(node, span));
    }
    acc.map(|a| a.node).unwrap_or(KExpr::Lit(Lit::Nil))
}

/// The name a `case` binds its value to while its arms test it.
const CASE_VALUE: &str = "__case";

/// `(case x l1 a1 l2 a2 d)` as `(let [v x] (if (= v l1) a1 (if (= v l2) a2 d)))`. A pure
/// value is tested directly (evaluating it again gives the same result); an effectful one is
/// bound once.
fn expand_case(
    scrutinee: &Spanned<Expr>,
    arms: &[(Spanned<CaseLiteral>, Spanned<Expr>)],
    else_branch: &Option<Box<Spanned<Expr>>>,
    span: Span,
) -> KExpr {
    let value = ex(scrutinee);
    let bound = value.node.is_effectful();
    let tested = if bound {
        Spanned::new(KExpr::Ref(CASE_VALUE.to_string()), value.span)
    } else {
        value.clone()
    };
    // With no default, nothing matching is an error.
    let mut acc = Some(ex_opt(else_branch).map(|b| *b).unwrap_or_else(|| {
        Spanned::new(
            KExpr::Pure {
                op: PureOp::NoMatchingClause,
                args: vec![tested.clone()],
            },
            span,
        )
    }));
    for (lit, arm) in arms.iter().rev() {
        let test = Spanned::new(
            KExpr::Pure {
                op: PureOp::Eq,
                args: vec![
                    tested.clone(),
                    Spanned::new(KExpr::Lit(lit_of_case(&lit.node)), lit.span),
                ],
            },
            lit.span,
        );
        acc = Some(Spanned::new(if_node(test, ex(arm), acc), span));
    }
    let chain = acc.expect("a case always ends in its default");
    if !bound {
        return chain.node;
    }
    KExpr::Let {
        bindings: vec![LetBinding {
            pattern: LetPattern::Ident(Spanned::new(CASE_VALUE.to_string(), value.span)),
            value,
        }],
        body: Box::new(chain),
    }
}

/// `(do a b c)` as `(let [_ a _ b] c)`.
fn expand_do(exprs: &[Spanned<Expr>]) -> KExpr {
    match exprs.split_last() {
        None => KExpr::Lit(Lit::Nil),
        Some((last, [])) => ex(last).node,
        Some((last, leading)) => KExpr::Let {
            bindings: leading
                .iter()
                .map(|e| LetBinding {
                    pattern: LetPattern::Wildcard(e.span),
                    value: ex(e),
                })
                .collect(),
            body: exb(last),
        },
    }
}

/// Expand a surface expression that carries no span of its own.
pub fn expand_expr(e: &Expr) -> KExpr {
    expand_node(e, Span::default())
}

fn expand_node(e: &Expr, span: Span) -> KExpr {
    match e {
        Expr::PureCall {
            op: PureOp::Fail,
            args,
        } if args.len() == 1 => expand_fail(&args[0], span),
        Expr::Nil => KExpr::Lit(Lit::Nil),
        Expr::Bool(b) => KExpr::Lit(Lit::Bool(*b)),
        Expr::Int(n) => KExpr::Lit(Lit::Int(*n)),
        Expr::BigInt(s) => KExpr::Lit(Lit::BigInt(s.clone())),
        Expr::Float(f) => KExpr::Lit(Lit::Float(*f)),
        Expr::Str(s) => KExpr::Lit(Lit::Str(s.clone())),
        Expr::Keyword(k) => KExpr::Lit(Lit::Keyword(k.clone())),
        Expr::Var(name) => KExpr::Ref(name.clone()),
        Expr::Vector(items) => KExpr::Vector(items.iter().map(ex).collect()),
        Expr::Set(items) => KExpr::Set(items.iter().map(ex).collect()),
        Expr::Map(entries) => KExpr::Map(entries.iter().map(|(k, v)| (k.clone(), ex(v))).collect()),
        Expr::KeywordLookup {
            key,
            target,
            default,
        } => {
            let mut args = vec![
                ex(target),
                Spanned::new(KExpr::Lit(Lit::Keyword(key.clone())), span),
            ];
            if let Some(d) = default {
                args.push(ex(d));
            }
            KExpr::Pure {
                op: PureOp::Get,
                args,
            }
        }
        Expr::PureCall { op, args } => KExpr::Pure {
            op: *op,
            args: args.iter().map(ex).collect(),
        },
        Expr::HelperCall { name, args } => KExpr::Helper {
            name: name.clone(),
            args: args.iter().map(ex).collect(),
            inlined: Box::new(inline_helper(name, args, span)),
        },
        Expr::Coll {
            op,
            params,
            body,
            collection,
            init,
        } => {
            let (params, body) = expand_params(params, ex(body));
            KExpr::Coll {
                op: op.clone(),
                f: Lambda {
                    params,
                    body: Box::new(body),
                },
                collection: exb(collection),
                init: init.as_deref().map(exb),
            }
        }
        Expr::Let { bindings, body } => futures_let(
            bindings.iter().map(expand_binding).collect(),
            ex(body),
            span,
        ),
        Expr::Do(exprs) => expand_do(exprs),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => KExpr::If {
            cond: exb(cond),
            then_branch: exb(then_branch),
            else_branch: ex_opt(else_branch),
        },
        Expr::When { cond, body } => KExpr::If {
            cond: exb(cond),
            then_branch: exb(body),
            else_branch: None,
        },
        Expr::WhenNot { cond, body } => KExpr::If {
            cond: Box::new(not(cond)),
            then_branch: exb(body),
            else_branch: None,
        },
        Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => KExpr::If {
            cond: Box::new(not(cond)),
            then_branch: exb(then_branch),
            else_branch: ex_opt(else_branch),
        },
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => expand_if_let(binding, then_branch, else_branch.as_deref(), span),
        Expr::WhenLet { binding, body } => expand_if_let(binding, body, None, span),
        Expr::And(items) => expand_and_or(items, true, span),
        Expr::Or(items) => expand_and_or(items, false, span),
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => expand_case(scrutinee, arms, else_branch, span),
        Expr::Cond { arms, else_branch } => {
            expand_cond(arms, ex_opt(else_branch).map(|b| *b), span)
        }
        Expr::Parallel { branches } => KExpr::Control(Control::Parallel(
            branches
                .iter()
                .map(|b| ParallelBinding {
                    name: b.name.clone(),
                    value: ex(&b.value),
                    form_span: b.form_span,
                    id: b.id.clone(),
                    step_name: b.step_name.clone(),
                    timeout_ms: ex_opt(&b.timeout_ms),
                })
                .collect(),
        )),
        Expr::Try {
            body,
            error_pattern,
            catch_arms,
            else_branch,
        } => {
            // The surface keeps the handler's `cond` as catch arms; the kernel has the
            // `cond` itself: no arm matching gives `nil`.
            let handler = Spanned::new(
                expand_cond(catch_arms, ex_opt(else_branch).map(|b| *b), span),
                span,
            );
            let (mut names, handler) = expand_params(std::slice::from_ref(error_pattern), handler);
            KExpr::Control(Control::Try {
                body: exb(body),
                error_var: names.remove(0),
                handler: Box::new(handler),
            })
        }
        Expr::Loop(l) if !l.is_effectful() => KExpr::Loop {
            bindings: l.bindings.iter().map(expand_binding).collect(),
            body: exb(&l.body),
        },
        Expr::Loop(l) => KExpr::Control(Control::While(expand_loop(l, span))),
        Expr::Recur(args) => KExpr::Recur(args.iter().map(ex).collect()),
        Expr::Split(s) => {
            let mut params = Vec::with_capacity(2);
            params.extend(s.index_pattern.clone());
            params.push(s.item_pattern.clone());
            let (mut names, body) = expand_params(&params, ex(&s.body));
            let index_var = s.index_pattern.as_ref().map(|_| names.remove(0));
            let item_var = names.remove(0);
            KExpr::Control(Control::Split(SplitExpr {
                id: s.id.clone(),
                name: s.name.clone(),
                syntax: s.syntax,
                item_var,
                index_var,
                collection: exb(&s.collection),
                parallelism: s.parallelism,
                input_schema: BTreeMap::new(),
                output_schema: BTreeMap::new(),
                max_retries: None,
                retry_delay_ms: None,
                timeout_ms: ex_opt(&s.timeout_ms),
                durable: None,
                breakpoint: None,
                body: Box::new(body),
            }))
        }
        Expr::Call(call) => expand_call(call, span),
        // A function is an argument or an option of a call, and is read with the call.
        Expr::Fn { .. } => invalid_step(
            "a function can only be an argument or an option of a call".to_string(),
            span,
        ),
    }
}

/// The code of the error step a call Runtara cannot make a step of becomes.
pub const INVALID_STEP_CODE: &str = "INVALID_STEP";

/// The calls in `e` that Runtara could not make a step of, each as the refusal
/// it was read with (its code, why, how to fix it) and where: what a workflow's
/// check reports before the workflow is compiled.
pub fn invalid_steps(e: &Spanned<KExpr>, out: &mut Vec<Diagnostic>) {
    let mut each = |items: &mut dyn Iterator<Item = &Spanned<KExpr>>| {
        for item in items {
            invalid_steps(item, out);
        }
    };
    match &e.node {
        KExpr::Effect(Effect::Fail(err)) if err.code == INVALID_STEP_CODE => {
            if let KExpr::Lit(Lit::Str(why)) = &err.message.node {
                let text = |key: &str| match err.context.get(key).map(|v| &v.node) {
                    Some(KExpr::Lit(Lit::Str(text))) => Some(text.clone()),
                    _ => None,
                };
                let code = text("code").unwrap_or_else(|| "L021".to_string());
                let mut found = Diagnostic::error(code, why.clone(), e.span);
                if let Some(hint) = text("hint") {
                    found = found.with_hint(hint);
                }
                out.push(found);
            }
        }
        KExpr::Effect(Effect::Fail(err)) => each(&mut err.context.values()),
        KExpr::Effect(Effect::Agent(a)) => each(&mut a.input.values()),
        KExpr::Effect(Effect::EmbedWorkflow(w)) => each(&mut w.input.values()),
        KExpr::Effect(Effect::SetState(s)) => each(&mut s.values.values()),
        KExpr::Effect(Effect::Log(l)) => each(&mut l.context.values()),
        KExpr::Await(Await::WaitForSignal(w)) => {
            if let Some(on_wait) = &w.on_wait {
                invalid_steps(&on_wait.body, out);
            }
        }
        KExpr::Vector(items) | KExpr::Set(items) => each(&mut items.iter()),
        KExpr::Map(entries) => each(&mut entries.iter().map(|(_, value)| value)),
        KExpr::Let { bindings, body } => {
            each(&mut bindings.iter().map(|b| &b.value));
            invalid_steps(body, out);
        }
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            invalid_steps(cond, out);
            invalid_steps(then_branch, out);
            if let Some(else_branch) = else_branch {
                invalid_steps(else_branch, out);
            }
        }
        KExpr::Pure { args, .. } => each(&mut args.iter()),
        KExpr::Control(Control::Parallel(branches)) => each(&mut branches.iter().map(|b| &b.value)),
        KExpr::Control(Control::Try { body, handler, .. }) => {
            invalid_steps(body, out);
            invalid_steps(handler, out);
        }
        KExpr::Control(Control::Split(s)) => {
            invalid_steps(&s.collection, out);
            invalid_steps(&s.body, out);
        }
        KExpr::Control(Control::While(w)) => {
            invalid_steps(&w.condition, out);
            invalid_steps(&w.body, out);
        }
        _ => {}
    }
}

/// A step that fails where it stands: what a call Runtara cannot make a step of becomes,
/// so that a tree is always a tree. A workflow's check reads its calls with
/// [`super::read::read_step`] and reports the same refusal before it is compiled.
fn invalid_step(message: String, span: Span) -> KExpr {
    KExpr::Effect(Effect::Fail(ErrorExpr {
        id: None,
        name: None,
        category: crate::ErrorCategory::Permanent,
        code: INVALID_STEP_CODE.to_string(),
        message: Box::new(Spanned::new(KExpr::Lit(Lit::Str(message)), span)),
        severity: None,
        context: BTreeMap::new(),
        breakpoint: None,
    }))
}

/// The step a refused call becomes, keeping the refusal's code and hint (the
/// options a call accepts, say) for the check that reports it.
fn refused_step(refusal: Diagnostic, span: Span) -> KExpr {
    let mut step = invalid_step(refusal.message, span);
    if let KExpr::Effect(Effect::Fail(err)) = &mut step {
        let text = |value: String| Spanned::new(KExpr::Lit(Lit::Str(value)), span);
        err.context.insert("code".to_string(), text(refusal.code));
        if let Some(hint) = refusal.hint {
            err.context.insert("hint".to_string(), text(hint));
        }
    }
    step
}

/// `(fail {...})`: the error step it is.
fn expand_fail(argument: &Spanned<Expr>, span: Span) -> KExpr {
    match read_fail(argument, span) {
        Ok(err) => {
            let err = &err;
            KExpr::Effect(Effect::Fail(ErrorExpr {
                id: err.id.clone(),
                name: err.name.clone(),
                category: err.category,
                code: err.code.clone(),
                message: exb(&err.message),
                severity: err.severity,
                context: ex_map(&err.context),
                breakpoint: err.breakpoint,
            }))
        }
        Err(refusal) => refused_step(refusal, span),
    }
}

/// A call, as the step Runtara makes of it.
fn expand_call(call: &EffectCallExpr, span: Span) -> KExpr {
    let step = match read_step(call, span) {
        Ok(step) => step,
        Err(refusal) => return refused_step(refusal, span),
    };
    match &step {
        // A call is never the error step: that is `fail`, which is read apart.
        StepNode::Effect(StepEffect::Fail(_)) => {
            invalid_step("a call cannot be an error step".to_string(), span)
        }
        StepNode::Effect(StepEffect::Agent(a)) => KExpr::Effect(Effect::Agent(expand_agent(a))),
        StepNode::Effect(StepEffect::EmbedWorkflow(w)) => {
            KExpr::Effect(Effect::EmbedWorkflow(EmbedWorkflowExpr {
                id: w.id.clone(),
                name: w.name.clone(),
                child_workflow_id: w.child_workflow_id.clone(),
                child_version: w.child_version,
                invoke_alias: w.invoke_alias.clone(),
                input: ex_map(&w.input),
                max_retries: w.max_retries,
                retry_delay_ms: w.retry_delay_ms,
                timeout_ms: ex_opt(&w.timeout_ms),
                durable: w.durable,
                breakpoint: w.breakpoint,
            }))
        }
        StepNode::Await(StepAwait::Delay(d)) => KExpr::Await(Await::Delay(DelayExpr {
            id: d.id.clone(),
            name: d.name.clone(),
            duration_ms: exb(&d.duration_ms),
            breakpoint: d.breakpoint,
        })),
        StepNode::Effect(StepEffect::Journal(j)) => KExpr::Effect(Effect::Journal(JournalExpr {
            kind: j.kind,
            id: j.id.clone(),
            name: j.name.clone(),
            bound: ex_opt(&j.bound),
            breakpoint: j.breakpoint,
        })),
        StepNode::Await(StepAwait::WaitForSignal(w)) => {
            let wait = KExpr::Await(Await::WaitForSignal(WaitForSignalExpr {
                id: w.id.clone(),
                name: w.name.clone(),
                timeout_ms: ex_opt(&w.timeout_ms),
                message: ex_opt(&w.message),
                assignee: ex_opt(&w.assignee),
                response_schema: w.response_schema.clone(),
                action: w.action.as_ref().map(expand_action),
                on_wait: w.on_wait.as_ref().map(|o| OnWaitClause {
                    signal_var: o.signal_var.clone(),
                    body: exb(&o.body),
                }),
                on_timeout: None,
                include_meta: w.include_meta,
                breakpoint: w.breakpoint,
            }));
            match &w.on_timeout {
                Some(value) => on_timeout_try(wait, ex(value), span),
                None => wait,
            }
        }
        StepNode::Await(StepAwait::WaitForInstances(w)) => {
            KExpr::Await(Await::WaitForInstances(WaitForInstancesExpr {
                id: w.id.clone(),
                name: w.name.clone(),
                instance_ids: exb(&w.instance_ids),
                mode: w.mode,
                deadline_ms: ex_opt(&w.deadline_ms),
                breakpoint: w.breakpoint,
            }))
        }
        StepNode::Effect(StepEffect::SetState(s)) => {
            KExpr::Effect(Effect::SetState(SetStateExpr {
                id: s.id.clone(),
                name: s.name.clone(),
                values: ex_map(&s.values),
                breakpoint: s.breakpoint,
            }))
        }
        StepNode::Effect(StepEffect::GetState(g)) => KExpr::Effect(Effect::GetState(g.clone())),
        StepNode::Effect(StepEffect::Log(l)) => KExpr::Effect(Effect::Log(LogExpr {
            id: l.id.clone(),
            name: l.name.clone(),
            level: l.level,
            message: exb(&l.message),
            context: ex_map(&l.context),
            breakpoint: l.breakpoint,
        })),
    }
}

/// The names a loop's while uses for the previous iteration's value and the iteration index.
const LOOP_PREV: &str = "__loop_prev";
const LOOP_INDEX: &str = "__loop_idx";
/// The key of the value a `recur` leaves: the next iteration's bindings, in order.
const LOOP_RECUR: &str = "__runtara_recur";

/// `(loop [b1 i1 ... bn in] body)` as the kernel's while.
///
/// The while runs its body while it is the first iteration or the last one ended in `recur`.
/// On the first iteration each binding is its initial value, evaluated there (an enclosing
/// binding it reads reaches the body as any loop body's does); after that, the value the
/// `recur` left. A tail `(recur a1 ... an)` leaves `{:__runtara_recur [a1 ... an]}`; any other
/// tail value is the loop's value. The iteration count is not bounded: a loop
/// ends by its own condition, the execution timeout or the run's lifetime.
fn expand_loop(l: &runtara_lisp::ast::LoopExpr, span: Span) -> WhileExpr<KExpr> {
    let at = |node: KExpr| Spanned::new(node, span);
    let reference = |name: &str| at(KExpr::Ref(name.to_string()));
    let first = at(KExpr::Pure {
        op: PureOp::Eq,
        args: vec![reference(LOOP_INDEX), at(KExpr::Lit(Lit::Int(0)))],
    });
    let carried = at(KExpr::Pure {
        op: PureOp::Get,
        args: vec![
            reference(LOOP_PREV),
            at(KExpr::Lit(Lit::Keyword(LOOP_RECUR.to_string()))),
        ],
    });
    let bindings = l
        .bindings
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let next = at(KExpr::Pure {
                op: PureOp::Nth,
                args: vec![carried.clone(), at(KExpr::Lit(Lit::Int(i as i64)))],
            });
            LetBinding {
                pattern: expand_pattern(&b.pattern),
                value: Spanned::new(
                    if_node(first.clone(), ex(&b.value), Some(next)),
                    b.value.span,
                ),
            }
        })
        .collect();
    let body = rewrite_loop_tails(ex(&l.body));
    let condition = at(if_node(
        first.clone(),
        at(KExpr::Lit(Lit::Bool(true))),
        Some(at(KExpr::Pure {
            op: PureOp::Contains,
            args: vec![
                reference(LOOP_PREV),
                at(KExpr::Lit(Lit::Keyword(LOOP_RECUR.to_string()))),
            ],
        })),
    ));
    WhileExpr {
        id: l.id.clone(),
        name: l.name.clone(),
        prev_var: Spanned::new(LOOP_PREV.to_string(), span),
        index_var: Some(Spanned::new(LOOP_INDEX.to_string(), span)),
        condition: Box::new(condition),
        max_iterations: Some(std::num::NonZeroU32::MAX),
        timeout_ms: ex_opt(&l.timeout_ms),
        durable: None,
        breakpoint: None,
        body: Box::new(Spanned::new(
            KExpr::Let {
                bindings,
                body: Box::new(body),
            },
            l.body.span,
        )),
    }
}

/// Replace each tail `recur` of a loop body with the value that starts the next iteration.
/// A nested loop's `recur`s are its own, already rewritten when it expanded.
fn rewrite_loop_tails(e: Spanned<KExpr>) -> Spanned<KExpr> {
    let span = e.span;
    let node = match e.node {
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => KExpr::If {
            cond,
            then_branch: Box::new(rewrite_loop_tails(*then_branch)),
            else_branch: else_branch.map(|b| Box::new(rewrite_loop_tails(*b))),
        },
        KExpr::Let { bindings, body } => KExpr::Let {
            bindings,
            body: Box::new(rewrite_loop_tails(*body)),
        },
        KExpr::Recur(args) => {
            // An effectful argument (a step) runs first, bound to a name, so the value that
            // starts the next iteration is computed from values only.
            let mut bindings = Vec::new();
            let args: Vec<Spanned<KExpr>> = args
                .into_iter()
                .enumerate()
                .map(|(i, a)| {
                    if !a.node.is_effectful() {
                        return a;
                    }
                    let name = format!("__recur_{i}");
                    let at = a.span;
                    bindings.push(LetBinding {
                        pattern: LetPattern::Ident(Spanned::new(name.clone(), at)),
                        value: a,
                    });
                    Spanned::new(KExpr::Ref(name.clone()), at)
                })
                .collect();
            let next = KExpr::Map(vec![(
                Spanned::new(MapKey::Keyword(LOOP_RECUR.to_string()), span),
                Spanned::new(KExpr::Vector(args), span),
            )]);
            if bindings.is_empty() {
                next
            } else {
                KExpr::Let {
                    bindings,
                    body: Box::new(Spanned::new(next, span)),
                }
            }
        }
        other => other,
    };
    Spanned::new(node, span)
}

/// Expand a `let` binding: its value, and the defaults in its pattern.
pub fn expand_binding(b: &LetBinding) -> LetBinding<KExpr> {
    LetBinding {
        pattern: expand_pattern(&b.pattern),
        value: ex(&b.value),
    }
}

/// Expand the default expressions in a `let` pattern.
pub fn expand_pattern(p: &LetPattern) -> LetPattern<KExpr> {
    match p {
        LetPattern::Wildcard(span) => LetPattern::Wildcard(*span),
        LetPattern::Ident(s) => LetPattern::Ident(s.clone()),
        LetPattern::Keys {
            keys,
            defaults,
            as_name,
            span,
        } => LetPattern::Keys {
            keys: keys.clone(),
            defaults: ex_map(defaults),
            as_name: as_name.clone(),
            span: *span,
        },
        LetPattern::Vector {
            items,
            rest,
            as_name,
            span,
        } => LetPattern::Vector {
            items: items.iter().map(expand_pattern).collect(),
            rest: rest.as_deref().map(|r| Box::new(expand_pattern(r))),
            as_name: as_name.clone(),
            span: *span,
        },
    }
}

fn expand_agent(a: &AgentExpr) -> AgentExpr<KExpr> {
    AgentExpr {
        id: a.id.clone(),
        name: a.name.clone(),
        agent_id: a.agent_id.clone(),
        capability_id: a.capability_id.clone(),
        invoke_alias: a.invoke_alias.clone(),
        connection: ex_opt(&a.connection),
        input: ex_map(&a.input),
        max_retries: a.max_retries,
        retry_delay_ms: a.retry_delay_ms,
        timeout_ms: ex_opt(&a.timeout_ms),
        durable: a.durable,
        breakpoint: a.breakpoint,
    }
}

fn expand_action(a: &LispWaitForSignalAction) -> LispWaitForSignalAction<KExpr> {
    LispWaitForSignalAction {
        key: a.key.clone(),
        correlation: ex_map(&a.correlation),
        context: ex_map(&a.context),
        context_order: ex_opt(&a.context_order),
    }
}

/// The kernel expression as source text: what a step shows when a value it records is an
/// expression rather than a literal (a `wf/log` message, for one). Sugar prints expanded.
pub fn render(e: &KExpr) -> String {
    fn all(items: &[Spanned<KExpr>]) -> String {
        items
            .iter()
            .map(|i| render(&i.node))
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn lit(l: &Lit) -> String {
        match l {
            Lit::Nil => "nil".into(),
            Lit::Bool(b) => b.to_string(),
            Lit::Int(n) => n.to_string(),
            Lit::BigInt(s) => s.clone(),
            Lit::Float(f) => format!("{f:?}"),
            Lit::Str(s) => Value::String(s.clone()).to_string(),
            Lit::Keyword(k) => format!(":{k}"),
        }
    }
    fn pattern(p: &LetPattern<KExpr>) -> String {
        match p {
            LetPattern::Wildcard(_) => "_".into(),
            LetPattern::Ident(s) => s.node.clone(),
            LetPattern::Keys { keys, as_name, .. } => {
                let as_part = as_name
                    .as_ref()
                    .map(|a| format!(" :as {}", a.node))
                    .unwrap_or_default();
                format!(
                    "{{:keys [{}]{as_part}}}",
                    keys.iter()
                        .map(|k| k.node.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            }
            LetPattern::Vector {
                items,
                rest,
                as_name,
                ..
            } => {
                let mut parts: Vec<String> = items.iter().map(pattern).collect();
                if let Some(r) = rest {
                    parts.push(format!("& {}", pattern(r)));
                }
                if let Some(a) = as_name {
                    parts.push(format!(":as {}", a.node));
                }
                format!("[{}]", parts.join(" "))
            }
        }
    }
    match e {
        KExpr::Lit(l) => lit(l),
        KExpr::Ref(name) => name.clone(),
        KExpr::Vector(items) => format!("[{}]", all(items)),
        KExpr::Set(items) => format!("#{{{}}}", all(items)),
        KExpr::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(k, v)| {
                    let key = match &k.node {
                        MapKey::Keyword(k) => format!(":{k}"),
                        MapKey::Str(s) => Value::String(s.clone()).to_string(),
                    };
                    format!("{key} {}", render(&v.node))
                })
                .collect::<Vec<_>>()
                .join(" ")
        ),
        KExpr::Let { bindings, body } => format!(
            "(let [{}] {})",
            bindings
                .iter()
                .map(|b| format!("{} {}", pattern(&b.pattern), render(&b.value.node)))
                .collect::<Vec<_>>()
                .join(" "),
            render(&body.node)
        ),
        KExpr::Loop { bindings, body } => format!(
            "(loop [{}] {})",
            bindings
                .iter()
                .map(|b| format!("{} {}", pattern(&b.pattern), render(&b.value.node)))
                .collect::<Vec<_>>()
                .join(" "),
            render(&body.node)
        ),
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => match else_branch {
            Some(el) => format!(
                "(if {} {} {})",
                render(&cond.node),
                render(&then_branch.node),
                render(&el.node)
            ),
            None => format!("(if {} {})", render(&cond.node), render(&then_branch.node)),
        },
        KExpr::Pure {
            op: PureOp::Get,
            args,
        } if matches!(
            args.get(1).map(|a| &a.node),
            Some(KExpr::Lit(Lit::Keyword(_)))
        ) =>
        {
            let mut parts = vec![render(&args[1].node), render(&args[0].node)];
            parts.extend(args[2..].iter().map(|a| render(&a.node)));
            format!("({})", parts.join(" "))
        }
        KExpr::Pure { op, args } if args.is_empty() => format!("({})", op.as_symbol()),
        KExpr::Pure { op, args } => format!("({} {})", op.as_symbol(), all(args)),
        KExpr::Coll {
            op,
            f,
            collection,
            init,
        } => {
            let name = match op {
                CollOp::Filter => "filter",
                CollOp::GroupBy => "group-by",
                CollOp::Mapv { lazy: true } => "map",
                CollOp::Mapv { lazy: false } => "mapv",
                CollOp::MapIndexed { .. } => "map-indexed",
                CollOp::Mapcat => "mapcat",
                CollOp::Some => "some",
                CollOp::Every => "every?",
                CollOp::SortBy => "sort-by",
                CollOp::Reduce { .. } => "reduce",
            };
            let params = f.params.iter().map(|p| p.node.as_str()).collect::<Vec<_>>();
            let callback = format!("(fn [{}] {})", params.join(" "), render(&f.body.node));
            match init {
                Some(i) => format!(
                    "({name} {callback} {} {})",
                    render(&i.node),
                    render(&collection.node)
                ),
                None => format!("({name} {callback} {})", render(&collection.node)),
            }
        }
        KExpr::Recur(args) => format!("(recur {})", all(args)),
        KExpr::Helper { name, args, .. } if args.is_empty() => format!("({name})"),
        KExpr::Helper { name, args, .. } => format!("({name} {})", all(args)),
        other => format!("({})", kernel_form_name(other).unwrap_or("step")),
    }
}

// ============================================================================
// Futures
// ============================================================================
//
// A group of `(future ...)` bindings parses to one `__futures_<offset>` binding over the
// parallel step, and `@a` to a read of branch `a` of it. The kernel gives the group
// its behaviour:
//
// - Work overlaps. The bindings after the group, up to the first that derefs one of its
//   futures, run alongside the futures: they become one more branch of the parallel step
//   (`__runtara_main`), and their names are bound again from its result after it.
// - A future's failure surfaces at `@`. Each future runs inside a `try` that keeps its
//   error as its value (`{:__runtara_future_error err}`); right before each expression that
//   derefs it, a check re-raises that error (`fail` with `RETHROW_CODE`), so a `try`
//   around the deref catches it, and a future never dereferenced fails nothing. The check
//   stands where a step can: in a `let`, an `if`'s branch, a `try`, a future, a loop or a
//   split body. A deref inside a call's argument is checked before the call; one under a
//   condition there is refused at parse (`future_read_under_a_condition`).

fn kernel_form_name(expr: &KExpr) -> Option<&'static str> {
    Some(match expr {
        KExpr::Control(Control::Parallel(_)) => "future",
        KExpr::Control(Control::Try { .. }) => "try",
        KExpr::Control(Control::Split(_)) => "mapv",
        KExpr::Control(Control::While(_)) => "loop",
        KExpr::Effect(Effect::Agent(_)) => "agent",
        KExpr::Effect(Effect::EmbedWorkflow(_)) => "embed-workflow",
        KExpr::Effect(Effect::Journal(j)) => j.kind.symbol(),
        KExpr::Effect(Effect::SetState(_)) => "wf/set-state",
        KExpr::Effect(Effect::GetState(_)) => "wf/get-state",
        KExpr::Effect(Effect::Log(_)) => "wf/log",
        KExpr::Effect(Effect::Fail(_)) => "fail",
        KExpr::Await(Await::Delay(_)) => "wf/delay",
        KExpr::Await(Await::WaitForSignal(_)) => "wf/wait-for-signal",
        KExpr::Await(Await::WaitForInstances(_)) => "wf/wait-for-instances",
        _ => return None,
    })
}

/// The name of the step that holds a `let`-bound `try`'s value: the binding's, except
/// for the `try` a future runs in or a wait's `:on-timeout` expands to.
pub fn try_value_name<'a>(pattern: &'a LetPattern<KExpr>, error_var: &str) -> Option<&'a str> {
    if error_var == FUTURE_ERROR_VAR || error_var == WAIT_ERROR_VAR {
        None
    } else {
        pattern.step_name()
    }
}

/// The name of the step that holds a parallel branch's value: the branch's, except for a
/// future, whose own step takes it.
pub fn branch_value_name(br: &ParallelBinding<KExpr>) -> Option<&str> {
    match &br.value.node {
        KExpr::Control(Control::Try { error_var, .. }) if error_var.node == FUTURE_ERROR_VAR => {
            None
        }
        _ => Some(br.name.node.as_str()),
    }
}

/// The one step a future runs, when that is all it runs: it runs as a parallel branch of its
/// own, its error kept by a route of its own, so futures that each call one step still run
/// at the same time.
pub fn single_step_future(br: &ParallelBinding<KExpr>) -> Option<&Spanned<KExpr>> {
    match &br.value.node {
        KExpr::Control(Control::Try {
            body, error_var, ..
        }) if error_var.node == FUTURE_ERROR_VAR
            && body.node.is_effect_step()
            && !matches!(body.node, KExpr::Effect(Effect::Fail(_))) =>
        {
            Some(body)
        }
        _ => None,
    }
}

/// The key a failed future's value holds its error under.
pub const FUTURE_ERROR_KEY: &str = "__runtara_future_error";
/// The code a wait fails with when its `:timeout-ms` passes with no answer.
pub const WAIT_TIMEOUT_CODE: &str = "WAIT_TIMEOUT";

/// The local a wait's `:on-timeout` catches its error in.
pub const WAIT_ERROR_VAR: &str = "__wait_error";

/// `wait` with `:on-timeout value`: a `try` whose handler gives `value` for
/// `WAIT_TIMEOUT` and re-raises any other error as it was.
fn on_timeout_try(wait: KExpr, value: Spanned<KExpr>, span: Span) -> KExpr {
    let sp = |e: KExpr| Spanned::new(e, span);
    let error = || sp(KExpr::Ref(WAIT_ERROR_VAR.to_string()));
    let timed_out = sp(KExpr::Pure {
        op: PureOp::Eq,
        args: vec![
            sp(KExpr::Pure {
                op: PureOp::Get,
                args: vec![error(), sp(KExpr::Lit(Lit::Keyword("code".to_string())))],
            }),
            sp(KExpr::Lit(Lit::Str(WAIT_TIMEOUT_CODE.to_string()))),
        ],
    });
    let mut context = std::collections::BTreeMap::new();
    context.insert("error".to_string(), error());
    let rethrow = KExpr::Effect(Effect::Fail(ErrorExpr {
        id: None,
        name: None,
        category: crate::ErrorCategory::Permanent,
        code: RETHROW_CODE.to_string(),
        message: Box::new(sp(KExpr::Lit(Lit::Str(String::new())))),
        severity: None,
        context,
        breakpoint: None,
    }));
    KExpr::Control(Control::Try {
        body: Box::new(sp(wait)),
        error_var: Spanned::new(WAIT_ERROR_VAR.to_string(), span),
        handler: Box::new(sp(KExpr::If {
            cond: Box::new(timed_out),
            then_branch: Box::new(value),
            else_branch: Some(Box::new(sp(rethrow))),
        })),
    })
}

/// The code of a `fail` that re-raises the error map its context's `"error"` holds.
pub const RETHROW_CODE: &str = "__runtara_rethrow";
/// The branch of a futures group that runs the bindings after it.
pub const MAIN_BRANCH: &str = "__runtara_main";
const FUTURE_ERROR_VAR: &str = "__runtara_future_err";

/// The group's name, when `b` binds a futures group.
fn futures_group(b: &LetBinding<KExpr>) -> Option<&str> {
    let name = b.pattern.single_name()?;
    (name.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
        && matches!(b.value.node, KExpr::Control(Control::Parallel(_))))
    .then_some(name)
}

/// The future of group `group` that `e` derefs, if `e` is a deref of one.
fn deref_of<'a>(e: &'a KExpr, group: &str) -> Option<&'a str> {
    let KExpr::Pure {
        op: PureOp::Deref,
        args,
    } = e
    else {
        return None;
    };
    let [read] = args.as_slice() else { return None };
    let KExpr::Pure {
        op: PureOp::Get,
        args,
    } = &read.node
    else {
        return None;
    };
    match args.as_slice() {
        [target, key] => match (&target.node, &key.node) {
            (KExpr::Ref(root), KExpr::Lit(Lit::Keyword(name))) if root == group => {
                Some(name.as_str())
            }
            _ => None,
        },
        _ => None,
    }
}

/// Every future of `group` dereferenced anywhere in `e`.
fn all_derefs(e: &KExpr, group: &str, out: &mut std::collections::BTreeSet<String>) {
    if let Some(name) = deref_of(e, group) {
        out.insert(name.to_string());
    }
    for c in e.children() {
        all_derefs(&c.node, group, out);
    }
}

fn derefs(e: &KExpr, group: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    all_derefs(e, group, &mut out);
    out
}

/// The futures `e` derefs that are not inside a part [`with_checks`] checks on its own.
fn direct_derefs(e: &KExpr, group: &str) -> std::collections::BTreeSet<String> {
    match e {
        KExpr::Let { .. }
        | KExpr::Control(Control::Try { .. })
        | KExpr::Control(Control::Parallel(_)) => Default::default(),
        KExpr::If { cond, .. } => derefs(&cond.node, group),
        KExpr::Control(Control::While(w)) => {
            let mut out = derefs(&w.condition.node, group);
            if let Some(t) = &w.timeout_ms {
                out.extend(derefs(&t.node, group));
            }
            out
        }
        KExpr::Control(Control::Split(sp)) => {
            let mut out = derefs(&sp.collection.node, group);
            if let Some(t) = &sp.timeout_ms {
                out.extend(derefs(&t.node, group));
            }
            out
        }
        other => derefs(other, group),
    }
}

/// `(if (and (map? f) (contains? f :__runtara_future_error)) (re-raise its error))` for
/// future `name` of `group`.
fn future_check(group: &str, name: &str, span: Span) -> LetBinding<KExpr> {
    let sp = |e: KExpr| Spanned::new(e, span);
    let read = || {
        sp(KExpr::Pure {
            op: PureOp::Get,
            args: vec![
                sp(KExpr::Ref(group.to_string())),
                sp(KExpr::Lit(Lit::Keyword(name.to_string()))),
            ],
        })
    };
    let error_key = || sp(KExpr::Lit(Lit::Keyword(FUTURE_ERROR_KEY.to_string())));
    let failed = KExpr::If {
        cond: Box::new(sp(KExpr::Pure {
            op: PureOp::MapPred,
            args: vec![read()],
        })),
        then_branch: Box::new(sp(KExpr::Pure {
            op: PureOp::Contains,
            args: vec![read(), error_key()],
        })),
        else_branch: Some(Box::new(sp(KExpr::Lit(Lit::Bool(false))))),
    };
    let mut context = std::collections::BTreeMap::new();
    context.insert(
        "error".to_string(),
        sp(KExpr::Pure {
            op: PureOp::Get,
            args: vec![read(), error_key()],
        }),
    );
    let rethrow = KExpr::Effect(Effect::Fail(ErrorExpr {
        id: None,
        name: None,
        category: crate::ErrorCategory::Permanent,
        code: RETHROW_CODE.to_string(),
        message: Box::new(sp(KExpr::Lit(Lit::Str(String::new())))),
        severity: None,
        context,
        breakpoint: None,
    }));
    LetBinding {
        pattern: LetPattern::Wildcard(span),
        value: sp(KExpr::If {
            cond: Box::new(sp(failed)),
            then_branch: Box::new(sp(rethrow)),
            else_branch: None,
        }),
    }
}

fn check_bindings(
    group: &str,
    need: &std::collections::BTreeSet<String>,
    span: Span,
) -> Vec<LetBinding<KExpr>> {
    need.iter().map(|f| future_check(group, f, span)).collect()
}

/// `e` with a check before every expression that derefs a future of `group` not yet in
/// `checked`.
fn with_checks(
    e: Spanned<KExpr>,
    group: &str,
    checked: &std::collections::BTreeSet<String>,
) -> Spanned<KExpr> {
    let span = e.span;
    let need: std::collections::BTreeSet<String> = direct_derefs(&e.node, group)
        .difference(checked)
        .cloned()
        .collect();
    let mut inner = checked.clone();
    inner.extend(need.iter().cloned());
    let node = match e.node {
        KExpr::Let { bindings, body } => {
            let mut out = Vec::new();
            let mut seen = inner.clone();
            for b in bindings {
                let mut here = direct_derefs(&b.value.node, group);
                for d in b.pattern.default_exprs() {
                    here.extend(derefs(&d.node, group));
                }
                let fresh: std::collections::BTreeSet<String> =
                    here.difference(&seen).cloned().collect();
                out.extend(check_bindings(group, &fresh, b.value.span));
                seen.extend(fresh);
                out.push(LetBinding {
                    pattern: b.pattern,
                    value: with_checks(b.value, group, &seen),
                });
            }
            KExpr::Let {
                bindings: out,
                body: Box::new(with_checks(*body, group, &seen)),
            }
        }
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => KExpr::If {
            cond,
            then_branch: Box::new(with_checks(*then_branch, group, &inner)),
            else_branch: else_branch.map(|b| Box::new(with_checks(*b, group, &inner))),
        },
        KExpr::Control(Control::Try {
            body,
            error_var,
            handler,
        }) => KExpr::Control(Control::Try {
            body: Box::new(with_checks(*body, group, &inner)),
            error_var,
            handler: Box::new(with_checks(*handler, group, &inner)),
        }),
        KExpr::Control(Control::Parallel(branches)) => KExpr::Control(Control::Parallel(
            branches
                .into_iter()
                .map(|b| ParallelBinding {
                    value: with_checks(b.value, group, &inner),
                    ..b
                })
                .collect(),
        )),
        KExpr::Control(Control::While(mut w)) => {
            w.body = Box::new(with_checks(*w.body, group, &inner));
            KExpr::Control(Control::While(w))
        }
        KExpr::Control(Control::Split(mut sp)) => {
            sp.body = Box::new(with_checks(*sp.body, group, &inner));
            KExpr::Control(Control::Split(sp))
        }
        other => other,
    };
    let node = Spanned::new(node, span);
    if need.is_empty() {
        return node;
    }
    Spanned::new(
        KExpr::Let {
            bindings: check_bindings(group, &need, span),
            body: Box::new(node),
        },
        span,
    )
}

/// A future's value: its body, or its error kept as `{:__runtara_future_error err}`.
fn keep_failure(value: Spanned<KExpr>) -> Spanned<KExpr> {
    let span = value.span;
    Spanned::new(
        KExpr::Control(Control::Try {
            body: Box::new(value),
            error_var: Spanned::new(FUTURE_ERROR_VAR.to_string(), span),
            handler: Box::new(Spanned::new(
                KExpr::Map(vec![(
                    Spanned::new(MapKey::Keyword(FUTURE_ERROR_KEY.to_string()), span),
                    Spanned::new(KExpr::Ref(FUTURE_ERROR_VAR.to_string()), span),
                )]),
                span,
            )),
        }),
        span,
    )
}

/// A `let` with the futures groups among its bindings given their behaviour (see above).
fn futures_let(mut bindings: Vec<LetBinding<KExpr>>, body: Spanned<KExpr>, span: Span) -> KExpr {
    let Some(at) = bindings.iter().position(|b| futures_group(b).is_some()) else {
        return KExpr::Let {
            bindings,
            body: Box::new(body),
        };
    };
    let mut tail = bindings.split_off(at + 1);
    let mut group = bindings.pop().expect("the group");
    let name = futures_group(&group).expect("a group").to_string();
    let KExpr::Control(Control::Parallel(branches)) = &mut group.value.node else {
        unreachable!("a futures group")
    };

    for b in branches.iter_mut() {
        let mut value = std::mem::replace(&mut b.value, Spanned::new(KExpr::Lit(Lit::Nil), span));
        // A future that is one step is named by its branch, as the branch would name it.
        if let Some(id @ None) = value.node.id_mut() {
            *id = Some(b.name.node.clone());
        }
        b.value = keep_failure(value);
    }

    // The bindings that run alongside the futures: up to the first that derefs one of them,
    // or that starts another group.
    let reads = |b: &LetBinding<KExpr>| {
        !derefs(&b.value.node, &name).is_empty()
            || b.pattern
                .default_exprs()
                .iter()
                .any(|d| !derefs(&d.node, &name).is_empty())
    };
    let ends = tail
        .iter()
        .position(|b| reads(b) || futures_group(b).is_some())
        .unwrap_or(tail.len());
    let segment: Vec<LetBinding<KExpr>> = tail.drain(..ends).collect();
    let mut after = Vec::new();
    if segment.iter().any(|b| b.value.node.is_effectful()) {
        let mut names: Vec<String> = Vec::new();
        for b in &segment {
            for n in b.pattern.bound_names() {
                names.retain(|m| m != n);
                names.push(n.to_string());
            }
        }
        let results = KExpr::Map(
            names
                .iter()
                .map(|n| {
                    (
                        Spanned::new(MapKey::Keyword(n.clone()), span),
                        Spanned::new(KExpr::Ref(n.clone()), span),
                    )
                })
                .collect(),
        );
        branches.push(ParallelBinding {
            name: Spanned::new(MAIN_BRANCH.to_string(), span),
            value: Spanned::new(
                KExpr::Let {
                    bindings: segment,
                    body: Box::new(Spanned::new(results, span)),
                },
                span,
            ),
            form_span: span,
            id: None,
            step_name: None,
            timeout_ms: None,
        });
        for n in names {
            after.push(LetBinding {
                pattern: LetPattern::Ident(Spanned::new(n.clone(), span)),
                value: Spanned::new(
                    KExpr::Pure {
                        op: PureOp::Get,
                        args: vec![
                            Spanned::new(
                                KExpr::Pure {
                                    op: PureOp::Get,
                                    args: vec![
                                        Spanned::new(KExpr::Ref(name.clone()), span),
                                        Spanned::new(
                                            KExpr::Lit(Lit::Keyword(MAIN_BRANCH.to_string())),
                                            span,
                                        ),
                                    ],
                                },
                                span,
                            ),
                            Spanned::new(KExpr::Lit(Lit::Keyword(n)), span),
                        ],
                    },
                    span,
                ),
            });
        }
    } else {
        after = segment;
    }

    // What follows the group, with later groups handled in turn, then checked.
    let rest = Spanned::new(futures_let(tail, body, span), span);
    let rest = with_checks(rest, &name, &Default::default());
    bindings.push(group);
    bindings.extend(after);
    KExpr::Let {
        bindings,
        body: Box::new(rest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::parse::parse_expr;

    fn k(src: &str) -> KExpr {
        expand(&parse_expr(src).unwrap_or_else(|d| panic!("{src}: {d}"))).node
    }

    #[test]
    fn render_prints_source() {
        assert_eq!(render(&k("(str \"a\" (:b data))")), "(str \"a\" (:b data))");
        assert_eq!(
            render(&k("(cond (:a data) 1 :else 2)")),
            "(if (:a data) 1 2)"
        );
    }

    /// A `loop` with no effect in it is a pure expression, not a step: it keeps its `recur`,
    /// and the flow graph shows no loop node for it.
    #[test]
    fn a_pure_loop_is_an_expression_and_not_a_step() {
        let source = "(loop [i 0 acc 0] (if (< i 3) (recur (inc i) (+ acc i)) acc))";
        assert_eq!(render(&k(source)), source);
        let KExpr::Loop { body, .. } = k(source) else {
            panic!("{source}")
        };
        let mut recurs = 0;
        super::super::summary::each_node(&body, None, &mut |node, _| {
            recurs += usize::from(matches!(node, KExpr::Recur(_)));
        });
        assert_eq!(recurs, 1);
        let workflow = runtara_lisp::parse::parse_workflow(&format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(defn run [data]\n  (let [n {source}] {{:n n}}))"
        ))
        .expect("parses");
        let graph = super::super::flow_projection::project_flow_graph(&workflow, None);
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| matches!(node.kind, super::super::flow_projection::FlowNodeKind::Loop)),
            "{:?}",
            graph.nodes
        );
    }

    #[test]
    fn try_handler_is_the_cond_it_was_written_as() {
        let e = expand(
            &runtara_lisp::parse::parse_workflow(
                "(ns workflow.t (:require [runtara.core :as wf]))\n(defn run [data]\n  (try (fn [] (wf/delay 1)) (fn [err] (cond (= (:code err) \"X\") 1))))",
            )
            .expect("parses")
            .body,
        );
        let KExpr::Control(Control::Try { handler, .. }) = e.node else {
            panic!("{:?}", e.node)
        };
        let KExpr::If { else_branch, .. } = handler.node else {
            panic!()
        };
        assert!(else_branch.is_none(), "no arm matching gives nil");
    }

    #[test]
    fn literals_and_references() {
        assert_eq!(k("nil"), KExpr::Lit(Lit::Nil));
        assert_eq!(k(":a"), KExpr::Lit(Lit::Keyword("a".into())));
        assert!(matches!(k("data"), KExpr::Ref(p) if p == "data"));
    }

    #[test]
    fn keyword_lookup_is_get() {
        let KExpr::Pure { op, args } = k("(:a data 0)") else {
            panic!()
        };
        assert_eq!(op, PureOp::Get);
        assert_eq!(args.len(), 3);
        assert_eq!(args[1].node, KExpr::Lit(Lit::Keyword("a".into())));
    }

    #[test]
    fn cond_is_nested_if() {
        let KExpr::If {
            then_branch,
            else_branch,
            ..
        } = k("(cond (:a data) 1 (:b data) 2 :else 3)")
        else {
            panic!()
        };
        assert_eq!(then_branch.node, KExpr::Lit(Lit::Int(1)));
        let Some(KExpr::If {
            then_branch,
            else_branch,
            ..
        }) = else_branch.map(|e| e.node)
        else {
            panic!()
        };
        assert_eq!(then_branch.node, KExpr::Lit(Lit::Int(2)));
        assert_eq!(else_branch.map(|e| e.node), Some(KExpr::Lit(Lit::Int(3))));
    }

    #[test]
    fn cond_without_default_ends_in_no_else() {
        let KExpr::If { else_branch, .. } = k("(cond (:a data) 1)") else {
            panic!()
        };
        assert!(else_branch.is_none());
    }

    #[test]
    fn case_on_a_pure_value_tests_it_directly() {
        let KExpr::If { cond, .. } = k("(case (:k data) :a 1 2)") else {
            panic!()
        };
        let KExpr::Pure { op, args } = cond.node else {
            panic!()
        };
        assert_eq!(op, PureOp::Eq);
        assert!(matches!(
            args[0].node,
            KExpr::Pure {
                op: PureOp::Get,
                ..
            }
        ));
        assert_eq!(args[1].node, KExpr::Lit(Lit::Keyword("a".into())));
    }

    #[test]
    fn do_is_let_with_wildcards() {
        let KExpr::Let { bindings, body } = k("(do 1 2 3)") else {
            panic!()
        };
        assert_eq!(bindings.len(), 2);
        assert!(
            bindings
                .iter()
                .all(|b| matches!(b.pattern, LetPattern::Wildcard(_)))
        );
        assert_eq!(body.node, KExpr::Lit(Lit::Int(3)));
        assert_eq!(k("(do 7)"), KExpr::Lit(Lit::Int(7)));
    }

    #[test]
    fn collection_ops_take_a_lambda() {
        let KExpr::Coll { op, f, .. } = k("(filter (fn [x] (:ok x)) (:items data))") else {
            panic!()
        };
        assert_eq!(op, CollOp::Filter);
        assert_eq!(f.params.len(), 1);
        assert_eq!(f.params[0].node, "x");
        let KExpr::Coll { op, f, init, .. } = k("(reduce (fn [acc x] (+ acc x)) 0 [1 2])") else {
            panic!()
        };
        assert!(matches!(op, CollOp::Reduce { .. }));
        assert_eq!(
            f.params.iter().map(|p| p.node.as_str()).collect::<Vec<_>>(),
            ["acc", "x"]
        );
        assert!(init.is_some());
    }
}
