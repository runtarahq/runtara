// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The general kernel ([`general`]), which is all the compiler understands; the lowering of
//! a workflow into it ([`lower`]); and the way in for an embedder's own forms ([`forms`]).

pub mod forms;
pub mod general;
pub mod lower;

pub use forms::{Arg, FormCall, Forms, NoForms};
pub use general::{
    EffectCall, FailPlace, GBinding, GExpr, GPattern, Handler, IdFrom, ParallelBody, Step,
};
pub use lower::{LowerError, lower_workflow, lower_workflow_with};
