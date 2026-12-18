// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a call in a workflow is to Runtara.
//!
//! The Runtara Lisp language (`runtara_lisp`, a repository of its own) knows
//! one kind of call, `^{options} (namespace/member args...)`, and nothing of
//! what any of them does. Runtara does: a call under `runtara.core` is a
//! delay, a log line, a wait; a call under `workflow.<id>` runs another
//! workflow; any other is a capability of an agent. This module says which,
//! once, so that the canvas, visual edits, a dry run and the compiler agree.
//!
//! [`step_of`] reads a call and gives a [`Step`]: a view of the same call
//! with its arguments and options under the names Runtara uses for them.
//! Nothing is copied and nothing is checked here: an option that is missing
//! is `None`, and one that is written wrongly is whatever was written.

// A diagnostic is the language's, and is large: it is returned as it is, as
// the language returns it.
#![allow(clippy::result_large_err)]

pub mod dry_run;
pub mod flow_projection;
pub mod kernel;
pub mod model;
pub mod read;
pub mod reference;
pub mod repl_wrap;
pub mod settings;
pub mod source_map;
pub mod summary;
pub mod ui_edits;
#[cfg(test)]
mod ui_edits_tests;
pub mod visual_specs;
pub mod write;

/// Parses a workflow, with the comments above its constructs kept as their
/// notes: the language's parser, as Runtara uses it everywhere.
pub use runtara_lisp_analysis::parse_workflow;

use runtara_lisp::Spanned;
use runtara_lisp::ast::{EffectCallExpr, Expr};

/// The sub-expressions of a conditional or logical form that is sugar for
/// `if` and `let` (`when`, `when-not`, `if-not`, `if-let`, `when-let`, `and`,
/// `or`), in source order: what a walk looking for steps goes through as it
/// would through the forms they mean. `None` for any other form.
pub(crate) fn sugar_parts(expr: &Expr) -> Option<Vec<&Spanned<Expr>>> {
    Some(match expr {
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => vec![&**cond, &**body],
        Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            let mut parts = vec![&**cond, &**then_branch];
            parts.extend(else_branch.as_deref());
            parts
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            let mut parts = binding.pattern.default_exprs();
            parts.push(&binding.value);
            parts.push(&**then_branch);
            parts.extend(else_branch.as_deref());
            parts
        }
        Expr::WhenLet { binding, body } => {
            let mut parts = binding.pattern.default_exprs();
            parts.push(&binding.value);
            parts.push(&**body);
            parts
        }
        Expr::And(items) | Expr::Or(items) => items.iter().collect(),
        _ => return None,
    })
}

/// The namespace of what the engine itself does for a workflow.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// The scope a step reports itself in, from the frames around it: the frame
/// path up to the innermost frame on a pass. `None` where no frame is on a
/// pass, at the root and in a child workflow run in place outside any loop.
pub fn pass_scope(around: &[runtara_durable_keys::Frame]) -> Option<String> {
    let last = around
        .iter()
        .rposition(|frame| !frame.passes().is_empty())?;
    runtara_durable_keys::Key::new(around[..=last].to_vec(), None)
        .ok()
        .map(|key| key.frame_path())
}

/// The scope a step reports itself in and the one around that, from the
/// frames around it ([`pass_scope`]). The scope around is the step's with its
/// innermost pass left out.
pub fn pass_scopes(around: &[runtara_durable_keys::Frame]) -> (Option<String>, Option<String>) {
    let scope = pass_scope(around);
    let mut outer = around.to_vec();
    if let Some(last) = outer.iter().rposition(|frame| !frame.passes().is_empty()) {
        let frame = &outer[last];
        let passes = frame.passes()[..frame.passes().len() - 1].to_vec();
        if let Ok(frame) = runtara_durable_keys::Frame::new(frame.step_id(), passes) {
            outer[last] = frame;
        }
        outer.truncate(last + 1);
    }
    (scope, pass_scope(&outer))
}

/// The id of a step a form brings in under the step that makes it: a child
/// workflow's step under the call that runs it (`priced-order`).
/// `<outer>-<own>`, made a step ID
/// (`runtara_durable_keys::normalize_step_id`), so that each step a run
/// reports has an ID of its own. Its records are kept under the outer
/// step's frame (`priced.priced-order`) whatever its ID.
pub fn inner_step_id(outer: &str, own: &str) -> String {
    runtara_durable_keys::normalize_step_id(&format!("{outer}-{own}"))
        .unwrap_or_else(|| outer.to_string())
}

/// The prefix of the namespace another workflow is required under:
/// `[workflow.<id> :as child]`.
pub const WORKFLOW_NAMESPACE_PREFIX: &str = "workflow.";

/// A value the engine records so that a replay sees the same one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    Now,
    Rand,
    RandInt,
    RandomUuid,
}

/// What a call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind<'a> {
    /// A capability of an agent.
    Agent {
        agent_id: &'a str,
        capability_id: &'a str,
    },
    /// Another workflow, run as a step of this one.
    EmbedWorkflow {
        child_workflow_id: &'a str,
    },
    Delay,
    Recorded(Recorded),
    WaitForSignal,
    WaitForInstances,
    SetState,
    GetState,
    Log,
    /// A member of `runtara.core` that Runtara does not have.
    UnknownCore,
}

impl StepKind<'_> {
    /// The step type as events, the canvas and the API name it.
    pub const fn step_type(self) -> &'static str {
        match self {
            Self::Agent { .. } => "Agent",
            Self::EmbedWorkflow { .. } => "EmbedWorkflow",
            Self::Delay => "Delay",
            Self::Recorded(_) => "Journal",
            Self::WaitForSignal => "WaitForSignal",
            Self::WaitForInstances => "WaitForInstances",
            Self::SetState => "SetState",
            Self::GetState => "GetState",
            Self::Log => "Log",
            Self::UnknownCore => "Unknown",
        }
    }
}

/// A call, as the step it is.
#[derive(Debug, Clone, Copy)]
pub struct Step<'a, E = Expr> {
    pub kind: StepKind<'a>,
    pub call: &'a EffectCallExpr<E>,
}

/// The step `call` is.
pub fn step_of<E>(call: &EffectCallExpr<E>) -> Step<'_, E> {
    let kind = if call.namespace == CORE_NAMESPACE {
        match call.member.as_str() {
            "delay" => StepKind::Delay,
            "now" => StepKind::Recorded(Recorded::Now),
            "rand" => StepKind::Recorded(Recorded::Rand),
            "rand-int" => StepKind::Recorded(Recorded::RandInt),
            "random-uuid" => StepKind::Recorded(Recorded::RandomUuid),
            "wait-for-signal" => StepKind::WaitForSignal,
            "wait-for-instances" => StepKind::WaitForInstances,
            "set-state" => StepKind::SetState,
            "get-state" => StepKind::GetState,
            "log" => StepKind::Log,
            _ => StepKind::UnknownCore,
        }
    } else if let Some(id) = call.namespace.strip_prefix(WORKFLOW_NAMESPACE_PREFIX)
        && call.member == "run"
    {
        StepKind::EmbedWorkflow {
            child_workflow_id: id,
        }
    } else {
        StepKind::Agent {
            agent_id: &call.namespace,
            capability_id: &call.member,
        }
    };
    Step { kind, call }
}

impl<'a, E> Step<'a, E> {
    /// The step's id, when the call gives one.
    pub fn id(&self) -> Option<&'a str> {
        self.call.id.as_deref()
    }

    /// The step's name, when the call gives one.
    pub fn name(&self) -> Option<&'a str> {
        self.call.name.as_deref()
    }

    /// An option of the call, as written.
    pub fn option(&self, name: &str) -> Option<&'a Spanned<E>> {
        self.call
            .options
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// An argument of the call, by position.
    pub fn arg(&self, index: usize) -> Option<&'a Spanned<E>> {
        self.call.args.get(index)
    }

    /// The map of inputs an agent call, a child workflow, a state write
    /// or a wait is given: its first argument.
    pub fn input(&self) -> Option<&'a Spanned<E>> {
        self.arg(0)
    }

    /// `:connection`: the connection an agent call uses.
    pub fn connection(&self) -> Option<&'a Spanned<E>> {
        self.option("connection")
    }

    /// `:timeout-ms`: how long the step may take.
    pub fn timeout_ms(&self) -> Option<&'a Spanned<E>> {
        self.option("timeout-ms")
    }

    /// A delay's length, in milliseconds: its first argument.
    pub fn duration_ms(&self) -> Option<&'a Spanned<E>> {
        matches!(self.kind, StepKind::Delay)
            .then(|| self.arg(0))
            .flatten()
    }

    /// A log line's level and message: its two arguments.
    pub fn log(&self) -> Option<(&'a Spanned<E>, &'a Spanned<E>)> {
        match (self.kind, self.arg(0), self.arg(1)) {
            (StepKind::Log, Some(level), Some(message)) => Some((level, message)),
            _ => None,
        }
    }

    /// The runs a wait for instances waits on: its first argument.
    pub fn instance_ids(&self) -> Option<&'a Spanned<E>> {
        matches!(self.kind, StepKind::WaitForInstances)
            .then(|| self.arg(0))
            .flatten()
    }
}

impl<'a> Step<'a, Expr> {
    /// An option written as a whole number that is not negative.
    pub fn option_u64(&self, name: &str) -> Option<u64> {
        match self.option(name)?.node {
            Expr::Int(n) => u64::try_from(n).ok(),
            _ => None,
        }
    }

    /// An option written as `true` or `false`.
    pub fn option_bool(&self, name: &str) -> Option<bool> {
        match self.option(name)?.node {
            Expr::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// An option written as a string or a keyword: its text.
    pub fn option_text(&self, name: &str) -> Option<&'a str> {
        match &self.option(name)?.node {
            Expr::Str(text) | Expr::Keyword(text) => Some(text),
            _ => None,
        }
    }

    /// `:max-retries`: how many more times a failed step is made.
    pub fn max_retries(&self) -> Option<u64> {
        self.option_u64("max-retries")
    }

    /// `:retry-delay-ms`: the delay before the first retry.
    pub fn retry_delay_ms(&self) -> Option<u64> {
        self.option_u64("retry-delay-ms")
    }

    /// `:durable`: whether the step is recorded.
    pub fn durable(&self) -> Option<bool> {
        self.option_bool("durable")
    }

    /// `:breakpoint`: whether a debug run stops before the step.
    pub fn breakpoint(&self) -> Option<bool> {
        self.option_bool("breakpoint")
    }

    /// `:version` of a child workflow, as written: a number, or `:latest`
    /// or `:current`.
    pub fn child_version(&self) -> Option<&'a Spanned<Expr>> {
        matches!(self.kind, StepKind::EmbedWorkflow { .. })
            .then(|| self.option("version"))
            .flatten()
    }

    /// `:mode` of a wait for instances: `all`, or `any`.
    pub fn wait_mode(&self) -> Option<&'a str> {
        self.option_text("mode")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::parse_workflow;

    /// The calls of a workflow's body, outermost first, in source order.
    fn calls(expr: &Spanned<Expr>, out: &mut Vec<EffectCallExpr>) {
        match &expr.node {
            Expr::Call(call) => out.push(call.clone()),
            Expr::Let { bindings, body } => {
                for binding in bindings {
                    calls(&binding.value, out);
                }
                calls(body, out);
            }
            _ => {}
        }
    }

    #[test]
    fn a_call_is_the_step_runtara_makes_of_it() {
        let workflow = parse_workflow(
            r#"(ns demo (:require [runtara.core :as wf] [http :as http] [workflow.pricing :as pricing]))
(def config {:name "demo"})
(defn run [data]
  (let [page ^{:id "fetch" :name "Fetch" :connection "conn-1" :max-retries 2
                :retry-delay-ms 500 :timeout-ms 3000 :durable false} (http/http-request {:url (:url data)})
        _ ^{:id "pause" :breakpoint true} (wf/delay 1500)
        _ (wf/log :info "fetched")
        t (wf/now)
        price ^{:version :latest} (pricing/run {:n 1})
        seen ^{:mode :any :deadline-ms 60000} (wf/wait-for-instances (:ids data))
        _ (wf/set-state {:stage "done"})
        other (wf/no-such-thing)]
    page))"#,
        )
        .unwrap();
        let mut found = Vec::new();
        calls(&workflow.body, &mut found);
        let steps: Vec<Step<'_>> = found.iter().map(step_of).collect();
        let types: Vec<&str> = steps.iter().map(|s| s.kind.step_type()).collect();
        assert_eq!(
            types,
            [
                "Agent",
                "Delay",
                "Log",
                "Journal",
                "EmbedWorkflow",
                "WaitForInstances",
                "SetState",
                "Unknown"
            ]
        );

        let fetch = &steps[0];
        assert_eq!(
            fetch.kind,
            StepKind::Agent {
                agent_id: "http",
                capability_id: "http-request"
            }
        );
        assert_eq!((fetch.id(), fetch.name()), (Some("fetch"), Some("Fetch")));
        assert_eq!(fetch.max_retries(), Some(2));
        assert_eq!(fetch.retry_delay_ms(), Some(500));
        assert_eq!(fetch.durable(), Some(false));
        assert!(fetch.connection().is_some() && fetch.timeout_ms().is_some());
        assert!(matches!(fetch.input().unwrap().node, Expr::Map(_)));
        // An option the call does not give is not given a default here.
        assert_eq!(fetch.breakpoint(), None);

        let pause = &steps[1];
        assert!(matches!(pause.duration_ms().unwrap().node, Expr::Int(1500)));
        assert_eq!(pause.breakpoint(), Some(true));
        assert!(steps[2].log().is_some());
        assert_eq!(steps[3].kind, StepKind::Recorded(Recorded::Now));
        assert_eq!(
            steps[4].kind,
            StepKind::EmbedWorkflow {
                child_workflow_id: "pricing"
            }
        );
        assert!(steps[4].child_version().is_some());
        assert_eq!(steps[5].wait_mode(), Some("any"));
        assert!(steps[5].instance_ids().is_some());
        // A delay's length is not an agent call's, and so on.
        assert!(fetch.duration_ms().is_none() && fetch.log().is_none());
    }
}
