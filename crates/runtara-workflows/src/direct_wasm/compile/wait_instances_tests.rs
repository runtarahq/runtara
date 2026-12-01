// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hermetic compiler coverage of WaitForInstances: the placement backstops,
//! the `runtara:workflow/waits` import only where a step needs it, the plan
//! classification, and the result offsets the lowering reads.

/// The offsets the lowering reads from `stdlib.wait-instances-state` are the
/// canonical layout of the WIT.
#[test]
fn the_progress_offsets_match_the_wit_layout() {
    use wit_parser::{Int, Resolve, SizeAlign, Type, TypeDefKind};
    let resolve: Resolve = runtara_wit::resolve().unwrap();
    let stdlib = runtara_package(&resolve, runtara_wit::stdlib::PACKAGE);
    let mut sizes = SizeAlign::default();
    sizes.fill(&resolve);
    let json = &resolve.interfaces[resolve.packages[stdlib].interfaces["json"]];
    let Some(Type::Id(result)) = json.functions["wait-instances-state"].result else {
        panic!("wait-instances-state returns a result");
    };
    let TypeDefKind::Result(result) = &resolve.types[result].kind else {
        panic!("wait-instances-state returns a result");
    };
    let payload = sizes
        .payload_offset(Int::U8, [result.ok.as_ref(), result.err.as_ref()])
        .size_wasm32() as u64;
    let Some(Type::Id(record)) = result.ok else {
        panic!("a record ok arm");
    };
    let TypeDefKind::Record(record) = &resolve.types[record].kind else {
        panic!("a record ok arm");
    };
    let fields = sizes.field_offsets(record.fields.iter().map(|field| &field.ty));
    let offset = |name: &str| {
        let index = record
            .fields
            .iter()
            .position(|field| field.name == name)
            .unwrap();
        payload + fields[index].0.size_wasm32() as u64
    };
    assert_eq!(
        offset("pending"),
        super::wait_instances::PROGRESS_PENDING_OFFSET
    );
    let deadline = offset("deadline-ms");
    assert_eq!(
        deadline,
        super::wait_instances::PROGRESS_DEADLINE_TAG_OFFSET
    );
    // option<u64>: the value follows the tag at its 8-byte alignment.
    assert_eq!(
        deadline + 8,
        super::wait_instances::PROGRESS_DEADLINE_VALUE_OFFSET
    );
    assert_eq!(
        payload,
        super::abi::RETPTR_WIDE_ERR_PTR_OFFSET,
        "an 8-aligned ok arm: the call site moves its error string"
    );
}

fn runtara_package(resolve: &wit_parser::Resolve, name: &str) -> wit_parser::PackageId {
    resolve
        .packages
        .iter()
        .find(|(_, package)| package.name.to_string() == name)
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("{name} is in the resolve"))
}
