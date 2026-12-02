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
//! An agent is a component of its own. The module imports the `invoke` of
//! each agent the workflow calls, and the composition wires each import to
//! its agent. The runtime module is built once and knows no agent: every
//! agent's call goes to its one function `runtara_effect.agent`, handed the
//! import to call ([`component_effect_declarations`]).
//!
//! What this route cannot compile yet (`docs/lisp-module.md`) is refused, and
//! says which: an agent that suspends, and a workflow published as an agent.
//! The calls of parallel bodies are made one after another: no effect is
//! declared with a `start` import.

use std::collections::{BTreeMap, HashMap};

use runtara_compiler::workflow::{Role, compile_kernel_keeping};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp::ImportName;
use runtara_lisp_forms::lower_workflow_with;

use crate::lisp_declarations::{CORE_NAMESPACE, component_effect_declarations};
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

/// The interface an agent's component exports, which the module imports
/// `invoke` from: `runtara:agent-<id>/capabilities@<version>`.
fn agent_interface(component_id: &str) -> String {
    format!(
        "runtara:agent-{component_id}/{}@{}",
        runtara_wit::CAPABILITIES_INTERFACE,
        runtara_wit::VERSION
    )
}

/// A workflow compiled to the module that becomes a component.
#[derive(Debug, Clone)]
pub struct CompiledLispComponent {
    /// The module, its description and its fingerprint.
    pub compiled: CompiledLispModule,
    /// The agents the module imports, by component id, in the order of its
    /// imports: each is composed in.
    pub agents: Vec<String>,
    /// The steps at which the run may suspend, each by its id and its kind.
    pub suspends_at: Vec<(String, String)>,
}

/// Compile `source` against Runtara's runtime module for a component.
/// `children` is the source of each workflow it may run in place, by id.
/// `component_ids` gives the id of an agent's component where it is not the
/// agent's namespace in `catalog`.
///
/// The module exports the workflow's entry, and imports `runtara:api` and the
/// `invoke` of each agent it calls:
/// [`crate::direct_wasm::compose_lisp_component`] makes the artifact of it.
pub fn compile_lisp_component_module(
    source: &str,
    children: &HashMap<String, String>,
    catalog: &AgentCatalog,
    component_ids: &HashMap<String, String>,
    runtime_module: &[u8],
) -> Result<CompiledLispComponent, String> {
    // No effect is declared as one that can be started: the calls of
    // parallel bodies are made in order.
    let component_of = |agent: &str| {
        component_ids
            .get(agent)
            .cloned()
            .unwrap_or_else(|| agent.to_string())
    };
    let declarations = component_effect_declarations(catalog, &|agent| {
        ImportName::new(&agent_interface(&component_of(agent)), "invoke")
    });
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    let workflow = runtara_lisp::parse_workflow(source).map_err(|d| format!("parse error: {d}"))?;
    let body = lower_workflow_with(&workflow, &declarations, &forms).map_err(|e| e.to_string())?;

    // Parallel bodies (a future, a mapping form with `:parallelism`) compile
    // as they are: with no effect that can be started the compiler runs them
    // in order, which gives what running them at once would.
    let mut refused = Vec::new();

    let kept = kept_exports();
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    let compiled = compile_kernel_keeping(&body, source, &declarations, runtime_module, &kept)
        .map_err(|e| e.to_string())?;

    // What the runtime module does not answer would be an import of the
    // module, and nothing would satisfy it.
    for import in &compiled.description.imports {
        if let Some(effect) = &import.effect
            && matches!(import.role, Role::Call | Role::Start)
        {
            refused.push(format!("use `{effect}`"));
        }
    }
    // An agent that suspends hands its caller a continuation to keep, which
    // the runtime module does not do.
    let mut suspending = Vec::new();
    let mut suspends_at = Vec::new();
    for site in &compiled.description.sites {
        let Some(declared) = runtara_lisp::EffectName::parse(&site.effect)
            .and_then(|name| declarations.get(name.namespace(), name.member()).cloned())
        else {
            continue;
        };
        if !declared.may_suspend {
            continue;
        }
        if declared.name.namespace() != CORE_NAMESPACE {
            suspending.push(format!("`{}`", declared.name));
        } else if let Some(step) = site
            .group
            .and_then(|group| compiled.description.steps.get(group as usize))
        {
            suspends_at.push((step.step_id.clone(), step.kind.clone()));
        }
    }
    if !suspending.is_empty() {
        suspending.sort();
        suspending.dedup();
        refused.push(format!(
            "call an agent that suspends ({})",
            suspending.join(", ")
        ));
    }
    // A workflow published as an agent is a component of the way in use, in
    // a tenant's own directory, and one that may park is run as a child run:
    // neither is composed here.
    let mut published: Vec<String> = compiled
        .description
        .sites
        .iter()
        .filter_map(|site| runtara_lisp::EffectName::parse(&site.effect))
        .filter(|name| {
            catalog
                .capability(name.namespace(), name.member())
                .is_some_and(|capability| capability.workflow_run.is_some())
        })
        .map(|name| format!("`{name}`"))
        .collect();
    if !published.is_empty() {
        published.sort();
        published.dedup();
        refused.push(format!(
            "call a workflow published as an agent ({})",
            published.join(", ")
        ));
    }
    if !refused.is_empty() {
        return Err(format!("{NOT_YET} {}", refused.join("; ")));
    }

    // The agents called, from the imports their calls are handed.
    let by_interface: BTreeMap<String, String> = catalog
        .agents()
        .iter()
        .map(|agent| component_of(&agent.id))
        .map(|component| (agent_interface(&component), component))
        .collect();
    let agents = compiled
        .description
        .imports
        .iter()
        .filter(|import| import.role == Role::Handed)
        .map(|import| {
            by_interface.get(&import.module).cloned().ok_or_else(|| {
                format!(
                    "the module imports `{}`, which is no agent's",
                    import.module
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    suspends_at.sort();
    suspends_at.dedup();

    let description = compiled.description.to_json();
    Ok(CompiledLispComponent {
        compiled: CompiledLispModule {
            module: compiled.module,
            description,
            fingerprint: compiled.description.fingerprint,
        },
        agents,
        suspends_at,
    })
}
