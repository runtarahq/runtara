// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Journal step lowering: `wf/now`, `wf/rand`, `wf/rand-int`, `wf/random-uuid`.
//!
//! A journal step records a value that differs between evaluations once and
//! replays it afterwards:
//!
//! - `now`: the persistence clock (`runtime.now-ms`, the clock `wf/delay`
//!   uses for deadlines), as a JSON integer of epoch milliseconds;
//! - `random`: 128 bits from `wasi:random/random.get-random-u64` (two draws),
//!   as a JSON string of 32 lowercase hex digits.
//!
//! The key is the stdlib's loop-scoped durable key for the step
//! (`stdlib.state-key`), so every iteration of a split or while records its
//! own value. Where the run can replay, the first execution checkpoints the
//! JSON and every later one reads it back; the value is then stored as the
//! step's outputs (`stdlib.state-output`). Turning the raw value into what the
//! workflow sees (a double, a bounded long, a UUID) is a pure derivation in
//! the stdlib's expression evaluator, so replay recomputes it identically.
//!
//! The fresh value's bytes are bump-allocated on the module heap: the
//! reserved low-memory scratch is fully used by results and wait events.

use wasm_encoder::{BlockType, Function as WasmFunction, Instruction, MemArg};

use super::abi::{
    emit_call_wide_result, emit_retptr_error_or_return, emit_retptr_error_or_step_fail,
    load_retptr_list, push_retptr_arg, push_retptr_i64_load, push_segment_args,
    return_if_retptr_error,
};
use super::checkpoint::{emit_checkpoint_lookup, emit_checkpoint_save};
use super::debug::{emit_step_breakpoint, emit_step_debug_event};
use super::dispatcher::emit_run_plan_mapping;
use super::mapping::emit_build_source;
use super::{
    DIRECT_AGENT_RATE_LIMITED_LOCAL, DIRECT_AGENT_RETRY_ERROR_LEN_LOCAL,
    DIRECT_AGENT_RETRY_ERROR_PTR_LOCAL, DIRECT_AGENT_RETRY_SLEEP_MS_LOCAL,
    DIRECT_AGENT_RETRY_SLEEP_TAG_LOCAL, DIRECT_AGENT_RETRYABLE_LOCAL, DIRECT_RET_U64_OK_OFFSET,
    DirectCoreFunctionIndices, DirectCoreStaticData, DirectDataSegment, DirectFailureTarget,
    DirectHandledTarget, DirectRunPlan, DirectVariables,
};

// The step's scratch locals, borrowed from the agent-retry set (a journal step
// never runs inside an agent retry): the checkpoint key pair, the value being
// written (i64), the write cursor, the buffer start and a nibble.
const KEY_PTR: u32 = DIRECT_AGENT_RETRY_ERROR_PTR_LOCAL;
const KEY_LEN: u32 = DIRECT_AGENT_RETRY_ERROR_LEN_LOCAL;
const VALUE: u32 = DIRECT_AGENT_RETRY_SLEEP_MS_LOCAL;
const CURSOR: u32 = DIRECT_AGENT_RETRY_SLEEP_TAG_LOCAL;
const BUFFER: u32 = DIRECT_AGENT_RETRYABLE_LOCAL;
const NIBBLE: u32 = DIRECT_AGENT_RATE_LIMITED_LOCAL;

/// Bytes allocated for a fresh value: 20 decimal digits, or 32 hex digits and
/// two quotes.
const BUFFER_BYTES: i32 = 40;
const WASM_PAGE_SIZE: i32 = 65_536;

fn byte_store() -> Instruction<'static> {
    Instruction::I32Store8(MemArg {
        offset: 0,
        align: 0,
        memory_index: 0,
    })
}

/// The journal step being lowered.
pub(super) struct JournalStep<'a> {
    pub(super) step_id: &'a str,
    pub(super) random: bool,
    pub(super) checkpoint: bool,
    pub(super) breakpoint: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_journal_plan(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    track_events: bool,
    variables: DirectVariables<'_>,
    step: JournalStep<'_>,
    next_plan: &DirectRunPlan,
    data_ptr_local: u32,
    data_len_local: u32,
    steps_ptr_local: u32,
    steps_len_local: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    workflow_log_kind: &DirectDataSegment,
    workflow_error_kind: &DirectDataSegment,
    failure_target: Option<DirectFailureTarget>,
    handled_target: Option<DirectHandledTarget>,
) {
    let step_id = step.step_id;
    let step_id_segment = static_data
        .step_id(step_id)
        .expect("run plan step ids are present in static data");

    emit_step_breakpoint(
        body,
        indices,
        static_data,
        step.breakpoint,
        step_id,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
        route_ptr_local,
        route_len_local,
    );
    emit_step_debug_event(
        body,
        indices,
        static_data,
        track_events,
        true,
        step_id,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
    );

    if step.checkpoint {
        // key = stdlib.state-key(step, source, local = false)
        push_segment_args(body, step_id_segment);
        body.instruction(&Instruction::LocalGet(source_ptr_local));
        body.instruction(&Instruction::LocalGet(source_len_local));
        body.instruction(&Instruction::I32Const(0));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_state_key));
        emit_retptr_error_or_step_fail(
            body,
            indices,
            static_data,
            track_events,
            failure_target,
            step_id,
            source_ptr_local,
            source_len_local,
            route_ptr_local,
            route_len_local,
            output_ptr_local,
            output_len_local,
        );
        load_retptr_list(body, KEY_PTR, KEY_LEN);
        emit_checkpoint_lookup(
            body,
            indices,
            KEY_PTR,
            KEY_LEN,
            output_ptr_local,
            output_len_local,
        );
        body.instruction(&Instruction::Else);
    }

    emit_bump_alloc(body);
    if step.random {
        let random = indices
            .random_u64
            .expect("a workflow with a random Journal step imports wasi:random");
        // `"` + 16 hex digits + 16 hex digits + `"`
        body.instruction(&Instruction::LocalGet(BUFFER));
        body.instruction(&Instruction::I32Const(i32::from(b'"')));
        body.instruction(&byte_store());
        for half in 0..2 {
            body.instruction(&Instruction::Call(random));
            body.instruction(&Instruction::LocalSet(VALUE));
            emit_hex_u64(body, 1 + 16 * half);
        }
        body.instruction(&Instruction::LocalGet(BUFFER));
        body.instruction(&Instruction::I32Const(i32::from(b'"')));
        body.instruction(&Instruction::I32Store8(MemArg {
            offset: 33,
            align: 0,
            memory_index: 0,
        }));
        body.instruction(&Instruction::LocalGet(BUFFER));
        body.instruction(&Instruction::LocalSet(output_ptr_local));
        body.instruction(&Instruction::I32Const(34));
        body.instruction(&Instruction::LocalSet(output_len_local));
    } else {
        push_retptr_arg(body);
        emit_call_wide_result(body, indices.runtime_now_ms);
        return_if_retptr_error(body, indices);
        push_retptr_i64_load(body, DIRECT_RET_U64_OK_OFFSET);
        body.instruction(&Instruction::LocalSet(VALUE));
        emit_decimal_u64(body, output_ptr_local, output_len_local);
    }

    if step.checkpoint {
        emit_checkpoint_save(
            body,
            indices,
            KEY_PTR,
            KEY_LEN,
            output_ptr_local,
            output_len_local,
        );
        body.instruction(&Instruction::End);
    }

    // steps = stdlib.state-output(step, value, source)
    push_segment_args(body, step_id_segment);
    body.instruction(&Instruction::LocalGet(output_ptr_local));
    body.instruction(&Instruction::LocalGet(output_len_local));
    body.instruction(&Instruction::LocalGet(source_ptr_local));
    body.instruction(&Instruction::LocalGet(source_len_local));
    push_retptr_arg(body);
    body.instruction(&Instruction::Call(indices.stdlib_state_output));
    emit_retptr_error_or_return(
        body,
        indices,
        failure_target,
        output_ptr_local,
        output_len_local,
    );
    load_retptr_list(body, steps_ptr_local, steps_len_local);

    emit_build_source(
        body,
        indices,
        variables,
        data_ptr_local,
        data_len_local,
        steps_ptr_local,
        steps_len_local,
        source_ptr_local,
        source_len_local,
        failure_target,
    );
    emit_step_debug_event(
        body,
        indices,
        static_data,
        track_events,
        false,
        step_id,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
    );
    emit_run_plan_mapping(
        body,
        indices,
        static_data,
        track_events,
        variables,
        next_plan,
        data_ptr_local,
        data_len_local,
        steps_ptr_local,
        steps_len_local,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
        route_ptr_local,
        route_len_local,
        workflow_log_kind,
        workflow_error_kind,
        failure_target,
        handled_target,
    );
}

/// `BUFFER = heap; heap += BUFFER_BYTES`, growing memory by a page when the
/// new top passes its end (the module's realloc does the same).
fn emit_bump_alloc(body: &mut WasmFunction) {
    body.instruction(&Instruction::GlobalGet(0));
    body.instruction(&Instruction::LocalTee(BUFFER));
    body.instruction(&Instruction::I32Const(BUFFER_BYTES));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalTee(CURSOR));
    body.instruction(&Instruction::GlobalSet(0));
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::MemorySize(0));
    body.instruction(&Instruction::I32Const(WASM_PAGE_SIZE));
    body.instruction(&Instruction::I32Mul);
    body.instruction(&Instruction::I32GtU);
    body.instruction(&Instruction::If(BlockType::Empty));
    body.instruction(&Instruction::I32Const(1));
    body.instruction(&Instruction::MemoryGrow(0));
    body.instruction(&Instruction::Drop);
    body.instruction(&Instruction::End);
}

/// Write `VALUE` as 16 lowercase hex digits at `BUFFER + at`.
fn emit_hex_u64(body: &mut WasmFunction, at: i32) {
    // CURSOR = BUFFER + at + 16; write backwards to BUFFER + at.
    body.instruction(&Instruction::LocalGet(BUFFER));
    body.instruction(&Instruction::I32Const(at + 16));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalSet(CURSOR));
    body.instruction(&Instruction::Loop(BlockType::Empty));
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::I32Const(1));
    body.instruction(&Instruction::I32Sub);
    body.instruction(&Instruction::LocalTee(CURSOR));
    // nibble = VALUE & 15; digit = nibble < 10 ? '0' + nibble : 'a' - 10 + nibble
    body.instruction(&Instruction::LocalGet(VALUE));
    body.instruction(&Instruction::I64Const(15));
    body.instruction(&Instruction::I64And);
    body.instruction(&Instruction::I32WrapI64);
    body.instruction(&Instruction::LocalTee(NIBBLE));
    body.instruction(&Instruction::I32Const(i32::from(b'0')));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalGet(NIBBLE));
    body.instruction(&Instruction::I32Const(i32::from(b'a') - 10));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalGet(NIBBLE));
    body.instruction(&Instruction::I32Const(10));
    body.instruction(&Instruction::I32LtU);
    body.instruction(&Instruction::Select);
    body.instruction(&byte_store());
    body.instruction(&Instruction::LocalGet(VALUE));
    body.instruction(&Instruction::I64Const(4));
    body.instruction(&Instruction::I64ShrU);
    body.instruction(&Instruction::LocalSet(VALUE));
    // continue while CURSOR > BUFFER + at
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::LocalGet(BUFFER));
    body.instruction(&Instruction::I32Const(at));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::I32GtU);
    body.instruction(&Instruction::BrIf(0));
    body.instruction(&Instruction::End);
}

/// Write `VALUE` (unsigned) as decimal digits ending at `BUFFER +
/// BUFFER_BYTES`, and point the output pair at them.
fn emit_decimal_u64(body: &mut WasmFunction, output_ptr_local: u32, output_len_local: u32) {
    body.instruction(&Instruction::LocalGet(BUFFER));
    body.instruction(&Instruction::I32Const(BUFFER_BYTES));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalSet(CURSOR));
    body.instruction(&Instruction::Loop(BlockType::Empty));
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::I32Const(1));
    body.instruction(&Instruction::I32Sub);
    body.instruction(&Instruction::LocalTee(CURSOR));
    body.instruction(&Instruction::LocalGet(VALUE));
    body.instruction(&Instruction::I64Const(10));
    body.instruction(&Instruction::I64RemU);
    body.instruction(&Instruction::I32WrapI64);
    body.instruction(&Instruction::I32Const(i32::from(b'0')));
    body.instruction(&Instruction::I32Add);
    body.instruction(&byte_store());
    body.instruction(&Instruction::LocalGet(VALUE));
    body.instruction(&Instruction::I64Const(10));
    body.instruction(&Instruction::I64DivU);
    body.instruction(&Instruction::LocalTee(VALUE));
    body.instruction(&Instruction::I64Const(0));
    body.instruction(&Instruction::I64Ne);
    body.instruction(&Instruction::BrIf(0));
    body.instruction(&Instruction::End);
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::LocalSet(output_ptr_local));
    body.instruction(&Instruction::LocalGet(BUFFER));
    body.instruction(&Instruction::I32Const(BUFFER_BYTES));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalGet(CURSOR));
    body.instruction(&Instruction::I32Sub);
    body.instruction(&Instruction::LocalSet(output_len_local));
}
