// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compiles a workflow with the Runtara Lisp compiler into the core module
//! that becomes a workflow component: one of the world every workflow's
//! logic has, composed and run as any workflow is.
//!
//! The module is linked with `runtara-lisp-component`: that runtime
//! module answers the engine's own effects itself, reaches the run's services
//! through `runtara:api`, and has the workflow's entry.
//!
//! An agent is a component of its own. The module imports the `invoke` of
//! each agent the workflow calls, and the composition wires each import to
//! its agent. The runtime module is built once and knows no agent: every
//! agent's call goes to its one function `runtara_effect.agent`, handed the
//! import to call ([`component_effect_declarations`]).
//!
//! A workflow published as an agent is no component of the workflow's: a
//! call of it runs the published workflow as a child run, and the module
//! carries which workflow each such effect starts. An agent that may suspend
//! is called inside an operation of the run's: the module carries which
//! effects those are ([`ComponentSettings`]). What this route cannot compile
//! (`docs/lisp-module.md`) is refused, and says which.
//! The calls of parallel bodies overlap: an agent's effect is declared with a
//! `start` import, which the runtime module answers beside `runtara.wait` and
//! `runtara.take`, over the agent's `invoke` lowered asynchronously.

use std::collections::{BTreeMap, HashMap};

use runtara_compiler::workflow::{Role, compile_kernel_carrying};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_lisp::ImportName;
use runtara_lisp_forms::lower_workflow_with;

use crate::lisp_declarations::{CORE_NAMESPACE, child_run_binding, component_effect_declarations};
/// A workflow compiled to a core module with its JSON description and fingerprint.
#[derive(Debug, Clone)]
pub struct CompiledLispModule {
    /// The wasm core module.
    pub module: Vec<u8>,
    /// The description, as JSON.
    pub description: serde_json::Value,
    /// What identifies everything the module was made from.
    pub fingerprint: String,
}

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

/// What a compiled workflow carries to the runtime module, which is built
/// once for every workflow: the settings fixed when this one is compiled, as
/// a JSON object. The runtime module reads it when the run starts
/// (`runtara-lisp-component`'s `CARRIED_TRACK_EVENTS`); nothing is carried
/// where every setting is off, so such a module is what it was before any
/// could be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ComponentSettings {
    /// Whether a run reports each step as events of the run
    /// (`step_debug_start`, `step_debug_end`): what the way in use compiles
    /// in under the same name, whatever a launch says.
    pub track_events: bool,
}

impl ComponentSettings {
    /// The text a module carries: the settings that are on, the effects of
    /// the workflow whose agent may suspend (`suspending`, each
    /// `<agent>/<capability>`), which the runtime module calls inside an
    /// operation, those that do not suspend and are called inside one all the
    /// same (`operationScoped`: the control agent's), and those that are a
    /// workflow published as an agent (`childRuns`, each with the child run
    /// it starts). `None` where there is nothing to say.
    fn carried(
        self,
        suspending: &[String],
        operation_scoped: &[String],
        child_runs: &BTreeMap<String, String>,
        header: &Header,
    ) -> Option<String> {
        let mut carried = serde_json::Map::new();
        if self.track_events {
            carried.insert("trackEvents".into(), true.into());
        }
        if !suspending.is_empty() {
            carried.insert("suspending".into(), suspending.into());
        }
        if !operation_scoped.is_empty() {
            carried.insert("operationScoped".into(), operation_scoped.into());
        }
        if !child_runs.is_empty() {
            carried.insert("childRuns".into(), serde_json::json!(child_runs));
        }
        if !header.durable {
            carried.insert("durable".into(), false.into());
        }
        if !header.deadlines.is_empty() {
            carried.insert("deadlines".into(), header.deadlines.clone().into());
        }
        if !header.state.is_empty() {
            carried.insert("state".into(), header.state.clone().into());
        }
        (!carried.is_empty()).then(|| serde_json::Value::Object(carried).to_string())
    }
}

/// What the runtime module is told of the workflow's header, and of the
/// headers of the children run in place: Runtara's settings, which the
/// language does not read.
#[derive(Debug, Default)]
struct Header {
    /// `:durable`, which a workflow has unless its header says otherwise.
    durable: bool,
    /// The state fields declared (`:state`), each as `{type, enum, format}`:
    /// the workflow's own under `""`, each child's under its id.
    state: serde_json::Map<String, serde_json::Value>,
    /// The steps that have a time limit of their own (`:timeout-ms` on a
    /// mapping form or a loop), by id: no setting of the header's, and told
    /// to the runtime module beside them.
    deadlines: Vec<String>,
}

impl Header {
    fn read(
        workflow: &runtara_lisp::ast::LispWorkflow,
        children: &HashMap<String, String>,
    ) -> Result<Self, String> {
        use runtara_dsl::lisp_steps::settings::read_settings;
        let fields = |workflow: &runtara_lisp::ast::LispWorkflow| -> Result<_, String> {
            let settings = read_settings(workflow).map_err(|d| d.to_string())?;
            let fields: serde_json::Map<String, serde_json::Value> = settings
                .state
                .iter()
                .map(|(name, field)| (name.clone(), field.to_schema_json()))
                .collect();
            Ok((settings.durable.unwrap_or(true), fields))
        };
        let (durable, own) = fields(workflow)?;
        let mut state = serde_json::Map::new();
        if !own.is_empty() {
            state.insert(String::new(), own.into());
        }
        for (id, source) in children {
            // A child that does not parse is refused where it is lowered.
            if let Ok(child) = runtara_lisp::parse_workflow(source)
                && let Ok((_, declared)) = fields(&child)
                && !declared.is_empty()
            {
                state.insert(id.clone(), declared.into());
            }
        }
        Ok(Self {
            durable,
            state,
            deadlines: Vec::new(),
        })
    }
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
    /// The workflows published as agents the workflow calls, by agent id:
    /// each call runs one as a child run, and none is composed in.
    pub workflow_agents: Vec<String>,
    /// For a dry run, those of [`Self::agents`] the mock agent stands for.
    pub mocked: std::collections::BTreeSet<String>,
}

/// Compile `source` against Runtara's runtime module for a component.
/// `children` is the source of each workflow it may run in place, by id.
/// `component_ids` gives the id of an agent's component where it is not the
/// agent's namespace in `catalog`.
///
/// The module exports the workflow's entry, and imports `runtara:api` and the
/// `invoke` of each agent it calls:
/// [`crate::direct_wasm::compose_lisp_component`] makes the artifact of it.
///
/// With `dry_run` the module is built for a dry run: its steps are reported
/// as events, the calls of parallel bodies are made in order, and every
/// agent it calls but those kept real is to be composed as the mock agent
/// ([`CompiledLispComponent::mocked`]), a workflow published as an agent
/// among them.
pub fn compile_lisp_component_module(
    source: &str,
    children: &HashMap<String, String>,
    catalog: &AgentCatalog,
    component_ids: &HashMap<String, String>,
    runtime_module: &[u8],
    settings: ComponentSettings,
    dry_run: Option<&crate::direct_wasm::DryRunCompile>,
) -> Result<CompiledLispComponent, String> {
    let settings = ComponentSettings {
        track_events: settings.track_events || dry_run.is_some(),
    };
    // An agent's `invoke` is imported lowered asynchronously: the runtime
    // module starts a call and waits on those it started together.
    let component_of = |agent: &str| {
        component_ids
            .get(agent)
            .cloned()
            .unwrap_or_else(|| agent.to_string())
    };
    let declarations = component_effect_declarations(
        catalog,
        &|agent| {
            ImportName::new(
                &agent_interface(&component_of(agent)),
                "[async-lower]invoke",
            )
        },
        dry_run.is_some(),
    );
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    let workflow = runtara_lisp::parse_workflow(source).map_err(|d| format!("parse error: {d}"))?;
    let mut header = Header::read(&workflow, children)?;
    let body = lower_workflow_with(&workflow, &declarations, &forms).map_err(|e| e.to_string())?;
    body.walk(&mut |expression| {
        if let runtara_lisp_forms::GExpr::Group {
            step: Some(step),
            body,
            ..
        } = expression
            && matches!(**body, runtara_lisp_forms::GExpr::Deadline { .. })
        {
            header.deadlines.push(step.id.clone());
        }
    });

    // Parallel bodies (a future, a mapping form with `:parallelism`) compile
    // as they are: the compiler starts their agent calls ahead of their turn
    // through the effect's `start`, and runs the bodies in order over the
    // answers.
    let mut refused = Vec::new();

    // The effects of this workflow whose agent may suspend: the runtime
    // module, which knows no agent, is told which they are. It is told too
    // which are a workflow published as an agent, and what each starts.
    let mut suspending = Vec::new();
    let mut operation_scoped = Vec::new();
    let mut child_runs = BTreeMap::new();
    let mut workflow_agents = Vec::new();
    body.walk(&mut |expression| {
        let runtara_lisp_forms::GExpr::Effect(call) = expression else {
            return;
        };
        let (agent, capability) = (call.effect.namespace(), call.effect.member());
        if agent == CORE_NAMESPACE {
            return;
        }
        if let Some(binding) = catalog
            .capability(agent, capability)
            .filter(|_| dry_run.is_none())
            .and_then(child_run_binding)
        {
            child_runs.insert(call.effect.to_string(), binding);
            workflow_agents.push(component_of(agent));
        } else if declarations
            .get(agent, capability)
            .is_some_and(|declared| declared.may_suspend)
        {
            suspending.push(call.effect.to_string());
        } else if catalog.is_operation_scoped(agent, capability) {
            // The control agent's calls act on other runs under the name of
            // the operation each is made in.
            operation_scoped.push(call.effect.to_string());
        }
    });
    suspending.sort();
    suspending.dedup();
    operation_scoped.sort();
    operation_scoped.dedup();
    workflow_agents.sort();
    workflow_agents.dedup();

    let kept = kept_exports();
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    let compiled = compile_kernel_carrying(
        &body,
        source,
        &declarations,
        runtime_module,
        &kept,
        settings
            .carried(&suspending, &operation_scoped, &child_runs, &header)
            .as_deref(),
    )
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
    // Where the run may suspend: at an effect of the engine's that waits, and
    // at a call of an agent that may suspend.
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
        if let Some(step) = site
            .group
            .and_then(|group| compiled.description.steps.get(group as usize))
        {
            suspends_at.push((step.step_id.clone(), step.kind.clone()));
        }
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

    // A dry run keeps real the agents it is told to, and a workflow published
    // as an agent is none of them: it would run as a child run, and a dry run
    // starts none.
    let mut mocked = std::collections::BTreeSet::new();
    if let Some(dry_run) = dry_run {
        let published = |agent: &String| {
            catalog.agents().iter().any(|info| {
                component_of(&info.id) == *agent
                    && info
                        .capabilities
                        .iter()
                        .any(|capability| capability.workflow_run.is_some())
            })
        };
        if let Some(agent) = agents
            .iter()
            .find(|agent| dry_run.real_agents.contains(*agent) && published(agent))
        {
            return Err(format!(
                "a dry run cannot keep `{agent}` real: it is a workflow published as an agent, \
                 which runs as a child run, and a dry run starts no run. Give its call a mock"
            ));
        }
        mocked = agents
            .iter()
            .filter(|agent| !dry_run.real_agents.contains(*agent))
            .cloned()
            .collect();
    }

    let description = compiled.description.to_json();
    Ok(CompiledLispComponent {
        compiled: CompiledLispModule {
            module: compiled.module,
            description,
            fingerprint: compiled.description.fingerprint,
        },
        agents,
        suspends_at,
        workflow_agents,
        mocked,
    })
}

#[cfg(test)]
mod tests {
    //! A step has one name under this lowering, the Runtara Lisp compiler's,
    //! and the canvas knows it: what the way in use needs a mirror for
    //! (`direct_wasm::lisp_lower`'s test of the canvas against its manifest)
    //! is here the same ids read twice.

    use std::cell::RefCell;
    use std::collections::{BTreeSet, HashMap};

    use runtara_dsl::agent_meta::AgentCatalog;
    use runtara_dsl::lisp_steps::flow_projection::{
        FlowProjectionOptions, project_flow_graph_with_options,
    };
    use runtara_lisp::{EffectDeclaration, EffectImports, EffectSignature, ImportName};
    use runtara_lisp_forms::{LowerError, lower_workflow_with};

    use crate::lisp_declarations::effect_declarations;
    use crate::lisp_forms::RuntaraForms;

    /// The id of every step `source` has when it is lowered for a module, in
    /// the order the compiler meets them: each becomes a row of the module
    /// description's `steps`. An agent the source calls is declared as it is
    /// met, so a source needs no catalog. `Err` when the lowering refuses the
    /// source.
    fn lowered_step_ids(
        source: &str,
        children: &HashMap<String, String>,
    ) -> Result<Vec<String>, String> {
        let catalog = AgentCatalog::default();
        let mut declarations = effect_declarations(&catalog, false);
        let workflow = runtara_lisp::parse_workflow(source).map_err(|d| d.to_string())?;
        let mut body = loop {
            let forms = RuntaraForms {
                catalog: &catalog,
                effects: &declarations,
                children,
            };
            match lower_workflow_with(&workflow, &declarations, &forms) {
                Ok(body) => break body,
                Err(LowerError::Undeclared { effect, .. }) => {
                    let imports = EffectImports {
                        call: ImportName::new("runtara_effect", &effect.to_string()),
                        start: None,
                        handed: None,
                    };
                    declarations
                        .declare(EffectDeclaration {
                            imports,
                            name: effect,
                            signature: EffectSignature {
                                inputs: Vec::new(),
                                output: None,
                            },
                            positional: Vec::new(),
                            kind: Some("Agent".to_string()),
                            clock: false,
                            may_suspend: false,
                            operation_scoped: false,
                            starts_run: None,
                        })
                        .map_err(|e| format!("{e:?}"))?;
                }
                Err(other) => return Err(other.to_string()),
            }
        };
        let ids = RefCell::new(Vec::new());
        body.rename_steps(&|step| {
            ids.borrow_mut().push(step.to_string());
            step.to_string()
        });
        Ok(ids.into_inner())
    }

    /// The step each node of the canvas says a run compiled to a module
    /// reports for it.
    fn canvas_step_ids(source: &str) -> BTreeSet<String> {
        let workflow = runtara_lisp::parse_workflow(source).expect("parses");
        let options = FlowProjectionOptions::default();
        let view = project_flow_graph_with_options(&workflow, Some(source), None, &options);
        let mut ids = BTreeSet::new();
        for node in view.nodes {
            assert!(
                node.alt_runtime_step_ids.is_empty(),
                "a step of a module has one name: {node:?}"
            );
            if let Some(id) = node.runtime_step_id {
                assert_eq!(id, node.id, "a step is named as its node is");
                assert!(ids.insert(id.clone()), "two nodes name the step `{id}`");
            }
        }
        ids
    }

    /// The canvas and the lowering name the same steps. A step a form made
    /// inside a call (a child workflow's own, the AI agent's turns and tool
    /// calls) is under the call's id and has no node of its own.
    fn assert_same_steps(label: &str, source: &str, children: &HashMap<String, String>) {
        let lowered = lowered_step_ids(source, children).unwrap_or_else(|e| panic!("{label}: {e}"));
        let unique: BTreeSet<String> = lowered.iter().cloned().collect();
        assert_eq!(unique.len(), lowered.len(), "{label}: {lowered:?}");
        let canvas = canvas_step_ids(source);
        for id in &canvas {
            assert!(
                unique.contains(id),
                "{label}: the canvas names the step `{id}`, and the module has {lowered:?}"
            );
        }
        for id in &unique {
            let inside_a_call = canvas.iter().any(|call| {
                id.strip_prefix(call.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
            });
            assert!(
                canvas.contains(id) || inside_a_call,
                "{label}: the module has the step `{id}`, and the canvas names {canvas:?}"
            );
        }
    }

    /// The patterns the way in use is tested with
    /// (`ordered_workflow_steps_aligns_all_seven_lisp_control_flow_patterns_with_manifest`
    /// in the server), and what each gives here: a conditional, a `try` and
    /// a `fail` are no steps.
    #[test]
    fn the_control_flow_patterns_have_the_steps_the_compiler_names() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "do_if",
                r#"(ns wf.do-if (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (if (:flag data)
      (wf/log :info "a")
      (wf/log :info "b"))
    (wf/set-state {:x 1})))"#,
                &["call-2", "call-3", "call-4"],
            ),
            (
                "tail_if_pure_then",
                r#"(ns wf.tail-if-pure (:require [runtara.core :as wf]))
(defn run [data]
  (if (:flag data)
    {:ok true}
    (wf/set-state {:branch "else"})))"#,
                &["call-2"],
            ),
            (
                "tail_if_both",
                r#"(ns wf.tail-if-both (:require [runtara.core :as wf]))
(defn run [data]
  (if (:flag data)
    (wf/log :info "then")
    (wf/set-state {:branch "else"})))"#,
                &["call-2", "call-3"],
            ),
            (
                "cond_multi",
                r#"(ns wf.cond-multi (:require [runtara.core :as wf]))
(defn run [data]
  (cond
    (= (:x data) 1) (wf/log :info "arm1")
    (= (:x data) 2) (wf/log :info "arm2")
    :else (wf/set-state {:branch "else"})))"#,
                &["call-2", "call-3", "call-4"],
            ),
            (
                "case_multi",
                r#"(ns wf.case-multi (:require [runtara.core :as wf]))
(defn run [data]
  (case (:k data)
    "a" (wf/log :info "arm1")
    "b" (wf/log :info "arm2")
    (wf/set-state {:branch "else"})))"#,
                &["call-2", "call-3", "call-4"],
            ),
            (
                "try_fail",
                r#"(ns wf.try-fail (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn []
      (wf/log :info "try"))
    (fn [err]
      (wf/log :error "caught"))))"#,
                &["call-2", "call-3"],
            ),
            (
                "try_with_wf_fail",
                r#"(ns wf.try-with-fail (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn []
      (do
        (wf/log :info "try")
        (fail {:category :permanent :code "BOOM" :message "boom"})))
    (fn [err]
      (wf/log :error "caught"))))"#,
                &["call-2", "call-3"],
            ),
            (
                "try_handler_is_one_named_step",
                r#"(ns wf.try-handler (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn [] (wf/delay 10 {:id "work"}))
    (fn [err] (wf/log :error "caught" {:id "report"}))))"#,
                &["work", "report"],
            ),
            (
                "split_tail_if",
                r#"(ns wf.split-tail-if (:require [runtara.core :as wf]))
(defn run [data]
  ^{:id "sp"} (mapv (fn [item] (if (:ok item)
        (wf/log :info "ok")
        (wf/set-state {:bad item}))) (:items data)))"#,
                &["sp", "call-2", "call-3"],
            ),
        ];
        for (label, source, expected) in cases {
            let lowered = lowered_step_ids(source, &HashMap::new())
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(&lowered, expected, "{label}");
            assert_same_steps(label, source, &HashMap::new());
        }
    }

    /// Loops, mapping forms, futures, waits and their handlers, agents and
    /// their retries, a child workflow run in place.
    #[test]
    fn the_canvas_names_a_module_s_steps_as_the_lowering_does() {
        let child = r#"(ns workflow.pricing (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [page (http/http-request {:url "https://service.test"})]
    (do (wf/log :info "priced") {:page page})))"#;
        let children: HashMap<String, String> = [("pricing".to_string(), child.to_string())].into();
        let cases: &[(&str, &str)] = &[
            (
                "linear_agent",
                r#"(ns corpus.fetch-customer (:require [runtara.core :as wf] [hubspot :as hubspot]))
(defn run [data]
  (let [customer (hubspot/get-order {:id (:customerId data)} {:connection (:crm data) :timeout-ms 5000})]
    {:id (:customerId data) :name (:name customer)}))"#,
            ),
            (
                "branching_if_case_cond",
                r#"(ns corpus.tier-pricing (:require [runtara.core :as wf]))
(defn run [data]
  (let [tier (cond (>= (:amount data) 1000) "enterprise" :else "starter")]
    (case (:status data)
      "paid" (if (= tier "enterprise") {:tier tier :discount 0.2} {:tier tier :discount 0.05})
      "pending" {:tier tier :discount 0.0}
      (fail {:category :permanent :code "INVALID_STATUS" :message "Unknown status"}))))"#,
            ),
            (
                "parallel_fanout_join",
                r#"(ns corpus.parallel-enrichment (:require [runtara.core :as wf] [hubspot :as hubspot] [warehouse :as warehouse]))
(defn run [data]
  (let [order (future (hubspot/get-order {:id (:orderId data)})) stock (future (warehouse/reserve {:sku (:orderId data)}))]
    {:order @order :stock @stock}))"#,
            ),
            (
                "split_nested_and_options",
                r#"(ns corpus.batch-reserve (:require [runtara.core :as wf] [warehouse :as warehouse]))
(defn run [data]
  (let [batches ^{:parallelism 4} (map-indexed (fn [i order] ^{:id "reserve-lines"} (map-indexed (fn [j line] (warehouse/reserve {:sku (:sku line) :orderIdx i :lineIdx j} {:id "reserve-sku"})) (:lines order))) (:orders data))]
    {:results batches}))"#,
            ),
            (
                "while_polling_loop",
                r#"(ns corpus.poll-job (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [polled ^{:timeout-ms 60000} (loop [prev nil idx 0] (if (and (< idx 5) (not= (:status prev) "done")) (recur (do (wf/delay 2000 {:id "backoff"}) (http/http-request {:url (:jobUrl data)} {:id "check-job"})) (inc idx)) prev))]
    {:final polled}))"#,
            ),
            (
                "loop_with_a_name_and_no_id",
                r#"(ns wf.named-loop (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (wf/log :info "before")
    ^{:name "Count up"} (loop [n 0] (if (< n 3) (do (wf/log :info "pass") (recur (inc n))) n))))"#,
            ),
            (
                "wait_with_handlers",
                r#"(ns wf.wait (:require [runtara.core :as wf]))
(defn run [data]
  (let [answer (wf/wait-for-signal {:id "approval" :timeout-ms 1000}
                 {:on-wait (fn [request] (wf/log :info "asked"))
                  :on-timeout (fn [] {:approved false})})
        others (wf/wait-for-instances [(:other data)])]
    {:answer answer :others others}))"#,
            ),
            (
                "state_clock_and_delay",
                r#"(ns wf.state (:require [runtara.core :as wf]))
(defn run [data]
  (let [at (wf/now)
        _ (wf/set-state {:at at})
        _ (wf/delay 10 {:id "pause" :name "A moment"})
        state (wf/get-state)
        id (wf/random-uuid)]
    {:state state :id id}))"#,
            ),
            (
                "child_workflow_in_place",
                r#"(ns wf.parent (:require [runtara.core :as wf] [workflow.pricing :as pricing]))
(defn run [data]
  (let [first (pricing/run {:n 1})]
    (mapv (fn [n] (pricing/run {:n n} {:id "each-price"})) (:ns data))))"#,
            ),
        ];
        for (label, source) in cases {
            assert_same_steps(label, source, &children);
        }
        // A child's steps are the call's own, under its id; a step the two
        // lowerings name apart is named here as the compiler names it.
        let parent = lowered_step_ids(cases[8].1, &children).unwrap();
        assert_eq!(
            parent,
            [
                "first",
                "first-page",
                "first-call-1",
                "split-1",
                "each-price",
                "each-price-page",
                "each-price-call-1"
            ]
        );
        let wait = lowered_step_ids(cases[6].1, &children).unwrap();
        assert_eq!(wait, ["answer", "call-1", "others"]);
        let named_loop = lowered_step_ids(cases[5].1, &children).unwrap();
        assert_eq!(named_loop, ["call-1", "while-2", "call-4"]);

        // A call written inside a literal is a step with no node of its own:
        // the construct ids do not reach inside a literal, so the canvas
        // draws none and the compiler numbers the call apart.
        let nested = r#"(ns wf.nested (:require [runtara.core :as wf]))
(defn run [data]
  (let [at (wf/now)]
    {:at at :id (wf/random-uuid)}))"#;
        assert_eq!(
            lowered_step_ids(nested, &children).unwrap(),
            ["at", "call-1"]
        );
        assert_eq!(canvas_step_ids(nested), ["at".to_string()].into());
    }

    /// The workflows this repository gives as examples and runs end to end.
    #[test]
    fn the_repository_s_workflows_have_the_steps_the_canvas_names() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut checked = 0;
        for dir in ["examples/workflows", "e2e/workflows"] {
            let mut files: Vec<_> = std::fs::read_dir(root.join(dir))
                .unwrap_or_else(|e| panic!("{dir}: {e}"))
                .filter_map(|entry| Some(entry.ok()?.path()))
                .filter(|path| path.extension().is_some_and(|ext| ext == "rt"))
                .collect();
            files.sort();
            for file in files {
                let source = std::fs::read_to_string(&file).expect("readable");
                let label = file.display().to_string();
                // A source the lowering refuses for want of an agent's
                // capabilities (the AI agent's model) names no step to compare.
                if let Err(refused) = lowered_step_ids(&source, &HashMap::new()) {
                    assert!(
                        refused.contains("ai-tools")
                            || refused.contains("whose source was not given"),
                        "{label}: {refused}"
                    );
                    continue;
                }
                assert_same_steps(&label, &source, &HashMap::new());
                checked += 1;
            }
        }
        assert!(checked >= 8, "only {checked} workflows were compared");
    }
}
