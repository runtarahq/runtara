// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The steps of a workflow the module lowering compiled
//! (`docs/lisp-module.md`), as the server's views of a run name them.
//!
//! A run compiled the way in use reports its steps under the ids of that
//! lowering; every compiled workflow artifact embeds its own step description
//! source. A run compiled to a module reports them under the Runtara Lisp
//! compiler's ids, and nothing here mirrors that compiler: the artifact
//! carries its description, which names every step the module has, in order,
//! with its kind, its name and the steps whose passes it is inside.
//!
//! - When an image is registered the engine reads the description out of the
//!   artifact ([`image_record`]) and keeps the steps with the image, under
//!   `workflow.lispModule`, with the module's effect sites: what a retry
//!   from a step needs to name the records it clears ([`ModuleRecord::retry`]). An image without that record was compiled the way
//!   in use: this is how the server tells the lowering of an artifact, from
//!   the bytes that run and not from what the compiler was asked for.
//! - A view of a run reads the record of the run's image ([`steps_of_image`])
//!   and lists those steps ([`ordered_module_steps`]) where it would list the
//!   mirror's.
//!
//! So a version compiled once each way has two images, and each run is read
//! by its own.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::spaces::{OrderedWorkflowStep, format_connection_display_name};
use crate::runtime_types::ImageSummary;

/// The key of the record under an image's `workflow` metadata.
pub(crate) const IMAGE_RECORD: &str = "lispModule";

/// One step of a compiled module, as its image records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LispModuleStep {
    /// The id the run reports the step under.
    pub step_id: String,
    /// The compiler's kind: an effect's declared kind (`Agent`, `Log`,
    /// `Delay`), `Each` for a mapping form, `Loop` for a loop.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For each entry of the step's path, outermost first, the id of the step
    /// whose loop, mapping form or parallel bodies count it; `None` where no
    /// step is around that form.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<Option<String>>,
    /// The effect the step calls, when it calls one: `<agent>/<capability>`
    /// for an agent's. The compiler's description says so of each step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// The place in the record's steps of the step this one is directly
    /// inside; `None` for a step no other is around.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    /// Whether the step ID was made from a name (an `:id`, or the name the
    /// step is bound to), not from what the step does. It says nothing of a
    /// name to show, which is `name`. A record kept before says it as `named`.
    #[serde(default, alias = "named")]
    pub id_from_name: bool,
    /// The step this one continues, where it is a copy of another made to
    /// carry on its work. The compiler makes no such copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_of: Option<String>,
    /// Whether anything reads the step's value: `false` only where the
    /// compiler proved it discarded. An image recorded before the compiler
    /// said so reads `true`.
    #[serde(default = "yes")]
    pub result_used: bool,
    /// Whether the step runs inside a `try` or a handler of errors. An image
    /// recorded before the compiler said so reads `true`.
    #[serde(default = "yes")]
    pub caught: bool,
}

/// What a record that does not say reads: the answer that authorizes
/// nothing (a step whose value is used, and whose error is caught).
fn yes() -> bool {
    true
}

/// One effect site of a compiled module, as its image records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LispModuleSite {
    /// The effect called.
    pub effect: String,
    /// The place in the record's steps of the step the site is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// The site's place among the sites of its step, from 0: the number its
    /// outcome is recorded under (`<frames>_e<ordinal>`). `None` for an
    /// image recorded before sites were numbered within their step, whose
    /// records number a site by its place in this list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
}

/// What an image keeps of the module it was compiled to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRecord {
    pub steps: Vec<LispModuleStep>,
    /// The module's effect sites. `None` for an image recorded before a
    /// retry from a step read them: a run of such an image is not retried.
    pub sites: Option<Vec<LispModuleSite>>,
}

/// What a retry from a step clears and runs again, for a run compiled to a
/// module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRetry {
    /// The number of the first step run again: the outermost step around the
    /// one asked for. Every step from it on is run again.
    pub first_step: i32,
    /// The steps whose records are cleared, by their frame paths.
    pub record_targets: Vec<runtara_core::persistence::RetryRecordTarget>,
}

impl ModuleRecord {
    /// What a retry of a run from the step numbered `from_step` clears.
    /// `None` when the image does not record its sites, or has no such step.
    ///
    /// The rule is that of the way in use: the whole of the outermost step
    /// around the one asked for (a loop with every pass, a child workflow
    /// with every step), and every step after it in the program. The plug
    /// replays a run from its start, taking each recorded outcome where it
    /// has one, so what is cleared is what runs again
    /// (`runtara_component_host::lisp_module::first_retried_step`,
    /// `retried_records`).
    pub fn retry(&self, from_step: i32) -> Option<ModuleRetry> {
        use runtara_component_host::lisp_module::{first_retried_step, retried_records};
        self.sites.as_ref()?;
        let from = usize::try_from(from_step.checked_sub(1)?).ok()?;
        if from >= self.steps.len() {
            return None;
        }
        let parents: Vec<Option<u32>> = self.steps.iter().map(|step| step.parent).collect();
        let first = first_retried_step(&parents, from);
        let step_ids: Vec<String> = self.steps.iter().map(|s| s.step_id.clone()).collect();
        let record_targets = retried_records(&step_ids, &parents, first)
            .into_iter()
            .map(runtara_core::persistence::RetryRecordTarget::new)
            .collect();
        Some(ModuleRetry {
            first_step: (first + 1) as i32,
            record_targets,
        })
    }
}

/// The steps a description names, each with the effect it calls, as the
/// compiler says of it.
pub(crate) fn steps_of_description(description: &Value) -> Option<Vec<LispModuleStep>> {
    let steps =
        runtara_component_host::lisp_module::ModuleDescription::steps_of(description).ok()?;
    Some(
        steps
            .into_iter()
            .map(|step| LispModuleStep {
                step_id: step.step_id,
                kind: step.kind,
                name: step.name,
                path: step.path,
                effect: step.effect,
                parent: step.parent,
                id_from_name: step.id_from_name,
                continuation_of: step.continuation_of,
                result_used: step.result_used,
                caught: step.caught,
            })
            .collect(),
    )
}

/// The effect sites a description names, each with the step it is in and
/// its place among that step's sites.
fn sites_of_description(description: &Value) -> Option<Vec<LispModuleSite>> {
    let keyed = runtara_component_host::lisp_module::ModuleDescription::keyed(description).ok()?;
    Some(
        keyed
            .sites
            .into_iter()
            .map(|site| LispModuleSite {
                effect: site.effect,
                step: site.step,
                ordinal: Some(site.ordinal),
            })
            .collect(),
    )
}

/// What an image keeps of the module in `artifact`: its steps and its effect
/// sites. `None` when the artifact carries no description, which is a
/// workflow compiled the way in use.
pub(crate) fn image_record(artifact: &[u8]) -> Option<Value> {
    let description = runtara_component_host::workflow_manifest::lisp_description(artifact)?;
    let steps = steps_of_description(&description)?;
    let sites = sites_of_description(&description)?;
    Some(serde_json::json!({ "steps": steps, "sites": sites }))
}

/// What `image` keeps of the module it was compiled to; `None` for an image
/// of the way in use.
pub(crate) fn record_of_image(image: &ImageSummary) -> Option<ModuleRecord> {
    let steps = steps_of_image(image)?;
    let sites = image
        .metadata
        .as_ref()?
        .pointer(&format!("/workflow/{IMAGE_RECORD}/sites"))
        .and_then(|sites| serde_json::from_value(sites.clone()).ok());
    Some(ModuleRecord { steps, sites })
}

/// The steps of the module `image` was compiled to; `None` for an image of
/// the way in use.
pub(crate) fn steps_of_image(image: &ImageSummary) -> Option<Vec<LispModuleStep>> {
    let steps = image
        .metadata
        .as_ref()?
        .pointer(&format!("/workflow/{IMAGE_RECORD}/steps"))?;
    serde_json::from_value(steps.clone()).ok()
}

/// The step type the views know a compiler's kind by.
fn step_type(kind: &str) -> &str {
    match kind {
        "Each" => "Split",
        "Loop" => "While",
        // A child workflow run in place is a call of `workflow.<id>/run`,
        // which no declaration gives a kind: its kind is the call's name.
        child if child.starts_with("workflow.") && child.ends_with("/run") => "EmbedWorkflow",
        other => other,
    }
}

/// A module's steps as the views of a run list them: in the module's order,
/// each with the loops it is inside.
///
/// A step in a loop is reported once a pass, in the pass's scope (a frame
/// path, `rows~0.while-1~2`), and `loop_path` names the steps that count
/// those passes, so a pass is matched to its step
/// (`checkpoint_scope::scope_id_matches_loop_path`). An entry no step counts
/// (parallel bodies at the root) is in no key and no scope, and in no loop
/// path. The steps of a child workflow run in place are steps of the module
/// like any other, under the ids the run reports (`<call>-<step>`).
pub(crate) fn ordered_module_steps(steps: &[LispModuleStep]) -> Vec<OrderedWorkflowStep> {
    let type_of = |step_id: &str| {
        steps
            .iter()
            .find(|step| step.step_id == step_id)
            .map_or("While", |step| step_type(&step.kind))
            .to_string()
    };
    steps
        .iter()
        .enumerate()
        .map(|(at, step)| {
            let step_type = step_type(&step.kind).to_string();
            let agent = step
                .effect
                .as_deref()
                .filter(|_| step_type == "Agent")
                .and_then(|effect| effect.split_once('/'))
                .map(|(agent, _)| runtara_dsl::agent_meta::canonical_agent_id(agent));
            let kind_label = match (&agent, step_type.as_str()) {
                (Some(agent), _) => format_connection_display_name(agent),
                (None, "EmbedWorkflow") => "Workflow".to_string(),
                (None, "WaitForSignal") => "Decision".to_string(),
                (None, other) => other.to_string(),
            };
            let loop_path: Vec<(String, String)> = step
                .path
                .iter()
                .flatten()
                .map(|step_id| (type_of(step_id), step_id.clone()))
                .collect();
            // The outermost step around this one: its keys' first frame.
            let mut root = at;
            let mut hops = 0;
            while let Some(parent) = steps[root].parent.map(|p| p as usize)
                && parent < steps.len()
                && hops < steps.len()
            {
                root = parent;
                hops += 1;
            }
            let root_step_id = steps[root].step_id.clone();
            let explicit_name = step.name.clone().filter(|name| !name.trim().is_empty());
            // The console shows a step's name where it has one an author gave:
            // a `:name`, or an ID made from an `:id` or a binding.
            let named = step.id_from_name || explicit_name.is_some();
            OrderedWorkflowStep {
                step_id: step.step_id.clone(),
                number: (at + 1) as i32,
                step_name: explicit_name.unwrap_or_else(|| step.step_id.clone()),
                step_type,
                kind_label,
                effect: step.effect.clone(),
                // A connection is an option of the call, which the
                // description does not carry.
                connection_id: None,
                root_step_id,
                loop_path,
                named,
                continuation_of: step.continuation_of.clone(),
            }
        })
        .collect()
}

/// Why a run compiled to a module is not retried from a step, when its
/// image does not say what such a retry clears.
///
/// A retry clears what the run recorded of the step and of everything after
/// it. A module's records are under durability keys, named from the
/// module's steps ([`ModuleRecord::retry`]). An image recorded before its sites were
/// kept cannot name them: left in place, the run would be launched again,
/// replay every outcome it recorded and end where it failed.
pub(crate) const RETRY_REFUSED: &str = "This run's workflow was compiled \
     by a build whose images do not record what a retry \
     clears, and such a run cannot be retried from a step: it would replay what it \
     recorded to the same failure. Start a new run instead.";

/// The steps of the workflow the end-to-end test of the component route runs
/// (`VIEWED` in `runtara-workflows`' `tests/lisp_component/mod.rs`), as its
/// artifact names them there: what the tests of the server's views read.
///
/// ```text
/// (do (if flag (log "a") (log "b"))
///     (let [rows (mapv (fn [n] (loop [k 0] .. (set-state {:k k} {:id "note"}) ..)) items)
///           caught (try (fn [] (fail ..)) (fn [err] (log "caught")))
///           last (rand-int bound {:id "last"})]
///       {:rows rows}))
/// ```
#[cfg(test)]
pub(crate) fn viewed_steps() -> Vec<LispModuleStep> {
    steps_of_description(&serde_json::json!({
        "steps": [
            {"stepId": "call-1", "kind": "Log", "name": null, "path": []},
            {"stepId": "call-2", "kind": "Log", "name": null, "path": []},
            {"stepId": "rows", "kind": "Each", "name": "Every row", "path": [], "named": true},
            {"stepId": "while-3", "kind": "Loop", "name": null, "path": [2], "parent": 2},
            {"stepId": "note", "kind": "SetState", "name": null, "path": [2, 3], "parent": 3,
             "named": true},
            {"stepId": "call-4", "kind": "Log", "name": null, "path": []},
            {"stepId": "last", "kind": "Journal", "name": null, "path": [], "named": true},
        ],
        "sites": [],
    }))
    .expect("a description")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn description() -> Value {
        json!({
            "steps": [
                {"stepId": "rows", "kind": "Each", "name": "Every row", "path": [], "named": true,
                 "effect": null, "resultUsed": true, "caught": false},
                {"stepId": "order", "kind": "Agent", "name": null, "path": [0], "parent": 0,
                 "named": true, "effect": "shopify/get-order", "resultUsed": true,
                 "caught": false},
                {"stepId": "while-2", "kind": "Loop", "name": null, "path": [0], "parent": 0,
                 "effect": null, "resultUsed": false, "caught": false},
                {"stepId": "call-3", "kind": "Log", "name": null, "path": [0, 2], "parent": 2,
                 "effect": "runtara.core/log", "resultUsed": false, "caught": true},
                {"stepId": "a", "kind": "Journal", "name": null, "path": [null], "named": true,
                 "effect": "runtara.core/now", "resultUsed": true, "caught": false},
            ],
            "sites": [
                {"effect": "shopify/get-order", "group": 1, "ordinal": 0, "path": [0],
                 "required": []},
                {"effect": "runtara.core/delay", "group": 1, "ordinal": 1, "path": [0],
                 "required": []},
                {"effect": "runtara.core/log", "group": 3, "ordinal": 0, "path": [0, 2],
                 "required": []},
                {"effect": "runtara.core/now", "group": 4, "ordinal": 0, "path": [null],
                 "required": []},
            ],
        })
    }

    #[test]
    fn a_description_s_steps_are_listed_with_the_loops_each_is_inside() {
        let steps = steps_of_description(&description()).unwrap();
        // The step's effect is the compiler's word: a retried call's step
        // calls the agent, not the delay between attempts.
        assert_eq!(steps[1].effect.as_deref(), Some("shopify/get-order"));
        assert_eq!(steps[3].effect.as_deref(), Some("runtara.core/log"));
        assert_eq!(steps[0].effect, None);
        // This description is one written before `idFrom`: `named` says it.
        assert!(steps[1].id_from_name);
        assert!(!steps[2].id_from_name);
        assert!(steps[1].result_used && !steps[2].result_used);
        assert!(steps[3].caught && !steps[1].caught);

        let ordered = ordered_module_steps(&steps);
        let row = |at: usize| {
            let step = &ordered[at];
            (
                step.number,
                step.step_id.as_str(),
                step.step_name.as_str(),
                step.step_type.as_str(),
                step.kind_label.as_str(),
                step.root_step_id.as_str(),
            )
        };
        assert_eq!(row(0), (1, "rows", "Every row", "Split", "Split", "rows"));
        assert_eq!(row(1), (2, "order", "order", "Agent", "Shopify", "rows"));
        assert_eq!(ordered[0].effect, None);
        assert_eq!(ordered[1].effect.as_deref(), Some("shopify/get-order"));
        assert_eq!(ordered[3].effect.as_deref(), Some("runtara.core/log"));
        assert_eq!(row(2), (3, "while-2", "while-2", "While", "While", "rows"));
        assert_eq!(row(3), (4, "call-3", "call-3", "Log", "Log", "rows"));
        assert!(ordered[0].loop_path.is_empty());
        assert_eq!(ordered[1].loop_path, [("Split".into(), "rows".into())]);
        assert_eq!(
            ordered[3].loop_path,
            [
                ("Split".into(), "rows".into()),
                ("While".into(), "while-2".into())
            ]
        );
        // Parallel bodies at the root are counted by no step: no key and no
        // scope names that entry.
        assert!(ordered[4].loop_path.is_empty());
        assert_eq!(ordered[4].root_step_id, "a");
        assert!(ordered[1].named && !ordered[3].named);
        assert_eq!(ordered[1].continuation_of, None);
    }

    /// The pass a step reports itself in is matched to the step's loops.
    #[test]
    fn a_pass_s_scope_matches_the_loops_of_its_step() {
        use runtara_component_host::lisp_module::ModuleDescription;
        use runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path;
        let module = ModuleDescription::keyed(&description()).unwrap();
        let steps = steps_of_description(&description()).unwrap();
        let ordered = ordered_module_steps(&steps);
        for (group, mirrored) in ordered.iter().enumerate() {
            let pass: Vec<u32> = (0..steps[group].path.len() as u32)
                .map(|depth| depth + 7)
                .collect();
            let (Some(scope), _) = module.scopes(group as u32, &pass) else {
                assert!(mirrored.loop_path.is_empty(), "{}", mirrored.step_id);
                continue;
            };
            assert!(
                scope_id_matches_loop_path(&scope, &mirrored.loop_path, None, None),
                "{scope} against {:?}",
                mirrored.loop_path
            );
        }
        assert_eq!(
            module.scopes(3, &[7, 8]),
            (
                Some("rows~7.while-2~8".to_string()),
                Some("rows~7".to_string())
            )
        );
        assert_eq!(module.scopes(4, &[1]), (None, None));
    }

    #[test]
    fn a_child_run_in_place_is_a_workflow_step() {
        let steps = steps_of_description(&json!({
            "steps": [
                {"stepId": "first", "kind": "workflow.pricing/run", "name": null, "path": [],
                 "effect": "workflow.pricing/run"},
                {"stepId": "first-page", "kind": "Agent", "name": null, "path": [], "parent": 0,
                 "effect": "http/http-request"},
                {"stepId": "answer", "kind": "WaitForSignal", "name": null, "path": [],
                 "effect": "runtara.core/wait-for-signal"},
            ],
            "sites": [
                {"effect": "http/http-request", "group": 1, "ordinal": 0, "required": []},
            ],
        }))
        .unwrap();
        let listed: Vec<(String, String, String, String)> = ordered_module_steps(&steps)
            .into_iter()
            .map(|step| {
                (
                    step.step_id,
                    step.step_type,
                    step.kind_label,
                    step.root_step_id,
                )
            })
            .collect();
        let row = |id: &str, kind: &str, label: &str, root: &str| {
            (id.into(), kind.into(), label.into(), root.into())
        };
        assert_eq!(
            listed,
            [
                row("first", "EmbedWorkflow", "Workflow", "first"),
                row("first-page", "Agent", "Http", "first"),
                row("answer", "WaitForSignal", "Decision", "answer"),
            ]
        );
    }

    /// What a retry from a step clears: the outermost step around the one
    /// asked for with everything inside it, and every step after it that no
    /// other step is around; nothing of a step before.
    #[test]
    fn a_retry_clears_the_outermost_step_around_the_one_asked_for_and_what_follows() {
        // (do (log) (mapv (fn [n] (loop .. (set-state) (ask) ..)) items) (child (page)) (wait-all))
        let description = json!({
            "steps": [
                {"stepId": "call-1", "kind": "Log", "name": null, "path": [], "parent": null},
                {"stepId": "rows", "kind": "Each", "name": null, "path": [], "parent": null},
                {"stepId": "while-2", "kind": "Loop", "name": null, "path": [1], "parent": 1},
                {"stepId": "note", "kind": "SetState", "name": null, "path": [1, 2], "parent": 2},
                {"stepId": "ask", "kind": "WaitForSignal", "name": null, "path": [1, 2],
                 "parent": 2},
                {"stepId": "first", "kind": "workflow.pricing/run", "name": null, "path": [],
                 "parent": null},
                {"stepId": "first-page", "kind": "Agent", "name": null, "path": [], "parent": 5},
                {"stepId": "others", "kind": "WaitForInstances", "name": null, "path": [],
                 "parent": null},
            ],
            "sites": [
                {"effect": "runtara.core/log", "group": 0, "path": [], "required": []},
                {"effect": "runtara.core/set-state", "group": 3, "path": [1, 2], "required": []},
                {"effect": "runtara.core/wait-for-signal", "group": 4, "path": [1, 2],
                 "required": []},
                {"effect": "http/http-request", "group": 6, "path": [], "required": []},
                {"effect": "runtara.core/delay", "group": 6, "path": [], "required": []},
                {"effect": "runtara.core/wait-for-instances", "group": 7, "path": [],
                 "required": []},
                {"effect": "runtara.core/now", "group": null, "path": [], "required": []},
            ],
        });
        let record = ModuleRecord {
            steps: steps_of_description(&description).unwrap(),
            sites: sites_of_description(&description),
        };
        assert_eq!(record.steps[3].parent, Some(2));
        let cleared = |from_step: i32| -> (i32, Vec<String>) {
            let retry = record.retry(from_step).unwrap();
            (
                retry.first_step,
                retry
                    .record_targets
                    .iter()
                    .map(|target| target.frame_path.clone())
                    .collect(),
            )
        };

        // From the wait inside the loop inside the mapping form: the mapping
        // form is run again whole, with all that follows it. The log before
        // it keeps its records.
        assert_eq!(
            cleared(5),
            (2, vec!["rows".into(), "first".into(), "others".into()])
        );
        // From the child's own step: the child's call and what follows.
        assert_eq!(cleared(7), (6, vec!["first".into(), "others".into()]));
        // From the last step: that step alone.
        assert_eq!(cleared(8), (8, vec!["others".into()]));
        assert_eq!(record.retry(9), None);
        assert_eq!(record.retry(0), None);

        // What each pass recorded elsewhere is named by its records: a state
        // write's, a wait's, a child run's call.
        let retry = record.retry(2).unwrap();
        let mut noted = runtara_core::persistence::RetryRecordsCleared::default();
        for key in [
            "call-1",
            "call-1_e0",
            "rows~0.while-2~2.note_s",
            "rows~0.while-2~2.ask_w",
            "first.first-page_d",
            "others_w",
        ] {
            noted.note(&retry.record_targets, key);
        }
        let hash = runtara_core::persistence::checkpoint_scope::state_operation_id_hash;
        assert_eq!(
            noted.state_operation_ids,
            [
                runtara_component_host::run_state_host::state_operation_id(
                    "rows~0.while-2~2.note_s"
                )
                .unwrap()
            ]
            .into()
        );
        assert_eq!(
            noted.signal_ids,
            ["rows~0.while-2~2.ask_w".to_string(), "others_w".to_string()].into()
        );
        assert_eq!(
            noted.wait_ids,
            [
                hash("rows~0.while-2~2.ask_w"),
                hash("others_w"),
                hash("first.first-page")
            ]
            .into()
        );

        // An image recorded before its sites were kept says nothing of them.
        let before = ModuleRecord {
            sites: None,
            ..record.clone()
        };
        assert_eq!(before.retry(2), None);
    }
    #[test]
    fn an_image_says_which_lowering_compiled_it() {
        let image = |metadata: Value| ImageSummary {
            image_id: "image".into(),
            tenant_id: "tenant".into(),
            name: "workflow:1".into(),
            description: None,
            created_at: chrono::Utc::now(),
            metadata: Some(metadata),
        };
        let steps = steps_of_description(&description()).unwrap();
        let compiled_to_a_module = image(json!({
            "workflow": {"loweringMode": "x", IMAGE_RECORD: {"steps": steps}}
        }));
        assert_eq!(steps_of_image(&compiled_to_a_module), Some(steps));
        // The tag an image was asked for says nothing: only its record does.
        let the_way_in_use = image(json!({
            "workflow": {"loweringMode": "x,lisp-lowering=module-v1"}
        }));
        assert_eq!(steps_of_image(&the_way_in_use), None);

        // The record is read out of the artifact that carries the description:
        // here a module with that one custom section.
        fn leb(mut n: usize, out: &mut Vec<u8>) {
            loop {
                let byte = (n & 0x7f) as u8;
                n >>= 7;
                out.push(if n == 0 { byte } else { byte | 0x80 });
                if n == 0 {
                    break;
                }
            }
        }
        let section = runtara_component_host::lisp_module::DESCRIPTION_SECTION;
        let mut body = Vec::new();
        leb(section.len(), &mut body);
        body.extend_from_slice(section.as_bytes());
        body.extend_from_slice(description().to_string().as_bytes());
        let mut artifact = b"\0asm\x01\0\0\0\0".to_vec();
        leb(body.len(), &mut artifact);
        artifact.extend_from_slice(&body);
        let record = image_record(&artifact).unwrap();
        assert_eq!(record["steps"][1]["stepId"], "order");
        assert_eq!(record["steps"][1]["path"], json!(["rows"]));
        assert_eq!(record["steps"][1]["effect"], "shopify/get-order");
        // And its effect sites, each with the step it is in: what a retry
        // from a step names the run's records by.
        // Its record is numbered by its place among its step's sites.
        assert_eq!(
            record["sites"][2],
            json!({"effect": "runtara.core/log", "step": 3, "ordinal": 0})
        );
        assert_eq!(record["sites"][1]["ordinal"], 1);
        assert_eq!(record["steps"][2]["resultUsed"], false);
        assert_eq!(record["steps"][3]["caught"], true);
        // An image recorded before steps said so reads what authorizes
        // nothing: the value used, the error caught.
        let older: LispModuleStep =
            serde_json::from_value(json!({"stepId": "a", "kind": "Journal"})).unwrap();
        assert!(older.result_used && older.caught);
        let older: LispModuleSite =
            serde_json::from_value(json!({"effect": "runtara.core/now"})).unwrap();
        assert_eq!(older.ordinal, None);
        let kept = record_of_image(&image(json!({"workflow": {IMAGE_RECORD: record}}))).unwrap();
        assert_eq!(kept.sites.as_ref().map(Vec::len), Some(4));
        assert_eq!(record_of_image(&compiled_to_a_module).unwrap().sites, None);
        assert_eq!(image_record(b"\0asm\x01\0\0\0"), None);
    }

    #[test]
    fn explicit_name_sets_named_even_when_step_id_was_unnamed() {
        let steps = steps_of_description(&json!({
            "steps": [
                {
                    "stepId": "call-1",
                    "kind": "Agent",
                    "name": "Ask #order-desk",
                    "path": [],
                    "idFrom": "derived",
                    "effect": "slack/post-message",
                },
                {
                    "stepId": "call-2",
                    "kind": "Agent",
                    "name": "   ",
                    "path": [],
                    "idFrom": "derived",
                    "effect": "http/http-request",
                },
                {
                    "stepId": "explicit_id",
                    "kind": "Agent",
                    "name": "   ",
                    "path": [],
                    "idFrom": "name",
                    "effect": "http/http-request",
                },
            ],
            "sites": [],
        }))
        .unwrap();

        let ordered = ordered_module_steps(&steps);
        assert_eq!(ordered.len(), 3);

        assert_eq!(ordered[0].step_id, "call-1");
        assert_eq!(ordered[0].step_name, "Ask #order-desk");
        assert!(ordered[0].named);

        assert_eq!(ordered[1].step_id, "call-2");
        assert_eq!(ordered[1].step_name, "call-2");
        assert!(!ordered[1].named);

        assert_eq!(ordered[2].step_id, "explicit_id");
        assert_eq!(ordered[2].step_name, "explicit_id");
        assert!(ordered[2].named);
    }

    #[test]
    fn a_step_kept_before_id_from_reads_its_named() {
        let kept: LispModuleStep = serde_json::from_value(json!({
            "stepId": "order", "kind": "Agent", "named": true,
        }))
        .unwrap();
        assert!(kept.id_from_name);
        let now = serde_json::to_value(&kept).unwrap();
        assert_eq!(now["idFromName"], true);
        assert!(now.get("named").is_none());
    }
}
