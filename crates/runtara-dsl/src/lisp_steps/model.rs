// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's steps, as typed values.
//!
//! The language has one kind of call. What Runtara makes of each is one of
//! these: an agent call with its retries and its connection, a delay, a wait
//! with its schema and its handlers, the AI agent with its tools. They are
//! what the lowering, the canvas and the visual edits work on.
//!
//! [`super::read`] builds one from a call. Each is generic over the
//! expression its parts are: the surface tree's `Expr`, or the kernel's
//! `KExpr`.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use runtara_lisp::Spanned;
use runtara_lisp::ast::{Expr, LispSchemaField, Parallelism, SplitSyntax};
use serde::{Deserialize, Serialize};

use crate::{ErrorCategory, ErrorSeverity, WaitForInstancesMode};

/// Log level (aligned with `ErrorSeverity::Warning` using `"warning"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum LispLogLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
}

impl LispLogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub fn parse_keyword(kw: &str) -> Option<Self> {
        Some(match kw {
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// Child workflow version: `:latest` or a positive integer (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LispChildVersion {
    Latest,
    Specific(NonZeroU32),
}

/// Conversation compaction strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LispCompactionStrategy {
    Summarize,
    SlidingWindow,
}

impl LispCompactionStrategy {
    pub const fn as_keyword(self) -> &'static str {
        match self {
            Self::Summarize => "summarize",
            Self::SlidingWindow => "sliding-window",
        }
    }
}

/// Compaction config for `ai-agent` `:memory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispCompactionConfig {
    pub max_messages: Option<NonZeroU32>,
    pub strategy: Option<LispCompactionStrategy>,
}

/// Inline memory provider configuration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub struct LispAiMemory<E = Expr> {
    pub agent_id: String,
    pub connection: Option<Box<Spanned<E>>>,
    pub conversation_id: Box<Spanned<E>>,
    pub compaction: Option<LispCompactionConfig>,
}

/// Inline MCP server configuration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub struct LispAiMcpServer<E = Expr> {
    pub connection: Box<Spanned<E>>,
}

/// Inline tool declaration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub enum LispAiTool<E = Expr> {
    Agent {
        description: Option<String>,
        agent_id: String,
        capability_id: String,
        connection: Option<Box<Spanned<E>>>,
        fixed_inputs: BTreeMap<String, Spanned<E>>,
        max_retries: Option<u32>,
        retry_delay_ms: Option<u64>,
        timeout_ms: Option<Box<Spanned<E>>>,
    },
    EmbedWorkflow {
        description: Option<String>,
        child_workflow_id: String,
        child_version: LispChildVersion,
        fixed_inputs: BTreeMap<String, Spanned<E>>,
        max_retries: Option<u32>,
        retry_delay_ms: Option<u64>,
        timeout_ms: Option<Box<Spanned<E>>>,
    },
    WaitForSignal {
        description: Option<String>,
        timeout_ms: Option<Box<Spanned<E>>>,
        response_schema: BTreeMap<String, LispSchemaField>,
        action: Option<LispWaitForSignalAction<E>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub agent_id: String,
    pub capability_id: String,
    /// When authored via `:require` as `(alias/cap ...)` or `(ns/cap ...)`, remembers the prefix
    /// so `format_workflow` preserves qualified call syntax.
    pub invoke_alias: Option<String>,
    pub connection: Option<Box<Spanned<E>>>,
    pub input: BTreeMap<String, Spanned<E>>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiAgentExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub connection: Option<Box<Spanned<E>>>,
    pub system: Box<Spanned<E>>,
    pub user: Box<Spanned<E>>,
    pub model: Option<Box<Spanned<E>>>,
    pub temperature: Option<Box<Spanned<E>>>,
    pub max_tokens: Option<Box<Spanned<E>>>,
    pub max_iterations: Option<NonZeroU32>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub turn_timeout_ms: Option<u64>,
    pub output_schema: BTreeMap<String, LispSchemaField>,
    pub tools: BTreeMap<String, LispAiTool<E>>,
    pub memory: Option<LispAiMemory<E>>,
    pub mcp: BTreeMap<String, LispAiMcpServer<E>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EmbedWorkflowExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub child_workflow_id: String,
    pub child_version: LispChildVersion,
    /// When authored via `:require` as `(alias {:input ...})`, preserves call syntax on format.
    pub invoke_alias: Option<String>,
    pub input: BTreeMap<String, Spanned<E>>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DelayExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub duration_ms: Box<Spanned<E>>,
    pub breakpoint: Option<bool>,
}

/// What a journaled primitive records on first execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalKind {
    /// `(wf/now)`: epoch milliseconds from the persistence clock.
    Now,
    /// `(wf/rand)`: a double in `[0, 1)`.
    Rand,
    /// `(wf/rand-int n)`: a long in `[0, n)`.
    RandInt,
    /// `(wf/random-uuid)`: a v4 UUID string.
    RandomUuid,
}

impl JournalKind {
    /// Member name in `runtara.core` (`now`, `rand`, ...).
    pub const fn member(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Rand => "rand",
            Self::RandInt => "rand-int",
            Self::RandomUuid => "random-uuid",
        }
    }

    /// The form as written with the canonical alias (`wf/now`, ...).
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Now => "wf/now",
            Self::Rand => "wf/rand",
            Self::RandInt => "wf/rand-int",
            Self::RandomUuid => "wf/random-uuid",
        }
    }

    pub fn from_member(member: &str) -> Option<Self> {
        Some(match member {
            "now" => Self::Now,
            "rand" => Self::Rand,
            "rand-int" => Self::RandInt,
            "random-uuid" => Self::RandomUuid,
            _ => return None,
        })
    }

    /// The step's `kind` in the compiled graph.
    pub const fn step_kind(self) -> &'static str {
        match self {
            Self::Now => "now",
            _ => "random",
        }
    }
}

/// `(wf/now)`, `(wf/rand)`, `(wf/rand-int n)`, `(wf/random-uuid)`: a value
/// that differs between evaluations (clock, randomness), produced once,
/// checkpointed, and replayed on every later execution.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalExpr<E = Expr> {
    pub kind: JournalKind,
    pub id: Option<String>,
    pub name: Option<String>,
    /// `n` of `(wf/rand-int n)`; evaluated after the draw, purely.
    pub bound: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LispWaitForSignalAction<E = Expr> {
    pub key: Option<String>,
    pub correlation: BTreeMap<String, Spanned<E>>,
    pub context: BTreeMap<String, Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnWaitClause<E = Expr> {
    pub signal_var: Spanned<String>,
    pub body: Box<Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WaitForSignalExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    /// `:message`: what whoever answers is told, shown as the pending input's message.
    pub message: Option<Box<Spanned<E>>>,
    pub response_schema: BTreeMap<String, LispSchemaField>,
    pub action: Option<LispWaitForSignalAction<E>>,
    pub on_wait: Option<OnWaitClause<E>>,
    /// `:on-timeout`: what the wait gives when `:timeout-ms` passes with no answer, instead of
    /// failing with `WAIT_TIMEOUT`.
    pub on_timeout: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WaitForInstancesExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub instance_ids: Box<Spanned<E>>,
    pub mode: WaitForInstancesMode,
    pub deadline_ms: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetStateExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub values: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GetStateExpr {
    pub id: Option<String>,
    pub name: Option<String>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub level: LispLogLevel,
    pub message: Box<Spanned<E>>,
    pub context: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ErrorExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub category: ErrorCategory,
    pub code: String,
    pub message: Box<Spanned<E>>,
    pub severity: Option<ErrorSeverity>,
    pub context: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
}

// A mapping form and a loop, as Runtara's lowering takes them: with the
// options the language no longer has. Nothing written in the language sets
// them, so they are always empty; they stay while the lowering reads them.

#[derive(Debug, Clone, PartialEq)]
pub struct SplitExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub syntax: SplitSyntax,
    pub item_var: Spanned<String>,
    pub index_var: Option<Spanned<String>>,
    pub collection: Box<Spanned<E>>,
    pub parallelism: Option<Parallelism>,
    pub input_schema: BTreeMap<String, LispSchemaField>,
    pub output_schema: BTreeMap<String, LispSchemaField>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
    pub body: Box<Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhileExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub prev_var: Spanned<String>,
    pub index_var: Option<Spanned<String>>,
    pub condition: Box<Spanned<E>>,
    pub max_iterations: Option<NonZeroU32>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
    pub body: Box<Spanned<E>>,
}

/// A step that does something once and gives a value.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect<E = Expr> {
    Agent(AgentExpr<E>),
    AiAgent(AiAgentExpr<E>),
    EmbedWorkflow(EmbedWorkflowExpr<E>),
    SetState(SetStateExpr<E>),
    GetState(GetStateExpr),
    Journal(JournalExpr<E>),
    Log(LogExpr<E>),
    Fail(ErrorExpr<E>),
}

/// A step that suspends until something outside the run happens.
#[derive(Debug, Clone, PartialEq)]
pub enum Await<E = Expr> {
    Delay(DelayExpr<E>),
    WaitForSignal(WaitForSignalExpr<E>),
    WaitForInstances(WaitForInstancesExpr<E>),
}

/// A call, as the step Runtara makes of it.
#[derive(Debug, Clone, PartialEq)]
pub enum StepNode<E = Expr> {
    Effect(Effect<E>),
    Await(Await<E>),
}
