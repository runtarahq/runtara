// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Forms of the embedder's: calls that are more than one call of an effect.
//!
//! The language knows a call of an effect and nothing of what an embedder builds from
//! several: a call retried until it answers, a wait with a handler, a child workflow run in
//! place. An embedder gives such a call its meaning by implementing [`Forms`]. While a
//! workflow is lowered, every call is offered to it first, with its arguments already
//! lowered; it answers with general kernel, or declines, and the call is then a call of the
//! effect it names.
//!
//! A form sees a call as it was written, so it may be a call of an effect that is declared
//! (a capability call with an option the form acts on) or of one that is not (a name only
//! the form gives meaning to).

use runtara_lisp::span::Span;
use runtara_lisp::{EffectDeclaration, EffectName};

use crate::general::{EffectCall, GExpr, Step};
use crate::lower::LowerError;

/// An argument or an option of a call, lowered.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Value(GExpr),
    /// `(fn [params] body)`: the body, in which each parameter is a local of that name. A
    /// form binds them with a `let` around the body, or as the names of a loop.
    Function {
        params: Vec<String>,
        body: GExpr,
    },
}

impl Arg {
    pub fn value(&self) -> Option<&GExpr> {
        match self {
            Self::Value(value) => Some(value),
            Self::Function { .. } => None,
        }
    }
}

/// A call, as a form is offered it.
#[derive(Debug, Clone)]
pub struct FormCall<'a> {
    /// The effect the call names.
    pub effect: EffectName,
    /// Its declaration, when it has one.
    pub declared: Option<&'a EffectDeclaration>,
    pub args: Vec<Arg>,
    /// The options, in the order written, without `:id` and `:name`.
    pub options: Vec<(String, Arg)>,
    /// The step the call is: its id, its name, and the kind its declaration gives it.
    pub step: Step,
    pub at: Span,
}

impl FormCall<'_> {
    pub fn option(&self, name: &str) -> Option<&Arg> {
        self.options
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// The call as the language lowers it: a call of its effect, with its arguments made
    /// the effect's inputs as the declaration says and its options passed on, less those
    /// named in `without`, which the form acts on itself. It is not in a group: see
    /// [`FormCall::as_step`].
    pub fn call(&self, without: &[&str]) -> Result<GExpr, LowerError> {
        let Some(declared) = self.declared else {
            return Err(LowerError::Undeclared {
                effect: self.effect.clone(),
                at: self.at,
            });
        };
        let wrong = |what: String| LowerError::Arguments {
            effect: self.effect.clone(),
            what,
            at: self.at,
        };
        let value = |arg: &Arg| match arg {
            Arg::Value(value) => Ok(value.clone()),
            Arg::Function { .. } => Err(wrong(
                "is given a function, and an effect takes values".to_string(),
            )),
        };
        let input = if declared.positional.is_empty() {
            match self.args.as_slice() {
                [] => GExpr::map([]),
                [inputs] => value(inputs)?,
                more => {
                    return Err(wrong(format!(
                        "takes one map of inputs, and was given {} arguments",
                        more.len()
                    )));
                }
            }
        } else {
            if self.args.len() > declared.positional.len() {
                return Err(wrong(format!(
                    "takes {} ({}), and was given {} arguments",
                    declared.positional.len(),
                    declared.positional.join(", "),
                    self.args.len()
                )));
            }
            let mut entries = Vec::with_capacity(self.args.len());
            for (name, arg) in declared.positional.iter().zip(&self.args) {
                entries.push((GExpr::string(name), value(arg)?));
            }
            GExpr::Entries { entries }
        };
        let mut options = Vec::new();
        for (key, option) in &self.options {
            if !without.contains(&key.as_str()) {
                options.push((GExpr::string(key), value(option)?));
            }
        }
        Ok(GExpr::Effect(EffectCall {
            effect: self.effect.clone(),
            input: Box::new(input),
            options: (!options.is_empty()).then(|| Box::new(GExpr::Entries { entries: options })),
            span: Some(self.at),
        }))
    }

    /// `body` as this call's step: in a group with the step's id, kind and name.
    pub fn as_step(&self, body: GExpr) -> GExpr {
        GExpr::Group {
            step: Some(self.step.clone()),
            handler: None,
            body: Box::new(body),
        }
    }
}

/// What gives an embedder's forms their meaning.
pub trait Forms {
    /// The general kernel `call` is, when it is one of this embedder's forms; `None` when it
    /// is not, and the call is then a call of the effect it names.
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>>;
}

/// No forms: every call is a call of its effect.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoForms;

impl Forms for NoForms {
    fn expand(&self, _: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        None
    }
}
