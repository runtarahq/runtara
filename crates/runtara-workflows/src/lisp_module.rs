// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compiles a workflow with the Runtara Lisp compiler
//! (`runtarahq/runtara-compiler`) into a plain wasm module.
//!
//! This is the second way a workflow in Runtara Lisp becomes wasm. The first
//! (`lisp_compile`, `direct_wasm`) lowers it to a manifest that guest code
//! interprets, and composes a component. This one compiles it: the result is
//! a core module that calls one imported function for each effect, linked
//! with Runtara's runtime module (`runtara-lisp-module`). The host that runs
//! it is `runtara_component_host::lisp_module`.
//!
//! What Runtara tells the compiler:
//!
//! - **the effects** ([`effect_declarations`]): every capability of every
//!   agent in the catalog, as `<agent>/<capability>`, and what the engine
//!   does itself, under `runtara.core`;
//! - **its forms** (`lisp_forms`): what a call means here when it is more
//!   than one call of an effect. Retries so far; a wait with a handler, a
//!   child workflow and the AI agent are added as each kind is adopted.
//!
//! Which way a workflow is compiled is chosen by [`LispLowering`]. Not yet
//! stable: the compiler's interface is not frozen.

use std::collections::HashMap;

use runtara_compiler::workflow::{CompileError, compile_with};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp::ast::DataType;
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName, EffectSignature,
    ImportName,
};

/// The namespace of the effects the engine itself answers.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// The wasm module every effect's import is in.
pub const EFFECT_MODULE: &str = "runtara_effect";

/// The custom section a compiled module carries its description in. The host
/// reads it (`runtara_component_host::lisp_module::DESCRIPTION_SECTION`).
pub const DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// The file name of Runtara's runtime module among the staged components.
pub const RUNTIME_MODULE_FILE: &str = "runtara_lisp_module.wasm";

/// How a workflow in Runtara Lisp becomes wasm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LispLowering {
    /// Lowered to a manifest that the stdlib interprets, in a component.
    #[default]
    Manifest,
    /// Compiled by the Runtara Lisp compiler to a core module.
    Module,
}

thread_local! {
    /// The lowering this thread's compiles use, over the environment's.
    static LOWERING: std::cell::Cell<Option<LispLowering>> = const { std::cell::Cell::new(None) };
}

impl LispLowering {
    /// The lowering a compile on this thread uses: the one [`Self::scope`]
    /// set, else the environment's.
    pub fn current() -> Self {
        LOWERING.get().unwrap_or_else(Self::from_env)
    }

    /// Run `f` with this lowering for every compile it makes on this thread.
    pub fn scope<T>(self, f: impl FnOnce() -> T) -> T {
        let before = LOWERING.replace(Some(self));
        let result = f();
        LOWERING.set(before);
        result
    }

    /// What the process's environment asks for: `RUNTARA_LISP_LOWERING` is
    /// `module` or `manifest`. Anything else, or nothing, is the manifest.
    pub fn from_env() -> Self {
        match std::env::var("RUNTARA_LISP_LOWERING").as_deref() {
            Ok("module") => Self::Module,
            _ => Self::Manifest,
        }
    }

    /// The name that goes into what identifies a compiled artifact, so that
    /// one made one way is never taken for one made the other.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Module => "module",
        }
    }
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
pub fn effect_declarations(catalog: &AgentCatalog, overlap: bool) -> EffectDeclarations {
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
                imports: import_of(&name, overlap),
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
                may_suspend: capability.suspends,
                operation_scoped: false,
                starts_run: None,
            });
        }
    }
    declarations
}

/// A workflow compiled to a module.
#[derive(Debug, Clone)]
pub struct CompiledLispModule {
    /// The wasm core module, with its description in a custom section.
    pub module: Vec<u8>,
    /// The description, as the JSON in that section.
    pub description: serde_json::Value,
    /// What identifies everything the module was made from.
    pub fingerprint: String,
}

/// Compile `source` against `catalog`'s agents and Runtara's runtime module.
/// `children` is the source of each workflow it may run in place, by id.
pub fn compile_lisp_module(
    source: &str,
    children: &HashMap<String, String>,
    catalog: &AgentCatalog,
    runtime_module: &[u8],
) -> Result<CompiledLispModule, CompileError> {
    let declarations = effect_declarations(catalog, true);
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    let compiled = compile_with(source, &declarations, &forms, runtime_module)?;
    let description = compiled.description.to_json();
    let mut module = compiled.module;
    wasm_encoder::Section::append_to(
        &wasm_encoder::CustomSection {
            name: DESCRIPTION_SECTION.into(),
            data: description.to_string().into_bytes().into(),
        },
        &mut module,
    );
    Ok(CompiledLispModule {
        module,
        description,
        fingerprint: compiled.description.fingerprint,
    })
}
