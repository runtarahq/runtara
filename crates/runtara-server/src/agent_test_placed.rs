// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A test of one agent's capability, placed where workflows run.
//!
//! A test call runs an agent's component with input its caller wrote. It is
//! not run in this process: the call is made into a workflow of one step,
//! compiled where workflows are compiled (on a runner), and run on a runner
//! as a guest with no run behind it. Nothing of it is an instance, and
//! nothing of it is kept.
//!
//! There is no running it anywhere else instead: with no runner to take it,
//! the test fails.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use runtara_dsl::agent_meta::{AgentCatalog, CONTROL_AGENT_ID, canonical_agent_id};
use runtara_environment::runner::{Runner, TestElsewhere, TestedElsewhere};
use serde_json::{Value, json};

/// The guest's memory.
const MEMORY_BYTES: u64 = 512 * 1024 * 1024;
/// How long one call may take.
const TIMEOUT: Duration = Duration::from_secs(120);

struct Placement {
    runner: Arc<dyn Runner>,
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
}

static PLACED: OnceLock<OnceLock<Placement>> = OnceLock::new();

/// Run tests of a capability by placing them with the runner, from now on.
/// The runner is given later ([`runner_is_up`]).
pub fn install() {
    PLACED.get_or_init(OnceLock::new);
}

/// Whether tests are placed with the runner.
pub fn installed() -> bool {
    PLACED.get().is_some()
}

/// The runner is up: tests are placed with it. A no-op unless [`install`]
/// was called.
pub fn runner_is_up(
    runner: Arc<dyn Runner>,
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
) {
    if let Some(placed) = PLACED.get() {
        let _ = placed.set(Placement { runner, artifacts });
    }
}

/// What a placed test ended with.
#[derive(Debug, PartialEq)]
pub enum Tested {
    /// The capability returned: its output.
    Returned(Value),
    /// The capability failed, or its call could not be made: why.
    Failed(String),
}

/// A string as Runtara Lisp writes one.
fn quoted(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// The workflow of one step that is a call of `agent`'s `capability`, as
/// Runtara Lisp source: each field of the call's input is taken from the
/// run's input, so the workflow is the same for every call that names the
/// same fields. The call is made once: a test is not retried.
pub(crate) fn a_call(
    agent: &str,
    capability: &str,
    fields: impl IntoIterator<Item = String>,
    connection_id: Option<&str>,
) -> String {
    let inputs: String = fields
        .into_iter()
        .map(|field| {
            let field = quoted(&field);
            format!("{field} (get data {field}) ")
        })
        .collect();
    let connection = connection_id
        .map(|id| format!(" :connection {}", quoted(id)))
        .unwrap_or_default();
    format!(
        "(ns agent.test (:require [{agent} :as agent]))\n\
         (def config {{:name \"A test of a capability\"}})\n\
         (defn run [data]\n  \
         (let [call ^{{:id \"call\" :max-retries 0{connection}}} (agent/{capability} {{{}}})]\n    \
         {{:output call}}))\n",
        inputs.trim_end()
    )
}

/// Runs one call of `agent`'s `capability` for `tenant` on an executor.
/// `Err` says why it was not run at all.
pub async fn test(
    tenant: &str,
    agent: &str,
    capability: &str,
    input: Value,
    connection_id: Option<String>,
    catalog: Arc<AgentCatalog>,
    permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
) -> Result<Tested, String> {
    if let Some(permissions) = &permissions {
        permissions.validate()?;
    }
    let ceiling = crate::authz::scope::current_run_permissions_ceiling();
    let effective = match permissions {
        Some(requested) => ceiling.narrow(&requested),
        None => ceiling,
    };
    let declared: Vec<String> = connection_id.iter().cloned().collect();
    let effective = effective.resolve_declared_connections(declared);
    let effective_permissions = (!effective.is_unrestricted()).then_some(effective);
    let placement = PLACED
        .get()
        .and_then(OnceLock::get)
        .ok_or("the runner that places tests is not up yet")?;
    let input = match input {
        Value::Null => serde_json::Map::new(),
        Value::Object(fields) => fields,
        _ => return Err("a capability's input is an object of its fields".to_owned()),
    };
    let lisp_source = a_call(
        agent,
        capability,
        input.keys().cloned(),
        connection_id.as_deref(),
    );

    // Compiled where workflows are compiled: on an executor, by the placed
    // compiler. What comes back is checked as any compile's is.
    let components_dir = crate::config::direct_wasm_components_dir()
        .ok_or("no components directory is configured")?;
    let output_dir = std::env::temp_dir().join(format!(
        "runtara-agent-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let compile_input = runtara_workflows::compile_request::LispCompilationInput {
        tenant_id: tenant.to_owned(),
        workflow_id: "agent-test".to_owned(),
        version: 1,
        lisp_source,
        child_workflows: Vec::new(),
        agent_catalog: Some(catalog),
        agent_slug: None,
    };
    let options = runtara_workflows::DirectWorkflowCompileOptions {
        output_dir: output_dir.clone(),
        components_dir,
        // The tenant's published workflow-agents, which a call may be of.
        extra_component_dirs: Some(crate::workflow_agents::staging_dir(tenant))
            .filter(|staged| staged.is_dir())
            .into_iter()
            .collect(),
        source_checksum: None,
    };
    let built = tokio::task::spawn_blocking(move || {
        crate::compile_executor::compile_lisp(compile_input, options)
    })
    .await
    .map_err(|error| format!("compiling the call: {error}"));
    let component = match built {
        Ok(Ok(built)) => tokio::fs::read(&built.binary_path)
            .await
            .map_err(|error| format!("reading the compiled call: {error}")),
        Ok(Err(error)) => Err(format!(
            "compiling the call: {}",
            crate::compile_executor::told(&error)
        )),
        Err(error) => Err(error),
    };
    let _ = tokio::fs::remove_dir_all(&output_dir).await;
    let artifact = placement
        .artifacts
        .put(&component?)
        .await
        .map_err(|error| format!("keeping the compiled call: {error}"))?;

    let tested = placement
        .runner
        .test_elsewhere(TestElsewhere {
            tenant_id: tenant.to_owned(),
            artifact,
            input: serde_json::to_vec(&json!({"data": input, "variables": {}}))
                .map_err(|error| error.to_string())?,
            // A test of the control agent reads its tenant's runs, as it
            // did in this process.
            acts_for_tenant: canonical_agent_id(agent) == CONTROL_AGENT_ID,
            memory_bytes: MEMORY_BYTES,
            timeout: TIMEOUT,
            initial_state: None,
            dry_run: None,
            permissions: effective_permissions,
        })
        .await
        .ok_or("this runner places no tests")??;
    Ok(match tested {
        TestedElsewhere::Completed { output, .. } => {
            let output: Value = serde_json::from_slice(&output)
                .map_err(|error| format!("the call's output is not JSON: {error}"))?;
            Tested::Returned(output.get("output").cloned().unwrap_or(Value::Null))
        }
        TestedElsewhere::Failed { code, message, .. } if code.is_empty() => Tested::Failed(message),
        TestedElsewhere::Failed { code, message, .. } => {
            Tested::Failed(format!("{code}: {message}"))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_a_workflow_of_one_step_that_takes_its_fields_from_the_runs_input() {
        let source = a_call(
            "crypto",
            "hash",
            ["value".to_owned(), "other field".to_owned()],
            None,
        );
        assert!(source.contains("[crypto :as agent]"), "{source}");
        assert!(
            source.contains(
                r#"^{:id "call" :max-retries 0} (agent/hash {"value" (get data "value") "other field" (get data "other field")})"#
            ),
            "{source}"
        );
        // The same fields make the same workflow, whatever their values.
        assert_eq!(
            source,
            a_call(
                "crypto",
                "hash",
                ["value".to_owned(), "other field".to_owned()],
                None
            )
        );
        // It parses as a workflow whose one step is the call.
        let workflow = runtara_dsl::lisp_steps::parse_workflow(&source).unwrap();
        assert_eq!(
            runtara_dsl::lisp_steps::summary::collect_agent_ids(&workflow)
                .into_iter()
                .collect::<Vec<_>>(),
            ["crypto"]
        );
    }

    #[test]
    fn a_call_with_a_connection_names_it_on_its_step() {
        let source = a_call("http", "request", ["url".to_owned()], Some("conn-1"));
        assert!(source.contains(r#":connection "conn-1""#), "{source}");
        runtara_dsl::lisp_steps::parse_workflow(&source).unwrap();
    }

    #[tokio::test]
    async fn a_test_before_the_runner_is_up_is_not_run() {
        let error = test(
            "acme",
            "utils",
            "return-input",
            json!({}),
            None,
            Arc::new(AgentCatalog::default()),
            None,
        )
        .await
        .unwrap_err();
        assert!(error.contains("not up yet"), "{error}");
    }
}
