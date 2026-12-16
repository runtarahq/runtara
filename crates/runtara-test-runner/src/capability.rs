// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A test of one agent's capability on the runner, as the server places one
//! (`runtara-server`'s `agent_test_placed`): the call is made into a workflow
//! of one step, compiled against the components the test names, and run as a
//! guest with no run behind it ([`Runner::test_elsewhere`]). The guest
//! reaches the [`HostServices`](crate::HostServices) the runner was started
//! with: a connection by its id through the connection resolver, outbound
//! HTTP through the outbound service, and so on.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use runtara_environment::runner::{TestElsewhere, TestedElsewhere};
use serde_json::{Value, json};

use crate::TestRunner;

/// One call of a capability.
#[derive(Clone, Debug)]
pub struct Call {
    /// The agent, as a workflow requires it.
    pub agent: String,
    /// The capability.
    pub capability: String,
    /// Its input: an object of its fields.
    pub input: Value,
    /// The connection it is made with, by id.
    pub connection: Option<String>,
    /// Whether the call may act for the tenant, as a test of the control
    /// agent does.
    pub acts_for_tenant: bool,
}

impl Call {
    /// A call of `agent`'s `capability` with `input`, with no connection.
    pub fn new(agent: &str, capability: &str, input: Value) -> Self {
        Self {
            agent: agent.to_owned(),
            capability: capability.to_owned(),
            input,
            connection: None,
            acts_for_tenant: false,
        }
    }

    /// With the connection `id`.
    pub fn with_connection(mut self, id: &str) -> Self {
        self.connection = Some(id.to_owned());
        self
    }

    /// Acting for the tenant.
    pub fn acting_for_tenant(mut self) -> Self {
        self.acts_for_tenant = true;
        self
    }
}

/// How a call ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Tested {
    /// The capability returned this output.
    Returned(Value),
    /// The capability failed: its error's code and message.
    Failed { code: String, message: String },
}

impl Tested {
    /// The output, or a panic naming the failure.
    #[track_caller]
    pub fn output(self) -> Value {
        match self {
            Tested::Returned(output) => output,
            Tested::Failed { code, message } => panic!("the call failed: {code}: {message}"),
        }
    }

    /// The error's code and message, or a panic naming the output.
    #[track_caller]
    pub fn failure(self) -> (String, String) {
        match self {
            Tested::Failed { code, message } => (code, message),
            Tested::Returned(output) => panic!("the call returned {output}"),
        }
    }
}

fn quoted(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// The workflow of one step that makes `call`, its fields taken from the
/// run's input.
pub fn source(call: &Call) -> String {
    let fields = match &call.input {
        Value::Object(fields) => fields.keys().cloned().collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let inputs: String = fields
        .iter()
        .map(|field| {
            let field = quoted(field);
            format!("{field} (get data {field}) ")
        })
        .collect();
    let connection = call
        .connection
        .as_deref()
        .map(|id| format!(" :connection {}", quoted(id)))
        .unwrap_or_default();
    format!(
        "(ns agent.test (:require [{agent} :as agent]))\n\
         (def config {{:name \"A test of a capability\"}})\n\
         (defn run [data]\n  \
         (let [call ^{{:id \"call\" :max-retries 0{connection}}} (agent/{capability} {{{inputs}}})]\n    \
         {{:output call}}))\n",
        agent = call.agent,
        capability = call.capability,
        inputs = inputs.trim_end()
    )
}

impl TestRunner {
    /// Compiles `call` against the components in `components` (each agent's
    /// `.wasm` and `.meta.json`, and the workflow runtime) and runs it for
    /// `tenant` on the runner. Panics when the call does not compile or the
    /// runner places no test.
    pub async fn test_capability(&self, components: &Path, tenant: &str, call: Call) -> Tested {
        let catalog = runtara_component_host::agent_metadata::metadata_from_dir(components)
            .expect("the components' descriptions")
            .catalog;
        let output = tempfile::tempdir().expect("tempdir");
        let input = runtara_workflows::compile_request::LispCompilationInput {
            tenant_id: tenant.to_owned(),
            workflow_id: "agent-test".to_owned(),
            version: 1,
            lisp_source: source(&call),
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::clone(&catalog)),
            agent_slug: None,
        };
        let options = runtara_workflows::DirectWorkflowCompileOptions {
            output_dir: output.path().to_path_buf(),
            components_dir: components.to_path_buf(),
            extra_component_dirs: Vec::new(),
            source_checksum: None,
        };
        let built = tokio::task::spawn_blocking(move || {
            runtara_workflows::compile_request::compile_lisp_workflow_direct(input, options)
        })
        .await
        .expect("the compile")
        .unwrap_or_else(|error| panic!("the call does not compile: {error}"));
        let wasm = std::fs::read(&built.binary_path).expect("the compiled call");
        let artifact = self.put(&wasm).await;
        let input = match call.input {
            Value::Null => json!({}),
            input => input,
        };
        let tested = self
            .runner()
            .test_elsewhere(TestElsewhere {
                tenant_id: tenant.to_owned(),
                artifact,
                input: serde_json::to_vec(&json!({"data": input, "variables": {}}))
                    .expect("the input"),
                acts_for_tenant: call.acts_for_tenant,
                memory_bytes: 512 * 1024 * 1024,
                timeout: Duration::from_secs(120),
                initial_state: None,
                dry_run: None,
                permissions: None,
            })
            .await
            .expect("the runner places tests")
            .unwrap_or_else(|error| panic!("the test was not run: {error}"));
        match tested {
            TestedElsewhere::Completed { output, .. } => {
                let output: Value = serde_json::from_slice(&output).expect("JSON output");
                Tested::Returned(output.get("output").cloned().unwrap_or(Value::Null))
            }
            TestedElsewhere::Failed { code, message, .. } => Tested::Failed { code, message },
        }
    }
}
