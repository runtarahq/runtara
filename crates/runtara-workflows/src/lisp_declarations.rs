// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What Runtara tells the Runtara Lisp language about the calls a workflow
//! may make: every capability of every agent in the catalog, as
//! `<agent>/<capability>`, and what the engine does itself, under
//! `runtara.core`.
//!
//! The language's analysis checks a workflow's calls against these, and its
//! compiler reads the import each is reached through. They are needed
//! wherever a workflow is checked, the browser included, so nothing here
//! depends on the compiler.

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp::ast::DataType;
use runtara_lisp::{
    CoreType, EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName,
    EffectSignature, HandedImport, ImportName,
};

/// The namespace of the effects the engine itself answers.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// The wasm module every effect's import is in.
pub const EFFECT_MODULE: &str = "runtara_effect";

/// The name, in [`EFFECT_MODULE`], of the one function that answers every
/// agent's call in a workflow that becomes a component
/// ([`component_effect_declarations`]).
pub const AGENT_CALL: &str = "agent";

/// The name, in [`EFFECT_MODULE`], of the one function that answers every
/// call of a workflow published as an agent in a workflow that becomes a
/// component: it runs the published workflow as a child run.
pub const CHILD_RUN_CALL: &str = "child-run";

/// What a call of `capability` starts as a child run, where its agent is a
/// workflow published as one: `workflow:<workflow id>@<version>`, as the
/// run's task service names it. A workflow that becomes a component always
/// calls such an agent this way, whether or not the published version may
/// suspend.
pub fn child_run_binding(capability: &runtara_dsl::agent_meta::CapabilityInfo) -> Option<String> {
    capability
        .workflow_run
        .as_ref()
        .map(|target| format!("workflow:{}@{}", target.workflow_id, target.version))
}

/// One of the engine's own effects.
struct CoreEffect {
    member: &'static str,
    /// Its inputs, which a call gives by position.
    inputs: &'static [&'static str],
    /// Those a call must give.
    required: &'static [&'static str],
    /// The kind of step a call is.
    kind: &'static str,
    may_suspend: bool,
}

const fn core(
    member: &'static str,
    inputs: &'static [&'static str],
    required: &'static [&'static str],
    kind: &'static str,
    may_suspend: bool,
) -> CoreEffect {
    CoreEffect {
        member,
        inputs,
        required,
        kind,
        may_suspend,
    }
}

/// What the engine does itself.
const CORE: &[CoreEffect] = &[
    core("delay", &["durationMs"], &["durationMs"], "Delay", true),
    core("log", &["level", "message"], &["message"], "Log", false),
    core("now", &[], &[], "Journal", false),
    core("rand", &[], &[], "Journal", false),
    core("rand-int", &["n"], &["n"], "Journal", false),
    core("random-uuid", &[], &[], "Journal", false),
    core("set-state", &["patch"], &["patch"], "SetState", false),
    core("get-state", &[], &[], "GetState", false),
    // What a wait's `:on-wait` is given: the request, made and not waited on.
    core("wait-request", &[], &[], "WaitForSignal", false),
    core("wait-for-signal", &[], &[], "WaitForSignal", true),
    core(
        "wait-for-instances",
        &["instanceIds"],
        &["instanceIds"],
        "WaitForInstances",
        true,
    ),
];

fn import_of(effect: &EffectName, overlap: bool) -> EffectImports {
    let name = effect.to_string();
    EffectImports {
        start: overlap.then(|| ImportName::new(EFFECT_MODULE, &format!("{name}!start"))),
        call: ImportName::new(EFFECT_MODULE, &name),
        handed: None,
    }
}

fn data_type(type_name: &str) -> Option<DataType> {
    Some(match type_name {
        "string" => DataType::String,
        "integer" => DataType::Integer,
        "number" => DataType::Number,
        "boolean" => DataType::Boolean,
        "array" => DataType::Array,
        "object" => DataType::Object,
        _ => return None,
    })
}

/// The effects a workflow may call: every capability of every agent in
/// `catalog`, and the engine's own. With `overlap`, an agent's calls may be
/// started ahead of their turn, so that parallel bodies' calls overlap.
///
/// Each effect is an import of its own, which the host of a bare module
/// answers.
pub fn effect_declarations(catalog: &AgentCatalog, overlap: bool) -> EffectDeclarations {
    declarations(catalog, &|effect, _| import_of(effect, overlap), false)
}

/// [`effect_declarations`] for a workflow that becomes a component, where an
/// agent is a component of its own that the workflow's imports are wired to.
///
/// Every agent's call goes to one function, `runtara_effect.agent`, which the
/// runtime module answers, and a call started ahead of its turn to
/// `runtara_effect.agent!start`. That module is built once and knows no
/// agent, so the call is handed the agent's `invoke` (the import `invoke_of`
/// names for the agent, lowered asynchronously: two strings in and where the
/// result is written, and out the call's state with the subtask to wait on),
/// which the workflow's own module imports.
///
/// A workflow published as an agent is no component of the workflow's: a
/// call of it goes to `runtara_effect.child-run`, which the runtime module
/// answers by running the published workflow as a child run, and is handed
/// nothing. Such a call may suspend the run.
///
/// For a dry run (`dry_run`) no call is started ahead of its turn, so the
/// calls of parallel bodies are made in order: a dry run answers a call by
/// the step that started last. And a workflow published as an agent is
/// called as any agent is, since a dry run starts no run: the mock agent
/// stands for it.
pub fn component_effect_declarations(
    catalog: &AgentCatalog,
    invoke_of: &dyn Fn(&str) -> ImportName,
    dry_run: bool,
) -> EffectDeclarations {
    declarations(
        catalog,
        &|effect, agent| {
            let child_run = !dry_run
                && catalog
                    .capability(effect.namespace(), effect.member())
                    .is_some_and(|capability| capability.workflow_run.is_some());
            let function = if child_run {
                CHILD_RUN_CALL
            } else {
                AGENT_CALL
            };
            EffectImports {
                call: ImportName::new(EFFECT_MODULE, function),
                start: (!dry_run)
                    .then(|| ImportName::new(EFFECT_MODULE, &format!("{function}!start"))),
                handed: (!child_run).then(|| HandedImport {
                    import: invoke_of(agent),
                    params: vec![CoreType::I32; 5],
                    results: vec![CoreType::I32],
                }),
            }
        },
        !dry_run,
    )
}

/// The declarations, with `imports_of` giving how an agent's effect is
/// reached: it is told the effect and the agent's id. With `child_runs`, a
/// call of a workflow published as an agent starts a child run, and so may
/// suspend the run.
fn declarations(
    catalog: &AgentCatalog,
    imports_of: &dyn Fn(&EffectName, &str) -> EffectImports,
    child_runs: bool,
) -> EffectDeclarations {
    let mut declarations = EffectDeclarations::new();
    for effect in CORE {
        let name = EffectName::new(CORE_NAMESPACE, effect.member);
        declarations
            .declare(EffectDeclaration {
                // The engine's own effects are answered at once or suspend:
                // none is worth starting ahead.
                imports: import_of(&name, false),
                name,
                signature: EffectSignature {
                    inputs: effect
                        .inputs
                        .iter()
                        .map(|input| EffectInput {
                            name: (*input).to_string(),
                            data_type: None,
                            required: effect.required.contains(input),
                        })
                        .collect(),
                    output: None,
                },
                positional: effect.inputs.iter().map(|p| (*p).to_string()).collect(),
                kind: Some(effect.kind.to_string()),
                clock: effect.member == "now",
                may_suspend: effect.may_suspend,
                operation_scoped: false,
                starts_run: None,
            })
            .expect("the engine's effects are declared once each");
    }
    for agent in catalog.agents() {
        for capability in &agent.capabilities {
            let name = EffectName::new(&agent.id, &capability.id);
            // A catalog that lists a capability twice declares it once.
            let _ = declarations.declare(EffectDeclaration {
                imports: imports_of(&name, &agent.id),
                name,
                signature: EffectSignature {
                    inputs: capability
                        .inputs
                        .iter()
                        .map(|input| EffectInput {
                            name: input.name.clone(),
                            data_type: data_type(&input.type_name),
                            required: input.required && input.default_value.is_none(),
                        })
                        .collect(),
                    output: None,
                },
                positional: Vec::new(),
                kind: Some("Agent".to_string()),
                clock: false,
                may_suspend: capability.suspends
                    || (child_runs && capability.workflow_run.is_some()),
                operation_scoped: false,
                starts_run: None,
            });
        }
    }
    declarations
}

/// Declare that the workflow in `namespace` (`workflow.<id>`) can be run:
/// its `run`, given one input. A workflow says which children it runs by
/// requiring them, so a check declares each one it requires.
pub fn declare_child_workflow(declarations: &mut EffectDeclarations, namespace: &str) {
    let name = EffectName::new(namespace, "run");
    // A child required twice is declared once.
    let _ = declarations.declare(EffectDeclaration {
        imports: import_of(&name, false),
        name,
        signature: EffectSignature {
            inputs: vec![EffectInput {
                name: "input".to_string(),
                data_type: None,
                required: false,
            }],
            output: None,
        },
        positional: vec!["input".to_string()],
        kind: Some("workflow".to_string()),
        clock: false,
        may_suspend: true,
        operation_scoped: false,
        starts_run: None,
    });
}
