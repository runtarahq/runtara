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
//! `defn-` helper, a call of an effect ([`KExpr::Effect`]), or a control op (
//! [`Control`]). `cond`, `case` and `do` do not exist here: they are nested `if`s and `let`s.

use serde_json::Value;

use crate::ast::{
    CaseLiteral, EffectCallExpr, Expr, LetBinding, LetPattern, LispHelper, MapKey, ParallelBinding,
    Parallelism, PureOp, SplitSyntax,
};
use crate::span::{Span, Spanned};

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
pub use crate::pure_expr::CollOp;

/// An expanded `mapv` / `pmap` / `map-indexed` step with simple binding names.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelSplit {
    pub id: Option<String>,
    pub name: Option<String>,
    pub syntax: SplitSyntax,
    pub item_var: Spanned<String>,
    pub index_var: Option<Spanned<String>>,
    pub collection: Box<Spanned<KExpr>>,
    pub parallelism: Option<Parallelism>,
    pub timeout_ms: Option<Box<Spanned<KExpr>>>,
    pub body: Box<Spanned<KExpr>>,
}

/// An expanded effectful `loop` step with bindings, body, and optional step metadata/timeout.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelLoop {
    pub id: Option<String>,
    pub name: Option<String>,
    pub bindings: Vec<LetBinding<KExpr>>,
    pub timeout_ms: Option<Box<Spanned<KExpr>>>,
    pub body: Box<Spanned<KExpr>>,
}

/// An operation that arranges other code and has no durability of its own.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Split(KernelSplit),
    Loop(KernelLoop),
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
    /// A call of an effect: the one way a program reaches the outside world.
    Effect(EffectCallExpr<KExpr>),
    /// A function given to a call, as an argument or an option.
    Fn(Lambda),
    Control(Control),
    /// A `loop` with no effect in it: the bindings, as a `let`'s, and a body whose tails are
    /// its value or a [`KExpr::Recur`] that starts the next pass.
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
            Self::Control(Control::Try { body, handler, .. }) => {
                body.node.is_effectful() || handler.node.is_effectful()
            }
            Self::Effect(_) | Self::Control(_) => true,
            // A function is a value where it stands.
            Self::Fn(_) => false,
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
            Self::Recur(args) => out.extend(args),
            Self::Effect(call) => {
                out.extend(&call.args);
                out.extend(call.options.iter().map(|(_, value)| value));
            }
            Self::Fn(function) => out.push(&function.body),
            Self::Control(Control::Split(sp)) => {
                out.push(&sp.collection);
                opt(&mut out, &sp.timeout_ms);
                out.push(&sp.body);
            }
            Self::Control(Control::Loop(l)) => {
                for b in &l.bindings {
                    pattern(&mut out, &b.pattern);
                    out.push(&b.value);
                }
                opt(&mut out, &l.timeout_ms);
                out.push(&l.body);
            }
            Self::Control(Control::Parallel(branches)) => {
                for b in branches {
                    opt(&mut out, &b.timeout_ms);
                    out.push(&b.value);
                }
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

    /// Whether this is a single step: a call of an effect, a split or an effectful loop.
    pub fn is_effect_step(&self) -> bool {
        matches!(
            self,
            Self::Effect(_) | Self::Control(Control::Split(_) | Control::Loop(_))
        )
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
            Self::Effect(s) => &mut s.id,
            Self::Control(Control::Split(s)) => &mut s.id,
            Self::Control(Control::Loop(s)) => &mut s.id,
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
            Self::Effect(s) => pair(&s.id, &s.name),
            Self::Control(Control::Split(s)) => pair(&s.id, &s.name),
            Self::Control(Control::Loop(s)) => pair(&s.id, &s.name),
            _ => (None, None),
        }
    }
}

struct ExpandCtx<'a> {
    next_id: usize,
    helpers: &'a [LispHelper],
}

impl<'a> ExpandCtx<'a> {
    fn new(helpers: &'a [LispHelper]) -> Self {
        Self {
            next_id: 0,
            helpers,
        }
    }
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("{prefix}_{id}")
    }

    fn ex(&mut self, e: &Spanned<Expr>) -> Spanned<KExpr> {
        Spanned::new(self.expand_node(&e.node, e.span), e.span)
    }

    fn exb(&mut self, e: &Spanned<Expr>) -> Box<Spanned<KExpr>> {
        Box::new(self.ex(e))
    }

    fn ex_opt(&mut self, e: &Option<Box<Spanned<Expr>>>) -> Option<Box<Spanned<KExpr>>> {
        e.as_deref().map(|inner| self.exb(inner))
    }

    fn ex_map<K: Ord + Clone>(
        &mut self,
        m: &std::collections::BTreeMap<K, Spanned<Expr>>,
    ) -> std::collections::BTreeMap<K, Spanned<KExpr>> {
        m.iter().map(|(k, v)| (k.clone(), self.ex(v))).collect()
    }

    fn expand_pattern(&mut self, p: &LetPattern) -> LetPattern<KExpr> {
        match p {
            LetPattern::Wildcard(s) => LetPattern::Wildcard(*s),
            LetPattern::Ident(s) => LetPattern::Ident(s.clone()),
            LetPattern::Keys {
                keys,
                defaults,
                as_name,
                span,
            } => LetPattern::Keys {
                keys: keys.clone(),
                defaults: self.ex_map(defaults),
                as_name: as_name.clone(),
                span: *span,
            },
            LetPattern::Vector {
                items,
                rest,
                as_name,
                span,
            } => LetPattern::Vector {
                items: items.iter().map(|i| self.expand_pattern(i)).collect(),
                rest: rest.as_deref().map(|r| Box::new(self.expand_pattern(r))),
                as_name: as_name.clone(),
                span: *span,
            },
        }
    }

    fn expand_binding(&mut self, b: &LetBinding) -> LetBinding<KExpr> {
        LetBinding {
            pattern: self.expand_pattern(&b.pattern),
            value: self.ex(&b.value),
        }
    }

    /// Lower pattern parameters (`[a {:keys [b]}]`) into simple binding names plus an optional
    /// wrapping `KExpr::Let` destructuring any non-trivial patterns around `body`.
    fn expand_params(
        &mut self,
        params: &[LetPattern],
        body: Spanned<KExpr>,
    ) -> (Vec<Spanned<String>>, Spanned<KExpr>) {
        let mut names = Vec::with_capacity(params.len());
        let mut bindings = Vec::new();
        for p in params {
            match p {
                LetPattern::Wildcard(sp) => names.push(Spanned::new("_".to_string(), *sp)),
                LetPattern::Ident(s) => names.push(s.clone()),
                LetPattern::Keys { .. } | LetPattern::Vector { .. } => {
                    let sym = self.fresh("__arg");
                    let sp = p.span();
                    names.push(Spanned::new(sym.clone(), sp));
                    bindings.push(LetBinding {
                        pattern: self.expand_pattern(p),
                        value: Spanned::new(KExpr::Ref(sym), sp),
                    });
                }
            }
        }
        let body = if bindings.is_empty() {
            body
        } else {
            let sp = body.span;
            Spanned::new(
                KExpr::Let {
                    bindings,
                    body: Box::new(body),
                },
                sp,
            )
        };
        (names, body)
    }

    fn expand_cond(
        &mut self,
        arms: &[(Spanned<Expr>, Spanned<Expr>)],
        else_branch: Option<Spanned<KExpr>>,
        span: Span,
    ) -> KExpr {
        let mut acc = else_branch;
        for (test, arm) in arms.iter().rev() {
            let node = if_node(self.ex(test), self.ex(arm), acc);
            acc = Some(Spanned::new(node, span));
        }
        acc.map(|a| a.node).unwrap_or(KExpr::Lit(Lit::Nil))
    }

    fn expand_case(
        &mut self,
        scrutinee: &Spanned<Expr>,
        arms: &[(Spanned<CaseLiteral>, Spanned<Expr>)],
        else_branch: &Option<Box<Spanned<Expr>>>,
        span: Span,
    ) -> KExpr {
        let value = self.ex(scrutinee);
        let atomic = matches!(value.node, KExpr::Lit(_) | KExpr::Ref(_));
        let tested_once = arms.len() == 1 && else_branch.is_some();
        let bound = value.node.is_effectful() || (!atomic && !tested_once);
        let case_var = if bound {
            Some(self.fresh("__case"))
        } else {
            None
        };
        let tested = match &case_var {
            Some(name) => Spanned::new(KExpr::Ref(name.clone()), value.span),
            None => value.clone(),
        };
        // With no default, nothing matching is an error.
        let mut acc = Some(self.ex_opt(else_branch).map(|b| *b).unwrap_or_else(|| {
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
            let arm_k = self.ex(arm);
            acc = Some(Spanned::new(if_node(test, arm_k, acc), span));
        }
        let chain = acc.expect("a case always ends in its default");
        let Some(name) = case_var else {
            return chain.node;
        };
        KExpr::Let {
            bindings: vec![LetBinding {
                pattern: LetPattern::Ident(Spanned::new(name, value.span)),
                value,
            }],
            body: Box::new(chain),
        }
    }

    fn expand_do(&mut self, exprs: &[Spanned<Expr>]) -> KExpr {
        match exprs.split_last() {
            None => KExpr::Lit(Lit::Nil),
            Some((last, [])) => self.ex(last).node,
            Some((last, leading)) => KExpr::Let {
                bindings: leading
                    .iter()
                    .map(|e| LetBinding {
                        pattern: LetPattern::Wildcard(e.span),
                        value: self.ex(e),
                    })
                    .collect(),
                body: self.exb(last),
            },
        }
    }

    fn expand_if_let(
        &mut self,
        binding: &LetBinding,
        then_branch: &Spanned<Expr>,
        else_branch: Option<&Spanned<Expr>>,
        span: Span,
    ) -> KExpr {
        let value = self.ex(&binding.value);
        let tmp = self.fresh("__if_let");
        let pat_span = binding.pattern.span();
        let tmp_ref = Spanned::new(KExpr::Ref(tmp.clone()), pat_span);
        let then_k = self.ex(then_branch);
        let then_bound = if matches!(binding.pattern, LetPattern::Wildcard(_)) {
            then_k
        } else {
            let pat = self.expand_pattern(&binding.pattern);
            Spanned::new(
                KExpr::Let {
                    bindings: vec![LetBinding {
                        pattern: pat,
                        value: tmp_ref.clone(),
                    }],
                    body: Box::new(then_k),
                },
                then_branch.span,
            )
        };
        let else_k = else_branch.map(|e| self.ex(e));
        KExpr::Let {
            bindings: vec![LetBinding {
                pattern: LetPattern::Ident(Spanned::new(tmp, pat_span)),
                value,
            }],
            body: Box::new(Spanned::new(if_node(tmp_ref, then_bound, else_k), span)),
        }
    }

    fn expand_and_or(&mut self, args: &[Spanned<Expr>], is_and: bool, span: Span) -> KExpr {
        let Some((last, init)) = args.split_last() else {
            return if is_and {
                KExpr::Lit(Lit::Bool(true))
            } else {
                KExpr::Lit(Lit::Nil)
            };
        };
        let prefix = if is_and { "__and" } else { "__or" };
        let mut acc = self.ex(last);
        for (idx, arg) in init.iter().enumerate().rev() {
            let value = self.ex(arg);
            let node_span = if idx == 0 { span } else { arg.span };
            let atomic = matches!(value.node, KExpr::Lit(_) | KExpr::Ref(_));
            if atomic {
                let (then_branch, else_branch) = if is_and {
                    (acc, value.clone())
                } else {
                    (value.clone(), acc)
                };
                acc = Spanned::new(if_node(value, then_branch, Some(else_branch)), node_span);
            } else {
                let tmp = self.fresh(prefix);
                let vspan = value.span;
                let tmp_ref = Spanned::new(KExpr::Ref(tmp.clone()), vspan);
                let (then_branch, else_branch) = if is_and {
                    (acc, tmp_ref.clone())
                } else {
                    (tmp_ref.clone(), acc)
                };
                let branch = Spanned::new(if_node(tmp_ref, then_branch, Some(else_branch)), vspan);
                acc = Spanned::new(
                    KExpr::Let {
                        bindings: vec![LetBinding {
                            pattern: LetPattern::Ident(Spanned::new(tmp, vspan)),
                            value,
                        }],
                        body: Box::new(branch),
                    },
                    node_span,
                );
            }
        }
        acc.node
    }

    fn expand_node(&mut self, e: &Expr, span: Span) -> KExpr {
        match e {
            Expr::Nil => KExpr::Lit(Lit::Nil),
            Expr::Bool(b) => KExpr::Lit(Lit::Bool(*b)),
            Expr::Int(n) => KExpr::Lit(Lit::Int(*n)),
            Expr::BigInt(s) => KExpr::Lit(Lit::BigInt(s.clone())),
            Expr::Float(f) => KExpr::Lit(Lit::Float(*f)),
            Expr::Str(s) => KExpr::Lit(Lit::Str(s.clone())),
            Expr::Keyword(k) => KExpr::Lit(Lit::Keyword(k.clone())),
            Expr::Var(name) => KExpr::Ref(name.clone()),
            Expr::Vector(items) => KExpr::Vector(items.iter().map(|i| self.ex(i)).collect()),
            Expr::Set(items) => KExpr::Set(items.iter().map(|i| self.ex(i)).collect()),
            Expr::Map(entries) => KExpr::Map(
                entries
                    .iter()
                    .map(|(k, v)| (k.clone(), self.ex(v)))
                    .collect(),
            ),
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                let mut args = vec![
                    self.ex(target),
                    Spanned::new(KExpr::Lit(Lit::Keyword(key.clone())), span),
                ];
                if let Some(d) = default {
                    args.push(self.ex(d));
                }
                KExpr::Pure {
                    op: PureOp::Get,
                    args,
                }
            }
            Expr::PureCall { op, args } => KExpr::Pure {
                op: *op,
                args: args.iter().map(|a| self.ex(a)).collect(),
            },
            Expr::HelperCall { name, args } => {
                if let Some(helper) = self.helpers.iter().find(|h| h.name.node == *name) {
                    let mut arg_bindings = Vec::with_capacity(args.len());
                    let mut param_bindings = Vec::with_capacity(args.len());
                    for (param, arg) in helper.params.iter().zip(args) {
                        let arg_k = self.ex(arg);
                        if matches!(param, LetPattern::Wildcard(_)) {
                            arg_bindings.push(LetBinding {
                                pattern: LetPattern::Wildcard(param.span()),
                                value: arg_k,
                            });
                        } else {
                            let fresh = self.fresh("__harg");
                            arg_bindings.push(LetBinding {
                                pattern: LetPattern::Ident(Spanned::new(
                                    fresh.clone(),
                                    param.span(),
                                )),
                                value: arg_k,
                            });
                            param_bindings.push(LetBinding {
                                pattern: self.expand_pattern(param),
                                value: Spanned::new(KExpr::Ref(fresh), arg.span),
                            });
                        }
                    }
                    let body_k = self.ex(&helper.body);
                    let inner = if param_bindings.is_empty() {
                        body_k
                    } else {
                        Spanned::new(
                            KExpr::Let {
                                bindings: param_bindings,
                                body: Box::new(body_k),
                            },
                            span,
                        )
                    };
                    if arg_bindings.is_empty() {
                        inner.node
                    } else {
                        KExpr::Let {
                            bindings: arg_bindings,
                            body: Box::new(inner),
                        }
                    }
                } else {
                    // A helper this expansion was not given: the call has no meaning here, and
                    // fails rather than stand for one of its arguments. A workflow is expanded
                    // with its helpers, so this is reached only by an expansion without them.
                    KExpr::Pure {
                        op: PureOp::Fail,
                        args: vec![Spanned::new(
                            KExpr::Lit(Lit::Str(format!(
                                "`{name}` is a `defn-` helper, and this expansion was not given it"
                            ))),
                            Span::default(),
                        )],
                    }
                }
            }
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
                ..
            } => {
                let body_k = self.ex(body);
                let (kparams, wrapped_body) = self.expand_params(params, body_k);
                KExpr::Coll {
                    op: op.clone(),
                    f: Lambda {
                        params: kparams,
                        body: Box::new(wrapped_body),
                    },
                    collection: self.exb(collection),
                    init: self.ex_opt(init),
                }
            }
            Expr::Let { bindings, body } => {
                let kbindings = bindings.iter().map(|b| self.expand_binding(b)).collect();
                let kbody = self.ex(body);
                futures_let(kbindings, kbody, span)
            }
            Expr::Do(exprs) => self.expand_do(exprs),
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => KExpr::If {
                cond: self.exb(cond),
                then_branch: self.exb(then_branch),
                else_branch: self.ex_opt(else_branch),
            },
            Expr::When { cond, body } => KExpr::If {
                cond: self.exb(cond),
                then_branch: self.exb(body),
                else_branch: None,
            },
            Expr::WhenNot { cond, body } => {
                let negated = Spanned::new(
                    KExpr::Pure {
                        op: PureOp::Not,
                        args: vec![self.ex(cond)],
                    },
                    cond.span,
                );
                KExpr::If {
                    cond: Box::new(negated),
                    then_branch: self.exb(body),
                    else_branch: None,
                }
            }
            Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                let negated = Spanned::new(
                    KExpr::Pure {
                        op: PureOp::Not,
                        args: vec![self.ex(cond)],
                    },
                    cond.span,
                );
                KExpr::If {
                    cond: Box::new(negated),
                    then_branch: self.exb(then_branch),
                    else_branch: self.ex_opt(else_branch),
                }
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => self.expand_if_let(binding, then_branch, else_branch.as_deref(), span),
            Expr::WhenLet { binding, body } => self.expand_if_let(binding, body, None, span),
            Expr::And(items) => self.expand_and_or(items, true, span),
            Expr::Or(items) => self.expand_and_or(items, false, span),
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => self.expand_case(scrutinee, arms, else_branch, span),
            Expr::Cond { arms, else_branch } => {
                let else_k = self.ex_opt(else_branch).map(|b| *b);
                self.expand_cond(arms, else_k, span)
            }
            Expr::Parallel { branches } => KExpr::Control(Control::Parallel(
                branches
                    .iter()
                    .map(|b| ParallelBinding {
                        name: b.name.clone(),
                        value: self.ex(&b.value),
                        form_span: b.form_span,
                        id: b.id.clone(),
                        step_name: b.step_name.clone(),
                        timeout_ms: self.ex_opt(&b.timeout_ms),
                    })
                    .collect(),
            )),
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                let body_k = self.exb(body);
                let else_k = self.ex_opt(else_branch).map(|b| *b);
                let handler_k = Spanned::new(self.expand_cond(catch_arms, else_k, span), span);
                let (mut names, wrapped_handler) =
                    self.expand_params(std::slice::from_ref(error_pattern), handler_k);
                KExpr::Control(Control::Try {
                    body: body_k,
                    error_var: names.remove(0),
                    handler: Box::new(wrapped_handler),
                })
            }
            Expr::Loop(l) => {
                let bindings: Vec<LetBinding<KExpr>> = l
                    .bindings
                    .iter()
                    .map(|b| LetBinding {
                        pattern: self.expand_pattern(&b.pattern),
                        value: self.ex(&b.value),
                    })
                    .collect();
                let body = self.exb(&l.body);
                if !l.is_effectful() {
                    KExpr::Loop { bindings, body }
                } else {
                    KExpr::Control(Control::Loop(KernelLoop {
                        id: l.id.clone(),
                        name: l.name.clone(),
                        bindings,
                        timeout_ms: self.ex_opt(&l.timeout_ms),
                        body,
                    }))
                }
            }
            Expr::Recur(args) => KExpr::Recur(args.iter().map(|a| self.ex(a)).collect()),
            Expr::Fn { params, body } => {
                let body_k = self.ex(body);
                let (kparams, wrapped_body) = self.expand_params(params, body_k);
                KExpr::Fn(Lambda {
                    params: kparams,
                    body: Box::new(wrapped_body),
                })
            }
            Expr::Call(c) => KExpr::Effect(EffectCallExpr {
                namespace: c.namespace.clone(),
                member: c.member.clone(),
                invoke_alias: c.invoke_alias.clone(),
                args: c.args.iter().map(|a| self.ex(a)).collect(),
                id: c.id.clone(),
                name: c.name.clone(),
                options: c
                    .options
                    .iter()
                    .map(|(key, value)| (key.clone(), self.ex(value)))
                    .collect(),
            }),
            Expr::Split(s) => {
                let collection = self.exb(&s.collection);
                let timeout_ms = self.ex_opt(&s.timeout_ms);
                let body_k = self.ex(&s.body);
                let mut raw_params = Vec::with_capacity(2);
                if let Some(idx_pat) = &s.index_pattern {
                    raw_params.push(idx_pat.clone());
                }
                raw_params.push(s.item_pattern.clone());
                let (mut names, wrapped_body) = self.expand_params(&raw_params, body_k);
                let index_var = s.index_pattern.as_ref().map(|_| names.remove(0));
                let item_var = names.remove(0);
                KExpr::Control(Control::Split(KernelSplit {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    syntax: s.syntax,
                    item_var,
                    index_var,
                    collection,
                    parallelism: s.parallelism,
                    timeout_ms,
                    body: Box::new(wrapped_body),
                }))
            }
        }
    }
}

/// Expand a surface expression into the kernel (with no file-local helpers).
pub fn expand(e: &Spanned<Expr>) -> Spanned<KExpr> {
    expand_with_helpers(e, &[])
}

/// Expand a surface expression into the kernel, inlining calls to `helpers`.
pub fn expand_with_helpers(e: &Spanned<Expr>, helpers: &[LispHelper]) -> Spanned<KExpr> {
    ExpandCtx::new(helpers).ex(e)
}

fn lit_of_case(lit: &CaseLiteral) -> Lit {
    match lit {
        CaseLiteral::Nil => Lit::Nil,
        CaseLiteral::Bool(b) => Lit::Bool(*b),
        CaseLiteral::Int(n) => Lit::Int(*n),
        CaseLiteral::BigInt(s) => Lit::BigInt(s.clone()),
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

/// Expand a surface expression that carries no span of its own (with no file-local helpers).
pub fn expand_expr(e: &Expr) -> KExpr {
    expand_expr_with_helpers(e, &[])
}

/// Expand a surface expression that carries no span of its own, inlining calls to `helpers`.
pub fn expand_expr_with_helpers(e: &Expr, helpers: &[LispHelper]) -> KExpr {
    ExpandCtx::new(helpers).expand_node(e, Span::default())
}

/// Expand a `let` binding: its value, and the defaults in its pattern.
pub fn expand_binding(b: &LetBinding) -> LetBinding<KExpr> {
    ExpandCtx::new(&[]).expand_binding(b)
}

/// Expand the default expressions in a `let` pattern.
pub fn expand_pattern(p: &LetPattern) -> LetPattern<KExpr> {
    ExpandCtx::new(&[]).expand_pattern(p)
}

/// The kernel expression as source text. Sugar prints expanded.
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
            LetPattern::Keys {
                keys,
                defaults,
                as_name,
                ..
            } => {
                let mut parts = Vec::new();
                if !keys.is_empty() {
                    let key_list = keys
                        .iter()
                        .map(|k| k.node.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    parts.push(format!(":keys [{key_list}]"));
                }
                if !defaults.is_empty() {
                    let or_list = defaults
                        .iter()
                        .map(|(k, v)| format!("{k} {}", render(&v.node)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    parts.push(format!(":or {{{or_list}}}"));
                }
                if let Some(a) = as_name {
                    parts.push(format!(":as {}", a.node));
                }
                format!("{{{}}}", parts.join(" "))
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
        other => format!(
            "({})",
            crate::pure_ir::kernel_form_name(other).unwrap_or("step")
        ),
    }
}

// ============================================================================
// Futures
// ============================================================================
//
// A group of `(future ...)` bindings parses to one `__futures_<offset>` binding over the
// parallel step, and `@a` to `(deref (:a __futures_<offset>))`. The kernel overlaps work:
// bindings after the group, up to the first that derefs one of its futures, run alongside
// the futures as one more branch (`__runtara_main`), and their names are bound from its
// result after it.
//
// A future branch's failure is captured by the runtime as an `RValue::DeferredError` and
// raised natively by `deref` (`@a`) if and when that future is dereferenced. Whatever no `@`
// raised is raised when the `let` ends.

pub const MAIN_BRANCH: &str = "__runtara_main";

/// The group's name, when `b` binds a futures group.
fn futures_group(b: &LetBinding<KExpr>) -> Option<&str> {
    let name = b.pattern.single_name()?;
    (name.starts_with(crate::parse::FUTURES_PREFIX)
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

/// One future of the group bound to `group`, at the end of its `let`: its failure, if no `@`
/// raised it, is raised.
fn raise_unread(group: &str, future: String, span: Span) -> KExpr {
    KExpr::Pure {
        op: PureOp::RaiseUnread,
        args: vec![Spanned::new(
            KExpr::Pure {
                op: PureOp::Get,
                args: vec![
                    Spanned::new(KExpr::Ref(group.to_string()), span),
                    Spanned::new(KExpr::Lit(Lit::Keyword(future)), span),
                ],
            },
            span,
        )],
    }
}

fn derefs(e: &KExpr, group: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    all_derefs(e, group, &mut out);
    out
}

/// A `let` with the futures groups among its bindings given their behaviour (see above).
fn single_step_id_mut(expr: &mut KExpr) -> Option<&mut Option<String>> {
    match expr {
        KExpr::Control(Control::Try { body, .. }) => single_step_id_mut(&mut body.node),
        other => other.id_mut(),
    }
}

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
        // A future that is one step (possibly wrapped in `try`) is named by its explicit `:id`
        // (from `^{:id "..."} (future ...)`) or by its branch name normalized into a step ID.
        if let Some(id @ None) = single_step_id_mut(&mut b.value.node) {
            *id =
                b.id.clone()
                    .or_else(|| runtara_durable_keys::normalize_step_id(&b.name.node));
        }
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

    // What follows the group, with later groups handled in turn. Once it has its value, each
    // future is looked at again: a failure no `@` raised (none read it, or the run took no
    // path that did) fails the `let` there, after what the `let` did. A failure an `@` raised
    // was the `@`'s, caught or not, and a value is passed over.
    let mut rest = Spanned::new(futures_let(tail, body, span), span);
    let futures: Vec<String> = branches
        .iter()
        .map(|b| b.name.node.clone())
        .filter(|n| n != MAIN_BRANCH)
        .collect();
    if !futures.is_empty() {
        let value = format!("{name}__value");
        let mut checks = vec![LetBinding {
            pattern: LetPattern::Ident(Spanned::new(value.clone(), span)),
            value: rest,
        }];
        for future in futures {
            checks.push(LetBinding {
                pattern: LetPattern::Wildcard(span),
                value: Spanned::new(raise_unread(&name, future, span), span),
            });
        }
        rest = Spanned::new(
            KExpr::Let {
                bindings: checks,
                body: Box::new(Spanned::new(KExpr::Ref(value), span)),
            },
            span,
        );
    }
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
    use crate::parse::parse_expr;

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

    #[test]
    fn try_handler_is_the_cond_it_was_written_as() {
        let e = expand(
            &crate::parse::parse_workflow(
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

    #[test]
    fn render_includes_or_defaults_in_keys_pattern() {
        let rendered = render(&k("(let [{:keys [a b] :or {b 42}} data] (+ a b))"));
        assert!(rendered.contains(":or {b 42}"), "{rendered}");
    }
}
