// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Library core for `runtara-lisp`: warm `DirectStdlibMode::Linked` WASM REPL
//! executor, interactive REPL session, and unified Lisp workflow runner/compiler.

pub mod repl;
pub mod wasm_repl;

pub use repl::ReplSession;
pub use wasm_repl::{WasmReplEvalOutput, WasmReplExecutor, read_child_lisp_sources};
