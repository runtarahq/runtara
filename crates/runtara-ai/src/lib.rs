// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! AI/LLM integration for runtara workflows.
//!
//! This crate provides synchronous and cooperative async completion APIs:
//! - `CompletionModel` trait and request builder
//! - Message types (user, assistant, tool calls, tool results)
//! - `OneOrMany<T>` non-empty collection
//! - Provider implementations (OpenAI-compatible)
//! - Provider dispatch (connection → CompletionModel)
//! - Shared types for conversation history, tool call logs, and usage tracking

pub mod completion;
#[cfg(all(test, feature = "completion"))]
mod conformance;
pub mod defaults;
#[cfg(feature = "completion")]
pub(crate) mod documents;
pub mod features;
pub mod message;
pub mod one_or_many;
pub mod orchestration;
pub mod provider;
pub mod providers;
#[cfg(all(test, feature = "completion"))]
mod settings_tests;
pub mod types;

// Re-export key types at crate root for convenience.
pub use completion::{
    CompletionError, CompletionModel, CompletionRequest, CompletionResponse, Pieces, Reasoning,
    ReasoningEffort, RequestSettings, StopReason, ToolChoice, Usage,
};
pub use message::{AssistantContent, Message, UserContent};
pub use one_or_many::OneOrMany;
pub use orchestration::CompletionInvokeRequest;
#[cfg(feature = "completion")]
pub use orchestration::{
    CompletionFailure, run_completion, run_completion_async, run_completion_streamed,
};
