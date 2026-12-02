// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compiles a workflow with the Runtara Lisp compiler into the core module
//! that becomes a workflow component: one of the world every workflow's
//! logic has, composed and run as any workflow is.
//!
//! [`crate::lisp_module`] compiles the same workflow to a module a host
//! runs by answering its imports, which is how its tests run. Here the
//! module is linked with `runtara-lisp-component` instead: that runtime
//! module answers the engine's own effects itself, reaches the run's services
//! through `runtara:api`, and has the workflow's entry.
//!
//! This is the first stage of that route (`docs/lisp-module.md`): a workflow
//! that calls an agent, suspends, or runs calls that overlap is refused, and
//! says which.

use std::collections::HashMap;

use runtara_compiler::workflow::{Role, compile_kernel_keeping};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp_forms::{GExpr, lower_workflow_with};

use crate::lisp_declarations::{CORE_NAMESPACE, effect_declarations};
use crate::lisp_module::CompiledLispModule;

/// The file name of the runtime module among the staged components.
pub const RUNTIME_MODULE_FILE: &str = "runtara_lisp_component.wasm";

/// What a refusal starts with, so a caller can tell one from another error.
pub const NOT_YET: &str = "a workflow compiled to a component by the module lowering cannot yet";

/// The exports of the runtime module a compiled workflow keeps: its entry,
/// the entry's post-return, and the allocator values are lowered with.
fn kept_exports() -> [String; 3] {
    let entry = runtara_wit::workflow::ENTRY;
    [
        format!("{entry}#invoke"),
        format!("cabi_post_{entry}#invoke"),
        "cabi_realloc".to_string(),
    ]
}

/// Compile `source` against Runtara's runtime module for a component.
/// `children` is the source of each workflow it may run in place, by id.
///
/// The module exports the workflow's entry and imports `runtara:api` and
/// nothing else: [`crate::direct_wasm::compose_lisp_component`] makes the
/// artifact of it.
pub fn compile_lisp_component_module(
    source: &str,
    children: &HashMap<String, String>,
    catalog: &AgentCatalog,
    runtime_module: &[u8],
) -> Result<CompiledLispModule, String> {
    // No effect is declared as one that can be started: nothing overlaps.
    let declarations = effect_declarations(catalog, false);
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    let workflow = runtara_lisp::parse_workflow(source).map_err(|d| format!("parse error: {d}"))?;
    let body = lower_workflow_with(&workflow, &declarations, &forms).map_err(|e| e.to_string())?;

    let mut refused = Vec::new();
    let mut overlaps = false;
    body.walk(&mut |expr| {
        overlaps |= matches!(
            expr,
            GExpr::Parallel { .. } | GExpr::Each { overlap: true, .. }
        );
    });
    if overlaps {
        refused.push(
            "run calls that overlap (a future, or a mapping form with `:parallelism`)".to_string(),
        );
    }

    let kept = kept_exports();
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    let compiled = compile_kernel_keeping(&body, source, &declarations, runtime_module, &kept)
        .map_err(|e| e.to_string())?;

    // What the runtime module does not answer would be an import of the
    // module, and nothing would satisfy it.
    let mut agents = Vec::new();
    for import in &compiled.description.imports {
        let Some(effect) = &import.effect else {
            continue;
        };
        if !matches!(import.role, Role::Call | Role::Start) {
            continue;
        }
        if effect.namespace() != CORE_NAMESPACE {
            agents.push(format!("`{effect}`"));
        } else if declarations
            .get(effect.namespace(), effect.member())
            .is_some_and(|declared| declared.may_suspend)
        {
            refused.push(format!("use `{effect}`, which suspends the run"));
        } else {
            refused.push(format!("use `{effect}`"));
        }
    }
    if !agents.is_empty() {
        agents.sort();
        agents.dedup();
        // An agent call is retried with a delay between its attempts
        // (`lisp_forms`): that delay is the call's, and is not named apart.
        refused.retain(|what| !what.starts_with(&format!("use `{CORE_NAMESPACE}/delay`")));
        refused.insert(0, format!("call an agent ({})", agents.join(", ")));
    }
    if !refused.is_empty() {
        return Err(format!("{NOT_YET} {}", refused.join("; ")));
    }

    let description = compiled.description.to_json();
    Ok(CompiledLispModule {
        module: compiled.module,
        description,
        fingerprint: compiled.description.fingerprint,
    })
}
