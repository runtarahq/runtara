// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compiles a workflow with the Runtara Lisp compiler
//! (`runtarahq/runtara-compiler`) into a plain wasm module.
//!
//! The result is a core module that calls one imported function for each
//! effect, linked with Runtara's runtime module (`runtara-lisp-module`). The
//! host that runs it is `runtara_component_host::lisp_module`. A workflow
//! that runs is a component (`lisp_component`); a bare module is how the
//! kinds a workflow has are tested against a host that answers its imports.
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
//! Not yet stable: the compiler's interface is not frozen.

use std::collections::HashMap;

use runtara_compiler::workflow::{CompileError, compile_with};
use runtara_dsl::agent_meta::AgentCatalog;

pub use crate::lisp_declarations::{CORE_NAMESPACE, EFFECT_MODULE, effect_declarations};

/// The custom section a compiled module carries its description in. The host
/// reads it (`runtara_component_host::lisp_module::DESCRIPTION_SECTION`).
pub const DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// The file name of Runtara's runtime module among the staged components.
pub const RUNTIME_MODULE_FILE: &str = "runtara_lisp_module.wasm";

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
