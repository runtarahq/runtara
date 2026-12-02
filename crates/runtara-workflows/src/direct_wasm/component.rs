// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The components a workflow's artifact is composed of, and the `wac`
//! document that wires them.
//!
//! The requirement records pin, in one typed place, the several names each
//! component is known by (wac package, WIT package, build-output filename,
//! `.meta.json`, CAS file), so the world the logic is encoded against cannot
//! drift from the files staged on disk. [`workflow_wac`] prints the document:
//! each agent's component wired to the logic's import of it, the
//! `runtara:api` component in front of the logic, and the run shim behind it.

/// Version used by generated per-agent component imports.
pub const DIRECT_AGENT_WIT_VERSION: &str = runtara_wit::VERSION;

/// One prebuilt shared component needed by workflow composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectSharedComponentRequirement {
    /// Package name used by `wac -d`, matching `[package.metadata.component]`.
    pub package: &'static str,
    /// Versioned WIT package name imported by the workflow's logic.
    pub package_with_version: &'static str,
    /// Filename emitted by the components build into the bundle directory.
    pub bundle_wasm_filename: &'static str,
    /// Metadata filename staged beside the bundle `.wasm`.
    pub bundle_meta_filename: &'static str,
    /// Stable filename used if copied into a direct component CAS.
    pub cas_wasm_filename: &'static str,
}

/// One prebuilt agent component needed by workflow composition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectAgentComponentRequirement {
    /// Canonical component agent id.
    pub agent_id: String,
    /// Package name used by `wac -d`.
    pub package: String,
    /// Versioned WIT package name imported by the workflow's logic.
    pub package_with_version: String,
    /// Filename emitted by the components build into the bundle directory.
    pub bundle_wasm_filename: String,
    /// Metadata filename staged beside the bundle `.wasm`.
    pub bundle_meta_filename: String,
    /// Stable filename used if copied into a direct component CAS.
    pub cas_wasm_filename: String,
}

/// The `runtara:api` component, composed in front of the logic.
pub const RUNTARA_API_COMPONENT_REQUIREMENT: DirectSharedComponentRequirement =
    DirectSharedComponentRequirement {
        package: "runtara:api-component",
        package_with_version: runtara_wit::api::PACKAGE,
        bundle_wasm_filename: "runtara_api_component.wasm",
        bundle_meta_filename: "runtara_api_component.meta.json",
        cas_wasm_filename: "runtara-api-component.wasm",
    };

/// The run shim, composed behind every workflow.
pub const WORKFLOW_API_ADAPTER_REQUIREMENTS: &[DirectSharedComponentRequirement] =
    &[DirectSharedComponentRequirement {
        package: "runtara:workflow-api-run",
        package_with_version: "wasi:cli/run@0.3.0",
        bundle_wasm_filename: "runtara_workflow_api_run.wasm",
        bundle_meta_filename: "runtara_workflow_api_run.meta.json",
        cas_wasm_filename: "runtara-workflow-api-run.wasm",
    }];

/// The shared components every workflow's artifact is composed with.
pub const DIRECT_SHARED_COMPONENT_REQUIREMENTS: &[DirectSharedComponentRequirement] = &[
    WORKFLOW_API_ADAPTER_REQUIREMENTS[0],
    RUNTARA_API_COMPONENT_REQUIREMENT,
];

pub(super) fn agent_component(agent: &str) -> DirectAgentComponentRequirement {
    let snake = agent.replace('-', "_");
    let package = format!("runtara:agent-{agent}");
    DirectAgentComponentRequirement {
        agent_id: agent.to_string(),
        package: package.clone(),
        package_with_version: format!("{package}@{DIRECT_AGENT_WIT_VERSION}"),
        bundle_wasm_filename: format!("runtara_agent_{snake}.wasm"),
        bundle_meta_filename: format!("runtara_agent_{snake}.meta.json"),
        cas_wasm_filename: format!("{}.wasm", package.replace(':', "-")),
    }
}

/// The composition package a mocked agent's copy of the mock agent is known by.
pub(crate) fn dry_run_mock_package(agent: &str) -> String {
    format!("runtara:dry-run-mock-{agent}")
}

/// A name as the composition document spells it.
///
/// WAC requires every word of a name to start with a letter, but an agent id
/// may have a word that starts with a digit: the slug derived from a
/// workflow named "Q3 2024 sync" is `q3-2024-sync`, which WIT and the
/// component model accept. Such a word is written as an uppercase WAC word
/// behind an `N` (`2024` becomes `N2024`, `2fa` becomes `N2FA`); every other
/// word is kept, so most names read the same. Agent ids and package names
/// are lowercase, so the spelling never collides with another name. Only the
/// document uses it: composition maps each spelled package name to its
/// component, and the components keep their real import and export names.
pub(crate) fn wac_name(name: &str) -> String {
    name.split_inclusive(['-', ':'])
        .map(|word| {
            if word.starts_with(|c: char| c.is_ascii_digit()) {
                format!("N{}", word.to_ascii_uppercase())
            } else {
                word.to_string()
            }
        })
        .collect()
}

/// The composition of a workflow's artifact: the `runtara:api` component
/// serving the logic, each of `agents` wired to the logic's import of it, and
/// the run shim re-exporting the logic's entry as `wasi:cli/run`, the only
/// export left. Every other import of the logic is left for the host.
///
/// Each agent in `mocked` (a dry-run build) is an instance of its own copy
/// of the mock agent (`runtara:dry-run-mock-<id>`), whose
/// `runtara:agent/capabilities` export is wired to the logic's
/// `runtara:agent-<id>/capabilities` import by name.
pub(crate) fn workflow_wac(
    agents: &[String],
    mocked: &std::collections::BTreeSet<String>,
) -> String {
    let mut out = format!(
        "// Generated by runtara-workflows direct component scaffold.\n\
         package runtara:workflow-instance@{DIRECT_AGENT_WIT_VERSION};\n\
         \n\
         let workflow-api = new runtara:api-component {{ ... }};\n",
    );
    for agent in agents {
        let package = if mocked.contains(agent) {
            wac_name(&dry_run_mock_package(agent))
        } else {
            wac_name(&format!("runtara:agent-{agent}"))
        };
        out.push_str(&format!(
            "let {} = new {package} {{ ... }};\n",
            wac_name(&format!("agent-{agent}"))
        ));
    }

    out.push_str("\nlet wf = new runtara:workflow-logic { ...workflow-api,");
    for agent in agents {
        let name = wac_name(&format!("agent-{agent}"));
        if mocked.contains(agent) {
            // A mock agent exports the reference shape, wired by name. The
            // quoted import and export names are the real ones.
            out.push_str(&format!(
                " \"runtara:agent-{agent}/capabilities@{DIRECT_AGENT_WIT_VERSION}\": \
                 {name}[\"{}\"],",
                runtara_wit::dry_run::MOCK_AGENT_EXPORT
            ));
        } else {
            out.push_str(&format!(" ...{name},"));
        }
    }
    // The trailing bare `...` leaves every remaining import of the logic
    // unsatisfied, so it bubbles to the composed component's imports: that
    // is how the WASI interfaces reach the host.
    out.push_str(" ... };\n\n");
    out.push_str(
        "let workflow-api-run = new runtara:workflow-api-run { ...wf, ... };\n\n\
         export workflow-api-run...;\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_composition_puts_the_api_in_front_and_the_run_shim_behind() {
        let agents = ["http".to_string(), "utils".to_string()];
        assert_eq!(
            workflow_wac(&agents, &Default::default()),
            "// Generated by runtara-workflows direct component scaffold.\n\
             package runtara:workflow-instance@1.0.0;\n\
             \n\
             let workflow-api = new runtara:api-component { ... };\n\
             let agent-http = new runtara:agent-http { ... };\n\
             let agent-utils = new runtara:agent-utils { ... };\n\
             \n\
             let wf = new runtara:workflow-logic { ...workflow-api, ...agent-http, ...agent-utils, ... };\n\
             \n\
             let workflow-api-run = new runtara:workflow-api-run { ...wf, ... };\n\
             \n\
             export workflow-api-run...;\n"
        );
    }

    #[test]
    fn a_digit_led_agent_id_composes_under_its_wac_spelling() {
        let agents = ["q3-2024-echo".to_string(), "utils".to_string()];
        let wac = workflow_wac(&agents, &Default::default());
        let document = wac_parser::Document::parse(&wac)
            .unwrap_or_else(|err| panic!("the composition document must parse: {err}\n{wac}"));
        let packages: std::collections::BTreeSet<String> = wac_resolver::packages(&document)
            .expect("packages")
            .into_keys()
            .map(|key| key.name.to_string())
            .collect();
        assert_eq!(
            packages,
            [
                "runtara:agent-q3-N2024-echo",
                "runtara:agent-utils",
                "runtara:api-component",
                "runtara:workflow-api-run",
                "runtara:workflow-logic",
            ]
            .map(String::from)
            .into(),
        );
    }

    #[test]
    fn a_dry_run_wires_its_mock_agents_by_name() {
        let agents = ["crypto".to_string(), "http".to_string()];
        let mocked = std::collections::BTreeSet::from(["crypto".to_string()]);
        let wac = workflow_wac(&agents, &mocked);
        // The mocked agent is its own copy of the mock agent, wired by name.
        assert!(
            wac.contains("let agent-crypto = new runtara:dry-run-mock-crypto { ... };"),
            "{wac}"
        );
        assert!(
            wac.contains(
                "\"runtara:agent-crypto/capabilities@1.0.0\": \
                 agent-crypto[\"runtara:agent/capabilities@1.0.0\"],"
            ),
            "{wac}"
        );
        assert!(!wac.contains("...agent-crypto,"), "{wac}");
        // The agent kept real composes as always.
        assert!(wac.contains("let agent-http = new runtara:agent-http { ... };"));
        assert!(wac.contains("...agent-http,"));
        let document = wac_parser::Document::parse(&wac).expect("the document parses");
        assert!(wac_resolver::packages(&document).is_ok());
    }

    #[test]
    fn wac_name_respells_only_digit_led_words() {
        for name in [
            "runtara:agent-utils",
            "runtara:agent-object-model",
            "runtara:api-component",
            "agent-ai-tools",
        ] {
            assert_eq!(wac_name(name), name);
        }
        assert_eq!(
            wac_name("runtara:agent-q3-2024-sync"),
            "runtara:agent-q3-N2024-sync"
        );
        assert_eq!(wac_name("agent-2fa-sync"), "agent-N2FA-sync");
        assert_ne!(wac_name("a-686-1"), wac_name("a-686-n1"));
    }
}
