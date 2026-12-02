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
//!   than one call of an effect: retries, a wait with a handler, a child
//!   workflow run in place, the AI agent.
//!
//! Which way a workflow is compiled is chosen by [`LispLowering`]. Not yet
//! stable: the compiler's interface is not frozen.

use std::collections::HashMap;

use runtara_compiler::workflow::{CompileError, compile_with};
use runtara_dsl::agent_meta::AgentCatalog;

pub use crate::lisp_declarations::{CORE_NAMESPACE, EFFECT_MODULE, effect_declarations};

/// The custom section a compiled module carries its description in. The host
/// reads it (`runtara_component_host::lisp_module::DESCRIPTION_SECTION`).
pub const DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// The file name of Runtara's runtime module among the staged components.
pub const RUNTIME_MODULE_FILE: &str = "runtara_lisp_module.wasm";

/// How a workflow in Runtara Lisp becomes wasm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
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
