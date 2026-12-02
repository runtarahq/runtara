// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The steps of a workflow the module lowering compiled
//! (`docs/lisp-module.md`), as the server's views of a run name them.
//!
//! A run compiled the way in use reports its steps under the ids of that
//! lowering, which [`super::spaces::ordered_workflow_steps`] mirrors from the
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

/// What stands in a pass's id (`sc_<step>_<index>`) for an entry no step
/// counts: parallel bodies at the root. The runtime modules write the same
/// (`runtara_component_host::lisp_module::scope_id`).
const NO_STEP: &str = "run";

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
    /// for an agent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// The place in the record's steps of the step this one is directly
    /// inside; `None` for a step no other is around.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
}

/// One effect site of a compiled module, as its image records it. A site's
/// place in the record is the id its run records it under (`e/<site>`), as a
/// step's place is its own (`g/<step>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LispModuleSite {
    /// The effect called.
    pub effect: String,
    /// The place in the record's steps of the step the site is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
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
    /// The records the run keeps under its plug's keys, to clear.
    pub record_targets: Vec<runtara_core::persistence::RetryRecordTarget>,
}

impl ModuleRecord {
    /// What a retry of the run `instance_id` from the step numbered
    /// `from_step` clears. `None` when the image does not record its sites,
    /// or has no such step.
    ///
    /// The rule is that of the way in use: the whole of the outermost step
    /// around the one asked for (a loop with every pass, a child workflow
    /// with every step), and every step after it in the program. The plug
    /// replays a run from its start, taking each recorded outcome where it
    /// has one, so what is cleared is what runs again
    /// (`runtara_component_host::lisp_module::first_retried_step`,
    /// `retried_records`).
    pub fn retry(&self, from_step: i32, instance_id: &str) -> Option<ModuleRetry> {
        use runtara_component_host::lisp_module::{first_retried_step, retried_records};
        let sites = self.sites.as_ref()?;
        let from = usize::try_from(from_step.checked_sub(1)?).ok()?;
        if from >= self.steps.len() {
            return None;
        }
        let parents: Vec<Option<u32>> = self.steps.iter().map(|step| step.parent).collect();
        let first = first_retried_step(&parents, from);
        let step_ids: Vec<String> = self.steps.iter().map(|s| s.step_id.clone()).collect();
        let sites: Vec<(String, Option<u32>)> = sites
            .iter()
            .map(|site| (site.effect.clone(), site.step))
            .collect();
        let record_targets = retried_records(&step_ids, &sites, first, instance_id)
            .into_iter()
            .map(|records| runtara_core::persistence::RetryRecordTarget {
                checkpoint_prefix: records.checkpoint_prefix,
                state_key: records.state_key,
                signal_id: records.signal_id,
                wait_key: records.wait_key,
            })
            .collect();
        Some(ModuleRetry {
            first_step: (first + 1) as i32,
            record_targets,
        })
    }
}

/// The steps a description names, each with the effect it calls.
pub(crate) fn steps_of_description(description: &Value) -> Option<Vec<LispModuleStep>> {
    let steps =
        runtara_component_host::lisp_module::ModuleDescription::steps_of(description).ok()?;
    let mut steps: Vec<LispModuleStep> = steps
        .into_iter()
        .map(|step| LispModuleStep {
            step_id: step.step_id,
            kind: step.kind,
            name: step.name,
            path: step.path,
            effect: None,
            parent: step.parent,
        })
        .collect();
    for site in description["sites"].as_array().into_iter().flatten() {
        let (Some(effect), Some(step)) = (
            site["effect"].as_str(),
            site["group"]
                .as_u64()
                .and_then(|group| steps.get_mut(group as usize)),
        ) else {
            continue;
        };
        // A step's own call, over the engine's that a form put around it (the
        // delay between a retried call's attempts).
        let own = |effect: &str| !effect.starts_with("runtara.core/");
        if step
            .effect
            .as_deref()
            .is_none_or(|had| !own(had) && own(effect))
        {
            step.effect = Some(effect.to_string());
        }
    }
    Some(steps)
}

/// The effect sites a description names, each with the step it is in.
fn sites_of_description(description: &Value) -> Vec<LispModuleSite> {
    description["sites"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|site| LispModuleSite {
            effect: site["effect"].as_str().unwrap_or_default().to_string(),
            step: site["group"].as_u64().map(|group| group as u32),
        })
        .collect()
}

/// What an image keeps of the module in `artifact`: its steps and its effect
/// sites. `None` when the artifact carries no description, which is a
/// workflow compiled the way in use.
pub(crate) fn image_record(artifact: &[u8]) -> Option<Value> {
    let description = runtara_component_host::workflow_manifest::lisp_description(artifact)?;
    let steps = steps_of_description(&description)?;
    let sites = sites_of_description(&description);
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
/// A step in a loop is reported once a pass, in the pass's scope
/// (`sc_<step>_<index>` for each entry of its path), and `loop_path` names
/// the same steps, so a pass is matched to its step as the way in use
/// matches it. A child workflow run in place and the AI agent's calls are
/// steps of the module like any other, under the ids the run reports
/// (`<call>/<step>`, `<agent>.turn`, `<agent>.tool.<name>`).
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
                (None, "AiAgent") => "AI Agent".to_string(),
                (None, "EmbedWorkflow") => "Workflow".to_string(),
                (None, "WaitForSignal") => "Decision".to_string(),
                (None, other) => other.to_string(),
            };
            let loop_path: Vec<(String, String)> = step
                .path
                .iter()
                .map(|counted_in| match counted_in {
                    Some(step_id) => (type_of(step_id), step_id.clone()),
                    None => ("Parallel".to_string(), NO_STEP.to_string()),
                })
                .collect();
            let root_step_id = step
                .path
                .iter()
                .flatten()
                .next()
                .unwrap_or(&step.step_id)
                .clone();
            OrderedWorkflowStep {
                step_id: step.step_id.clone(),
                number: (at + 1) as i32,
                step_name: step
                    .name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| step.step_id.clone()),
                step_type,
                kind_label,
                // A connection is an option of the call, which the
                // description does not carry.
                connection_id: None,
                root_step_id,
                loop_path,
                graph_scope: Vec::new(),
            }
        })
        .collect()
}

/// Why a run compiled to a module is not retried from a step, when its
/// image does not say what such a retry clears.
///
/// A retry clears what the run recorded of the step and of everything after
/// it. A module's plug records under keys of its own (`e/<site>/<path>`,
/// `g/<group>/<path>`), which are named from the module's steps and effect
/// sites ([`ModuleRecord::retry`]). An image recorded before its sites were
/// kept cannot name them: left in place, the run would be launched again,
/// replay every outcome it recorded and end where it failed.
pub(crate) const RETRY_REFUSED: &str = "This run's workflow was compiled to a module \
     (RUNTARA_LISP_LOWERING=module) by a build whose images do not record what a retry \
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
            {"stepId": "Call:2", "kind": "Log", "name": null, "path": []},
            {"stepId": "Call:3", "kind": "Log", "name": null, "path": []},
            {"stepId": "rows", "kind": "Each", "name": "Every row", "path": []},
            {"stepId": "While:4", "kind": "Loop", "name": null, "path": [2]},
            {"stepId": "note", "kind": "SetState", "name": null, "path": [2, 3]},
            {"stepId": "Call:6", "kind": "Log", "name": null, "path": []},
            {"stepId": "last", "kind": "Journal", "name": null, "path": []},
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
                {"stepId": "rows", "kind": "Each", "name": "Every row", "path": []},
                {"stepId": "order", "kind": "Agent", "name": null, "path": [0]},
                {"stepId": "While:2", "kind": "Loop", "name": null, "path": [0]},
                {"stepId": "Call:3", "kind": "Log", "name": null, "path": [0, 2]},
                {"stepId": "a", "kind": "Journal", "name": null, "path": [null]},
            ],
            "sites": [
                {"effect": "shopify/get-order", "group": 1, "required": []},
                {"effect": "runtara.core/delay", "group": 1, "required": []},
                {"effect": "runtara.core/log", "group": 3, "required": []},
                {"effect": "runtara.core/now", "group": 4, "required": []},
            ],
        })
    }

    #[test]
    fn a_description_s_steps_are_listed_with_the_loops_each_is_inside() {
        let steps = steps_of_description(&description()).unwrap();
        // A retried call's step calls the agent, not the delay between attempts.
        assert_eq!(steps[1].effect.as_deref(), Some("shopify/get-order"));
        assert_eq!(steps[3].effect.as_deref(), Some("runtara.core/log"));
        assert_eq!(steps[0].effect, None);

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
        assert_eq!(row(2), (3, "While:2", "While:2", "While", "While", "rows"));
        assert_eq!(row(3), (4, "Call:3", "Call:3", "Log", "Log", "rows"));
        assert!(ordered[0].loop_path.is_empty());
        assert_eq!(ordered[1].loop_path, [("Split".into(), "rows".into())]);
        assert_eq!(
            ordered[3].loop_path,
            [
                ("Split".into(), "rows".into()),
                ("While".into(), "While:2".into())
            ]
        );
        // Futures at the root are counted by no step.
        assert_eq!(ordered[4].loop_path, [("Parallel".into(), "run".into())]);
        assert_eq!(ordered[4].root_step_id, "a");
    }

    /// The pass a step reports itself in is matched to the step's loops by
    /// the rule the way in use is matched by.
    #[test]
    fn a_pass_s_scope_matches_the_loops_of_its_step() {
        use runtara_component_host::lisp_module::scope_id;
        use runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path;
        let steps = steps_of_description(&description()).unwrap();
        let ordered = ordered_module_steps(&steps);
        for (step, mirrored) in steps.iter().zip(&ordered) {
            let pass: Vec<u32> = (0..step.path.len() as u32).map(|depth| depth + 7).collect();
            let Some(scope) = scope_id(&step.path, &pass) else {
                assert!(mirrored.loop_path.is_empty(), "{}", step.step_id);
                continue;
            };
            assert!(
                scope_id_matches_loop_path(&scope, &mirrored.loop_path, None, None),
                "{scope} against {:?}",
                mirrored.loop_path
            );
        }
        assert_eq!(
            scope_id(&steps[3].path, &[7, 8]).as_deref(),
            Some("sc_rows_7_While:2_8")
        );
        assert_eq!(scope_id(&steps[4].path, &[1]).as_deref(), Some("sc_run_1"));
    }

    #[test]
    fn a_child_run_in_place_is_a_workflow_step() {
        let steps = steps_of_description(&json!({
            "steps": [
                {"stepId": "first", "kind": "workflow.pricing/run", "name": null, "path": []},
                {"stepId": "first/page", "kind": "Agent", "name": null, "path": []},
                {"stepId": "assistant", "kind": "AiAgent", "name": null, "path": []},
                {"stepId": "assistant.turn", "kind": "Agent", "name": null, "path": [2]},
                {"stepId": "answer", "kind": "WaitForSignal", "name": null, "path": []},
            ],
            "sites": [
                {"effect": "http/http-request", "group": 1, "required": []},
                {"effect": "ai-tools/chat-turn", "group": 3, "required": []},
            ],
        }))
        .unwrap();
        let listed: Vec<(String, String, String)> = ordered_module_steps(&steps)
            .into_iter()
            .map(|step| (step.step_id, step.step_type, step.kind_label))
            .collect();
        let row = |id: &str, kind: &str, label: &str| (id.into(), kind.into(), label.into());
        assert_eq!(
            listed,
            [
                row("first", "EmbedWorkflow", "Workflow"),
                row("first/page", "Agent", "Http"),
                row("assistant", "AiAgent", "AI Agent"),
                row("assistant.turn", "Agent", "Ai Tools"),
                row("answer", "WaitForSignal", "Decision"),
            ]
        );
    }

    /// What a retry from a step clears: the outermost step around the one
    /// asked for with everything inside it, and every step after it; nothing
    /// of a step before.
    #[test]
    fn a_retry_clears_the_outermost_step_around_the_one_asked_for_and_what_follows() {
        // (do (log) (mapv (fn [n] (loop .. (set-state) (ask) ..)) items) (child (page)) (wait-all))
        let description = json!({
            "steps": [
                {"stepId": "Call:1", "kind": "Log", "name": null, "path": [], "parent": null},
                {"stepId": "rows", "kind": "Each", "name": null, "path": [], "parent": null},
                {"stepId": "While:2", "kind": "Loop", "name": null, "path": [1], "parent": 1},
                {"stepId": "note", "kind": "SetState", "name": null, "path": [1, 2], "parent": 2},
                {"stepId": "ask", "kind": "WaitForSignal", "name": null, "path": [1, 2],
                 "parent": 2},
                {"stepId": "first", "kind": "workflow.pricing/run", "name": null, "path": [],
                 "parent": null},
                {"stepId": "first/page", "kind": "Agent", "name": null, "path": [], "parent": 5},
                {"stepId": "others", "kind": "WaitForInstances", "name": null, "path": [],
                 "parent": null},
            ],
            "sites": [
                {"effect": "runtara.core/log", "group": 0, "required": []},
                {"effect": "runtara.core/set-state", "group": 3, "required": []},
                {"effect": "runtara.core/wait-for-signal", "group": 4, "required": []},
                {"effect": "http/http-request", "group": 6, "required": []},
                {"effect": "runtara.core/delay", "group": 6, "required": []},
                {"effect": "runtara.core/wait-for-instances", "group": 7, "required": []},
                {"effect": "runtara.core/now", "group": null, "required": []},
            ],
        });
        let record = ModuleRecord {
            steps: steps_of_description(&description).unwrap(),
            sites: Some(sites_of_description(&description)),
        };
        assert_eq!(record.steps[3].parent, Some(2));
        let prefixes = |from_step: i32| -> (i32, Vec<String>) {
            let retry = record.retry(from_step, "run-1").unwrap();
            (
                retry.first_step,
                retry
                    .record_targets
                    .iter()
                    .map(|target| target.checkpoint_prefix.clone())
                    // A child's state is cleared by each step too
                    // (`lisp/state/<step>`), beside what is listed here.
                    .filter(|prefix| !prefix.starts_with("lisp/state/"))
                    .collect(),
            )
        };

        // From the wait inside the loop inside the mapping form: the mapping
        // form is run again whole, with all that follows it. The log before
        // it keeps its records.
        let (first, cleared) = prefixes(5);
        assert_eq!(first, 2);
        assert_eq!(
            cleared,
            [
                "g/1",
                "g/2",
                "g/3",
                "g/4",
                "g/5",
                "g/6",
                "g/7",
                "e/1",
                "lisp/wait/2",
                "e/2",
                "lisp/deadline/3",
                "e/3",
                "lisp/delay/4",
                "e/4",
                "lisp/wait/5",
                "e/5",
            ]
        );
        // From the child's own step: the child's call and what follows.
        let (first, cleared) = prefixes(7);
        assert_eq!(first, 6);
        assert_eq!(
            cleared,
            [
                "g/5",
                "g/6",
                "g/7",
                "lisp/deadline/3",
                "e/3",
                "lisp/delay/4",
                "e/4",
                "lisp/wait/5",
                "e/5"
            ]
        );
        // From the last step: that step alone.
        assert_eq!(
            prefixes(8),
            (8, vec!["g/7".into(), "lisp/wait/5".into(), "e/5".into()])
        );
        assert_eq!(record.retry(9, "run-1"), None);
        assert_eq!(record.retry(0, "run-1"), None);

        // What each pass recorded elsewhere is named by the pass: the keys
        // are those the runtime module gives the run's services.
        let retry = record.retry(2, "run-1").unwrap();
        let target = |prefix: &str| {
            retry
                .record_targets
                .iter()
                .find(|target| target.checkpoint_prefix == prefix)
                .unwrap()
                .clone()
        };
        assert_eq!(
            target("e/1").state_key.as_deref(),
            Some(r#"runtara:v2:["state","",[],[{path}],[[],"note"]]"#)
        );
        assert_eq!(
            target("lisp/wait/2").signal_id.as_deref(),
            Some(r#"runtara:v2:["wait","",[],[{path}],[[],"ask","run-1"]]"#)
        );
        assert_eq!(
            target("lisp/wait/5").wait_key.as_deref(),
            Some(r#"runtara:v2:["wait-instances","",[],[{path}],[[],"others"]]"#)
        );
        // A call of a workflow published as an agent keeps which child it
        // started where an agent's call keeps its deadline, and waits for
        // the child under the call's own key.
        assert_eq!(
            target("lisp/deadline/3").wait_key.as_deref(),
            Some(r#"runtara:v2:["agent","",[],[{path}],[[],"first/page"]]"#)
        );
        let mut cleared = runtara_core::persistence::RetryRecordsCleared::default();
        cleared.note(&retry.record_targets, "e/1/0/2");
        cleared.note(&retry.record_targets, "lisp/wait/2/0/2");
        assert_eq!(
            cleared.state_operation_ids,
            [runtara_component_host::run_state_host::state_operation_id(
                r#"runtara:v2:["state","",[],[0,2],[[],"note"]]"#
            )
            .unwrap()]
            .into()
        );
        assert_eq!(
            cleared.signal_ids,
            [r#"runtara:v2:["wait","",[],[0,2],[[],"ask","run-1"]]"#.to_string()].into()
        );

        // An image recorded before its sites were kept says nothing of them.
        let before = ModuleRecord {
            sites: None,
            ..record.clone()
        };
        assert_eq!(before.retry(2, "run-1"), None);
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
        assert_eq!(
            record["sites"][2],
            json!({"effect": "runtara.core/log", "step": 3})
        );
        let kept = record_of_image(&image(json!({"workflow": {IMAGE_RECORD: record}}))).unwrap();
        assert_eq!(kept.sites.as_ref().map(Vec::len), Some(4));
        assert_eq!(record_of_image(&compiled_to_a_module).unwrap().sites, None);
        assert_eq!(image_record(b"\0asm\x01\0\0\0"), None);
    }
}
