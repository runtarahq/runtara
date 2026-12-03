// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests of what identifies an artifact and of the names it is composed by.

/// A slug made from a workflow's name is an agent id: a package of WIT, and
/// a word of the composition document, whose grammar is stricter.
#[test]
fn generated_workflow_slugs_are_wit_valid_packages() {
    // The slug plan allows leading digits on the premise that wit-parser
    // accepts digit-led words in package names. This asserts that premise
    // against the real parser via the same `runtara_wit::agent_package`
    // generator the composition path uses: if a wit-parser upgrade tightens
    // the grammar, this fails here instead of as an opaque compile error on
    // a user's workflow.
    for name in ["2FA Sync", "My 2nd Flow", "Order Sync", "", "123 steps"] {
        let slug = runtara_dsl::agent_meta::generate_workflow_slug(
            name,
            "a1b2c3d4-e5f6-7890-abcd-ef0123456789",
        );
        runtara_dsl::agent_meta::validate_workflow_slug(&slug)
            .unwrap_or_else(|e| panic!("slug {slug:?} from {name:?} invalid: {e}"));
        let wit = runtara_wit::agent_package(&slug, runtara_wit::AgentShape::default());
        let mut resolve = runtara_wit::resolve().expect("runtara WIT resolves");
        resolve
            .push_str(format!("runtara-agent-{slug}.wit"), &wit)
            .unwrap_or_else(|e| panic!("slug {slug:?} (from name {name:?}) is not WIT-valid: {e}"));
        let wac =
            super::super::component::workflow_wac(std::slice::from_ref(&slug), &Default::default());
        wac_parser::Document::parse(&wac).unwrap_or_else(|e| {
            panic!("slug {slug:?} (from name {name:?}) does not compose: {e}\n{wac}")
        });
    }
}

/// The ABI and the runtime module's epoch are part of image cache identity.
///
/// The ABI decides which entry interface an artifact exports. A release that
/// changed it once left this tag untouched, so every already-compiled
/// workflow kept an artifact of the wrong shape: launches hung with no steps
/// and no error, and asking the server to recompile returned success without
/// rebuilding anything.
#[test]
fn the_abi_and_the_runtime_module_s_epoch_are_the_lowering_tag() {
    assert_eq!(
        super::direct_lowering_tag(),
        format!(
            "abi=invoke-v{},lisp-lowering=module-v8",
            super::DIRECT_WORKFLOW_INVOKE_ABI_VERSION
        )
    );
}
