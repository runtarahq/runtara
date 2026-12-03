// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a step of a workflow graph is called, and whether it stops a
//! debugged run: the two things the graph's validation asks of a step
//! whatever its kind.

use runtara_dsl::Step;

pub(crate) fn step_has_breakpoint(step: &Step) -> bool {
    match step {
        Step::Finish(step) => step.breakpoint.unwrap_or(false),
        Step::Agent(step) => step.breakpoint.unwrap_or(false),
        Step::Conditional(step) => step.breakpoint.unwrap_or(false),
        Step::Split(step) => step.breakpoint.unwrap_or(false),
        Step::Switch(step) => step.breakpoint.unwrap_or(false),
        Step::EmbedWorkflow(step) => step.breakpoint.unwrap_or(false),
        Step::While(step) => step.breakpoint.unwrap_or(false),
        Step::Log(step) => step.breakpoint.unwrap_or(false),
        Step::Error(step) => step.breakpoint.unwrap_or(false),
        Step::Filter(step) => step.breakpoint.unwrap_or(false),
        Step::GroupBy(step) => step.breakpoint.unwrap_or(false),
        Step::Delay(step) => step.breakpoint.unwrap_or(false),
        Step::WaitForSignal(step) => step.breakpoint.unwrap_or(false),
        Step::WaitForInstances(step) => step.breakpoint.unwrap_or(false),
        Step::SetState(step) => step.breakpoint.unwrap_or(false),
        Step::GetState(step) => step.breakpoint.unwrap_or(false),
        Step::AiAgent(step) => step.breakpoint.unwrap_or(false),
    }
}

pub(crate) fn step_type_name(step: &Step) -> &'static str {
    match step {
        Step::Finish(_) => "Finish",
        Step::Agent(_) => "Agent",
        Step::Conditional(_) => "Conditional",
        Step::Split(_) => "Split",
        Step::Switch(_) => "Switch",
        Step::EmbedWorkflow(_) => "EmbedWorkflow",
        Step::While(_) => "While",
        Step::Log(_) => "Log",
        Step::Error(_) => "Error",
        Step::Filter(_) => "Filter",
        Step::GroupBy(_) => "GroupBy",
        Step::Delay(_) => "Delay",
        Step::WaitForSignal(_) => "WaitForSignal",
        Step::WaitForInstances(_) => "WaitForInstances",
        Step::SetState(_) => "SetState",
        Step::GetState(_) => "GetState",
        Step::AiAgent(_) => "AiAgent",
    }
}
