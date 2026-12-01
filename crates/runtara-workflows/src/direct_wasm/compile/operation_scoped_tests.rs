// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hermetic compiler classification of operation-scoped (suspending or
//! control) Agent sites: the `check_sites` backstops, byte-identical
//! manifests without such sites, and the serialized parallel windows.
use super::*;

/// (c) The offsets the emitter reads from an `invoke` result are the
/// canonical layout of the WIT.
#[test]
fn the_emitted_result_offsets_match_the_wit_layout() {
    use wit_parser::{Int, Resolve, SizeAlign, Type, TypeDefKind};
    let mut resolve: Resolve = runtara_wit::resolve().unwrap();
    let package = resolve
        .push_str(
            "probe.wit",
            &runtara_wit::agent_package("suspend-probe", Default::default()),
        )
        .unwrap();
    let mut sizes = SizeAlign::default();
    sizes.fill(&resolve);
    let at = |offset: wit_parser::ArchitectureSize| offset.size_wasm32() as u64;
    let interfaces = &resolve.packages[package].interfaces;
    let invoke = |interface: &str| &resolve.interfaces[interfaces[interface]].functions["invoke"];

    let variant = |ty: &Type| match ty {
        Type::Id(id) => match &resolve.types[*id].kind {
            TypeDefKind::Variant(variant) => variant.clone(),
            TypeDefKind::Type(Type::Id(inner)) => match &resolve.types[*inner].kind {
                TypeDefKind::Variant(variant) => variant.clone(),
                other => panic!("not a variant: {other:?}"),
            },
            other => panic!("not a variant: {other:?}"),
        },
        other => panic!("not a variant: {other:?}"),
    };
    let Some(Type::Id(result)) = invoke("capabilities").result else {
        panic!("capabilities.invoke returns a result");
    };
    let TypeDefKind::Result(result) = &resolve.types[result].kind else {
        panic!("capabilities.invoke returns a result");
    };
    let result_payload =
        at(sizes.payload_offset(Int::U8, [result.ok.as_ref(), result.err.as_ref()]));
    let outcome_ty = result.ok.expect("an outcome ok arm");
    let outcome = variant(&outcome_ty);
    let outcome_payload = at(sizes.payload_offset(
        outcome.tag(),
        outcome.cases.iter().map(|case| case.ty.as_ref()),
    ));
    assert_eq!(result_payload, DIRECT_AGENT_RESULT_OK_PTR_OFFSET);
    assert_eq!(
        result_payload,
        agent_suspend::OUTCOME_DISCRIMINANT_OFFSET,
        "outcome's discriminant sits at the result payload"
    );
    assert_eq!(
        result_payload + outcome_payload,
        agent_suspend::COMPLETED_PTR_OFFSET
    );
    assert_eq!(
        agent_suspend::COMPLETED_LEN_OFFSET,
        agent_suspend::COMPLETED_PTR_OFFSET + 4
    );

    let Some(Type::Id(suspension)) = outcome.cases[1].ty else {
        panic!("suspended carries the suspension record");
    };
    let suspension = match &resolve.types[suspension].kind {
        TypeDefKind::Record(record) => record.clone(),
        TypeDefKind::Type(Type::Id(inner)) => match &resolve.types[*inner].kind {
            TypeDefKind::Record(record) => record.clone(),
            other => panic!("not a record: {other:?}"),
        },
        other => panic!("not a record: {other:?}"),
    };
    let fields = sizes.field_offsets(suspension.fields.iter().map(|field| &field.ty));
    let base = result_payload + outcome_payload;
    assert_eq!(
        (suspension.fields[0].name.as_str(), base + at(fields[0].0)),
        ("wakes", agent_suspend::SUSPENDED_WAKES_PTR_OFFSET)
    );
    assert_eq!(
        (suspension.fields[1].name.as_str(), base + at(fields[1].0)),
        ("state", agent_suspend::SUSPENDED_STATE_PTR_OFFSET)
    );
    assert_eq!(
        agent_suspend::SUSPENDED_WAKES_LEN_OFFSET,
        agent_suspend::SUSPENDED_WAKES_PTR_OFFSET + 4
    );
    assert_eq!(
        agent_suspend::SUSPENDED_STATE_LEN_OFFSET,
        agent_suspend::SUSPENDED_STATE_PTR_OFFSET + 4
    );

    let Type::Id(wakes) = suspension.fields[0].ty else {
        panic!("wakes is a list");
    };
    let TypeDefKind::List(wake_ty) = &resolve.types[wakes].kind else {
        panic!("wakes is a list");
    };
    let wake = variant(wake_ty);
    assert_eq!(wake.cases[0].name, "at");
    assert_eq!(
        at(sizes.size(wake_ty)),
        agent_suspend::WAKE_SIZE as u64,
        "wake stride"
    );
    assert_eq!(
        at(sizes.payload_offset(wake.tag(), wake.cases.iter().map(|case| case.ty.as_ref()))),
        agent_suspend::WAKE_AT_VALUE_OFFSET
    );

    // The error arm is where the ordinary Agent error path reads it.
    assert_eq!(
        at(sizes.payload_offset(Int::U8, [result.ok.as_ref(), result.err.as_ref()])),
        DIRECT_AGENT_RESULT_ERR_CODE_PTR_OFFSET
    );
}
