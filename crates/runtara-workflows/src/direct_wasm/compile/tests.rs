// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Structural tests for the direct workflow compiler.
//!
//! The emitter writes raw Wasm bytes, so these tests build fixture graphs, run
//! them through manifest/plan/emit, and parse the result back with `wasmparser`
//! to assert structure rather than behaviour: the expected host/stdlib/agent
//! imports are present, calls appear in the right order and position (e.g. a
//! breakpoint check before its import), the manifest/support/ABI custom sections
//! are embedded, the workflow entry is exported, and each supported graph shape
//! lowers at all. They are the fast safety net that catches a malformed module without
//! executing it — observable runtime parity with the generated compiler is the job
//! of the separate A/B integration suite under `tests/`.

use super::*;

#[test]
fn omit_runtime_env_lever_defaults_off() {
    // Workflow-as-agent's compile lever: opt-in, truthy-only. This parser used
    // to be shared with the store-freeing durable-sleep gate, which meant a
    // change to one gate's semantics silently moved the other; it now stands
    // alone precisely so that cannot happen again.
    assert!(!super::omit_runtime_from_raw(None));
    assert!(!super::omit_runtime_from_raw(Some("")));
    assert!(!super::omit_runtime_from_raw(Some("0")));
    assert!(!super::omit_runtime_from_raw(Some("yes")));
    assert!(super::omit_runtime_from_raw(Some("1")));
    assert!(super::omit_runtime_from_raw(Some("true")));
}

#[test]
fn generated_workflow_slugs_are_wit_valid_packages() {
    // The slug plan allows leading digits (decision 3) on the premise that
    // wit-parser accepts digit-led words in
    // package names. This asserts that premise against the REAL parser via
    // the same `runtara_wit::agent_package` generator the composition path uses — if a
    // wit-parser upgrade tightens the grammar, this fails here instead of as
    // an opaque compile error on a user's workflow.
    for name in ["2FA Sync", "My 2nd Flow", "Order Sync", "", "123 steps"] {
        let slug = runtara_dsl::agent_meta::generate_workflow_slug(
            name,
            "a1b2c3d4-e5f6-7890-abcd-ef0123456789",
        );
        runtara_dsl::agent_meta::validate_workflow_slug(&slug)
            .unwrap_or_else(|e| panic!("slug {slug:?} from {name:?} invalid: {e}"));
        let wit = runtara_wit::agent_package(&slug, runtara_wit::AgentShape::default());
        let mut resolve: Resolve = runtara_wit::resolve().expect("runtara WIT resolves");
        resolve
            .push_str(format!("runtara-agent-{slug}.wit"), &wit)
            .unwrap_or_else(|e| panic!("slug {slug:?} (from name {name:?}) is not WIT-valid: {e}"));
        // A parent calling it composes it through a WAC document, whose
        // grammar is stricter than WIT's: every word must start with a letter.
        let wac =
            super::super::component::emit_direct_component_artifacts(std::slice::from_ref(&slug))
                .wac_source;
        wac_parser::Document::parse(&wac).unwrap_or_else(|e| {
            panic!("slug {slug:?} (from name {name:?}) does not compose: {e}\n{wac}")
        });
    }
}

// ── Parallel Split (Phase 3) ──────────────────────

/// The ABI must be part of image cache identity.
///
/// It decides which entry interface an artifact exports. A release that changed the default ABI once left
/// this tag untouched, so every already-compiled workflow kept an artifact
/// of the wrong shape: launches hung with no steps and no error, held their
/// run permits until the execution timeout, and asking the server to
/// recompile returned success without rebuilding anything.
#[test]
fn abi_is_part_of_the_lowering_tag() {
    use super::super::component::WorkflowRole;
    let invoke = super::workflow_abi_tag(WorkflowRole::Root);
    let agent = super::workflow_abi_tag(WorkflowRole::PublishedAgent);
    assert_ne!(
        invoke, agent,
        "invoke and agent artifacts are not interchangeable"
    );

    let tag = super::direct_lowering_tag();
    assert!(
        tag.contains("abi=invoke-v5"),
        "the tag must name the ABI, or changing it cannot invalidate a cached image: {tag}"
    );
    assert!(
        tag.contains("cooperative-waits=shared-v24"),
        "recompilation must preserve breakpoint checkpoint signals: {tag}"
    );
    assert!(tag.contains("agent-composition=standard-v1"));
    assert!(tag.contains("parent-cancel=callback-v2"));
    assert!(tag.contains("loop-cooperation=v1"));
    assert!(tag.contains("retry-cooperation=v4"));
    assert!(tag.contains("structured-agent-errors=v1"));
    assert!(tag.contains("plain-child-errors=v1"));
    assert!(
        tag.contains("on-signal-remap=v1"),
        "cached artifacts must pick up the stdlib that remaps a spoofed `__rt_on_signal__`: {tag}"
    );
    assert!(
        tag.contains("wide-result-errors=v1"),
        "cached artifacts must pick up the corrected error-string offsets of wide results: {tag}"
    );
    assert!(
        tag.contains("durable-delay-parking=v1"),
        "the tag must retire cached artifacts whose short durable delays could block: {tag}"
    );
}

/// The lowering of a Lisp workflow is part of image cache identity: an
/// artifact made by the Runtara Lisp compiler is never served where the way
/// in use is asked for, nor the other way round. The way in use adds nothing
/// to the tag, so turning the switch off again finds the images it had.
#[test]
fn the_lisp_lowering_is_part_of_the_lowering_tag() {
    use crate::lisp_module::LispLowering;
    let manifest = LispLowering::Manifest.scope(super::direct_lowering_tag);
    let module = LispLowering::Module.scope(super::direct_lowering_tag);
    assert_ne!(manifest, module);
    assert!(!manifest.contains("lisp-lowering"), "{manifest}");
    assert_eq!(module, format!("{manifest},lisp-lowering=module-v6"));
}

/// The runtime-omit lever is opt-in, and stays that way now that the
/// store-freeing gate it once shared a parser with is gone.
#[test]
fn runtime_omit_stays_opt_in() {
    assert!(!super::omit_runtime_from_raw(None));
    assert!(!super::omit_runtime_from_raw(Some("yes")));
    assert!(!super::omit_runtime_from_raw(Some("on")));
    assert!(super::omit_runtime_from_raw(Some("1")));
    assert!(super::omit_runtime_from_raw(Some("true")));
}
