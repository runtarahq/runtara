// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A pure expression of Runtara Lisp, compiled for the browser to evaluate.
//!
//! The server evaluates nothing (`docs/runner-only.md`): the console compiles
//! an expression here, with the plain runtime module the package ships
//! (`runtara_rt_plain.wasm`, the language's runtime and nothing else), into
//! a core module with no imports, and runs that module itself. So what the
//! console shows is what a run computes, with no call to the server.
//!
//! The module exports `memory`, `alloc(len) -> ptr` and `evaluate(ptr, len)
//! -> record`, where the input at `ptr` is the JSON `{data, variables, run,
//! bindings}` and the record is three little-endian `u32` words: `1` when it
//! completed, and where and how long the JSON result (or the reason it
//! failed) is.
//!
//! What an expression reads:
//!
//! - in a workflow, `data`, `variables` and `run`, and the names the caller
//!   binds from outside (`names`, read from the input's `bindings`), which
//!   the expression reads as locals;
//! - in form mode, for a schema field's `:visible-when` and `:required-when`,
//!   any other free name is a field of the form, which is `data`.

use runtara_lisp::pure_expr::{PureExprIr, PureExprOp, PureLetBinding, PureLetPattern};
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};

/// The name the compiled module exports the expression under.
pub const EXPORT: &str = "evaluate";

/// Why an expression was not compiled, as the console is told: `reason` is
/// `parse` (with the parser's `diagnostic`), `invalid` (it makes an effect,
/// or did not compile) or `unavailable` (the runtime module is not one).
pub fn refusal(reason: &str, error: String, diagnostic: Option<Value>) -> Value {
    let mut refusal = json!({"success": false, "reason": reason, "error": error});
    if let Some(diagnostic) = diagnostic {
        refusal["diagnostic"] = diagnostic;
    }
    refusal
}

/// The module of `source`, linked with the plain runtime module `runtime`:
/// `names` are read from the input's `bindings`, and `form` reads free names
/// as the form's fields. The error is a [`refusal`].
pub fn compile(
    runtime: &[u8],
    source: &str,
    names: &[String],
    form: bool,
) -> Result<Vec<u8>, Value> {
    let parsed = parse_expr(source).map_err(|diagnostic| {
        refusal(
            "parse",
            diagnostic.to_string(),
            serde_json::to_value(&diagnostic).ok(),
        )
    })?;
    let mut context = if form {
        EvalContext::form()
    } else {
        EvalContext::workflow()
    };
    for name in names {
        context.locals.insert(name.clone(), Value::Null);
    }
    let mut ir = lower_pure_expr(&parsed.node, &context)
        .map_err(|error| refusal("invalid", error.to_string(), None))?;
    // The lowering binds each name it was given around the expression, to the
    // value the context held for it. The module is compiled once and run with
    // other values, so each is read from the input's `bindings` instead.
    let from_input = |name: &str| PureExprIr::Call {
        op: PureExprOp::Get,
        args: vec![
            PureExprIr::Ref {
                path: "bindings".into(),
            },
            PureExprIr::Kw {
                name: name.to_string(),
            },
        ],
    };
    if !names.is_empty() {
        match &mut ir {
            PureExprIr::Let { bindings, .. } => {
                for binding in bindings.iter_mut() {
                    if let PureLetPattern::Ident { name } = &binding.pattern
                        && names.contains(name)
                    {
                        binding.value = from_input(name);
                    }
                }
            }
            _ => {
                ir = PureExprIr::Let {
                    bindings: names
                        .iter()
                        .map(|name| PureLetBinding {
                            pattern: PureLetPattern::Ident { name: name.clone() },
                            value: from_input(name),
                        })
                        .collect(),
                    body: Box::new(ir),
                };
            }
        }
    }
    let runtime = runtara_compiler::link::Runtime::parse(runtime)
        .map_err(|error| refusal("unavailable", format!("the runtime module: {error}"), None))?;
    runtara_compiler::pure::compile(&runtime, &[(EXPORT, &ir)])
        .map(|linked| linked.bytes)
        .map_err(|error| refusal("invalid", error.to_string(), None))
}
