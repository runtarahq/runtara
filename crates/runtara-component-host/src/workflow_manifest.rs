// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a compiled workflow's custom sections say about it, read without
//! running it.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

/// The step ids that may share a child checkpoint namespace in `wasm`.
///
/// A workflow compiled by the Runtara Lisp compiler (`docs/lisp-module.md`)
/// carries the compiler's description custom section and shares no child
/// checkpoint namespace (checkpoints are keyed by call site), so this returns
/// `Some(BTreeSet::new())`. Returns `None` for non-Lisp or unparseable bytes.
pub fn shared_child_steps(wasm: &[u8]) -> Option<BTreeSet<String>> {
    lisp_description(wasm).map(|_| BTreeSet::new())
}

/// The Runtara Lisp compiler's description of the workflow in `wasm`: the
/// JSON a component in it carries, at any nesting depth, when the workflow
/// was compiled to a module (`docs/lisp-module.md`). `None` for bytes that
/// carry no description or do not parse.
///
/// It is read from the artifact that runs, so it says how that artifact was
/// compiled whatever was asked of the compiler.
pub fn lisp_description(wasm: &[u8]) -> Option<Value> {
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        if let wasmparser::Payload::CustomSection(reader) = payload.ok()?
            && reader.name() == crate::lisp_module::DESCRIPTION_SECTION
        {
            return serde_json::from_slice(reader.data()).ok();
        }
    }
    None
}

/// [`shared_child_steps`] of the artifact at `path`.
pub fn shared_child_steps_file(path: impl AsRef<Path>) -> anyhow::Result<Option<BTreeSet<String>>> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)
        .map_err(|error| anyhow::anyhow!("read workflow component {}: {error}", path.display()))?;
    Ok(shared_child_steps(&bytes))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The compiler's description is read out of the component that carries
    /// it, however deep; an artifact without one has none.
    #[test]
    fn the_description_of_a_compiled_module_is_read_from_the_artifact() {
        let section = crate::lisp_module::DESCRIPTION_SECTION;
        let wasm = wat::parse_str(format!(
            r#"(component
                (component
                    (core module)
                    (@custom "{section}" "{{\"steps\":[]}}")
                )
            )"#
        ))
        .expect("valid component fixture");
        assert_eq!(lisp_description(&wasm), Some(json!({"steps": []})));
        assert_eq!(
            lisp_description(&wat::parse_str("(component)").unwrap()),
            None
        );
        assert_eq!(lisp_description(b"not wasm"), None);
    }

    /// A workflow the Runtara Lisp compiler made shares no child checkpoint
    /// namespace: that is known (the empty set), not unknown.
    #[test]
    fn a_workflow_compiled_to_a_module_shares_no_child_steps() {
        let section = crate::lisp_module::DESCRIPTION_SECTION;
        let wasm = wat::parse_str(format!(
            r#"(component
                (component
                    (core module)
                    (@custom "{section}" "{{}}")
                )
            )"#
        ))
        .expect("valid component fixture");
        assert_eq!(shared_child_steps(&wasm), Some(BTreeSet::new()));
        assert_eq!(
            shared_child_steps(&wat::parse_str("(component)").unwrap()),
            None
        );
        assert_eq!(shared_child_steps(b"not wasm"), None);
    }
}
