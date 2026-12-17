//! The AI agent template (`docs/examples/ai-agent.rt`), compiled and run as
//! written: a real `ai-tools` turn over a fake provider, the real `mcp` agent
//! over a fake MCP server, workflow tools found by `control/list-workflows`
//! and started as child runs over the harness's control host, and its memory
//! through the real `postgres` agent over an in-memory table.

use super::*;
use runtara_database_contract::{
    BatchRequest, BatchResult, Column, DatabaseError, ExecutionResult, QueryRequest, RowSet,
    SqlType, SqlValue, Statement,
};

const AGENT: &str = include_str!("../../../../docs/examples/ai-agent.rt");

/// The `ai_agent_memory` table, as the template uses it: a conversation's
/// messages and the version they were saved at.
#[derive(Default)]
struct Memory {
    rows: Mutex<HashMap<String, (Value, i64)>>,
}

impl Memory {
    fn set(&self, conversation: &str, messages: Value, version: i64) {
        self.rows
            .lock()
            .unwrap()
            .insert(conversation.into(), (messages, version));
    }

    fn get(&self, conversation: &str) -> Option<(Value, i64)> {
        self.rows.lock().unwrap().get(conversation).cloned()
    }
}

fn text(value: &SqlValue) -> String {
    match value {
        SqlValue::Text(text) => text.clone(),
        other => panic!("expected text, got {other:?}"),
    }
}

fn int(value: &SqlValue) -> i64 {
    match value {
        SqlValue::Integer(n) | SqlValue::Decimal(n) | SqlValue::Text(n) => n.parse().unwrap(),
        SqlValue::Float(n) => *n as i64,
        SqlValue::Json(n) => n.as_i64().unwrap(),
        other => panic!("expected a number, got {other:?}"),
    }
}

fn json_param(value: &SqlValue) -> Value {
    match value {
        SqlValue::Json(value) => value.clone(),
        other => panic!("expected json, got {other:?}"),
    }
}

#[async_trait::async_trait]
impl runtara_component_host::DatabaseHost for Memory {
    async fn query(
        &self,
        _tenant: &str,
        _connection: &str,
        request: QueryRequest,
    ) -> Result<RowSet, DatabaseError> {
        assert!(
            request.sql.contains("FROM ai_agent_memory"),
            "{}",
            request.sql
        );
        let row = self.get(&text(&request.params[0]));
        Ok(RowSet {
            columns: vec![
                Column {
                    name: "messages".into(),
                    database_type: "jsonb".into(),
                    value_type: SqlType::Json,
                },
                Column {
                    name: "version".into(),
                    database_type: "int8".into(),
                    value_type: SqlType::Integer,
                },
            ],
            rows: row
                .into_iter()
                .map(|(messages, version)| {
                    vec![
                        SqlValue::Json(messages),
                        SqlValue::Integer(version.to_string()),
                    ]
                })
                .collect(),
        })
    }

    async fn execute(
        &self,
        _tenant: &str,
        _connection: &str,
        request: Statement,
    ) -> Result<ExecutionResult, DatabaseError> {
        let conversation = text(&request.params[0]);
        let messages = json_param(&request.params[1]);
        let expected = int(&request.params[2]);
        let mut rows = self.rows.lock().unwrap();
        let affected = match (
            rows.get(&conversation).cloned(),
            request.sql.starts_with("INSERT"),
        ) {
            (None, true) => {
                rows.insert(conversation, (messages, 1));
                1
            }
            (Some((_, version)), _) if version == expected => {
                rows.insert(conversation, (messages, version + 1));
                1
            }
            _ => 0,
        };
        Ok(ExecutionResult {
            rows_affected: affected,
            returned: None,
        })
    }

    async fn execute_batch(
        &self,
        _tenant: &str,
        _connection: &str,
        _request: BatchRequest,
    ) -> Result<BatchResult, DatabaseError> {
        Err(DatabaseError::invalid("the template sends no batch"))
    }
}

struct Template {
    harness: Harness,
    provider: Arc<Provider>,
    memory: Arc<Memory>,
    built: Built,
}

fn template() -> Template {
    let provider = Arc::new(Provider::default());
    let memory = Arc::new(Memory::default());
    let executor = executor();
    executor
        .set_database(memory.clone())
        .expect("the database service is set once");
    let harness = Harness::with(executor, provider.clone(), Arc::new(Service::default()));
    for agent in ["control", "postgres"] {
        for extension in ["wasm", "meta.json"] {
            let file = format!("runtara_agent_{agent}.{extension}");
            fs::copy(
                shared_components_dir().join(&file),
                harness.agents.path().join(&file),
            )
            .unwrap_or_else(|error| panic!("{file}: {error}"));
        }
    }
    harness.children.offer(json!([
        {"workflowId": "wf-price", "name": "Price", "description": "The price of a SKU", "version": 3,
         "inputSchema": {"sku": {"type": "string", "description": "The SKU"}}, "outputSchema": {}},
        {"workflowId": "wf-stock", "name": "Stock", "description": "Units in stock", "version": 1,
         "inputSchema": {"sku": {"type": "string"}}, "outputSchema": {}}
    ]));
    let built = harness.build(AGENT);
    Template {
        harness,
        provider,
        memory,
        built,
    }
}

fn input(extra: Value) -> Value {
    let mut data = json!({
        "system": "You are an order assistant.",
        "user": "Price and stock for SKU A?",
        "model": "model-a",
        "llm": "openai_api_key:test",
        "scope": {"allow": {"tags": ["ai-tool"]}},
        "mcp": [{"toolset": "crm", "connection": "mcp:crm"}]
    });
    for (key, value) in extra.as_object().unwrap() {
        data[key] = value.clone();
    }
    wrapped_input(data)
}

/// Turn 1 asks for an MCP search, both workflow tools, a workflow the scope
/// did not admit, and no tool at all: the search answers at once, the two
/// admitted workflows start as child runs with the tool limit, and the run
/// parks on them. Nothing is asked or started twice; turn 2 gets every
/// tool's answer, and the conversation is saved.
#[test]
fn the_template_offers_its_tools_parks_on_its_workflows_and_keeps_its_memory() {
    let t = template();
    *t.provider.answers.lock().unwrap() = [
        openai_tools(&[
            ("c1", "crm_search", json!({"query": "orders"})),
            ("c2", "wf_price", json!({"sku": "A"})),
            ("c3", "wf_stock", json!({"sku": "A"})),
            ("c4", "wf_refund", json!({"order": 7})),
        ]),
        openai_answer("A costs 10; stock unknown."),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with =
        input(json!({"memory": {"connection": "postgres:memory", "conversationId": "c-1"}}));

    suspended(t.harness.launch(&t.built, &host, asked_with.clone()));
    assert_eq!(
        *t.harness.children.scopes.lock().unwrap(),
        [json!({"allow": {"tags": ["ai-tool"]}})]
    );
    let first = t.provider.requests.lock().unwrap()[0].clone();
    let offered: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        offered,
        ["wf_price", "wf_stock", "crm_search", "crm_invoke"]
    );
    assert_eq!(
        first["tools"][0]["function"]["parameters"]["properties"]["sku"],
        json!({"type": "string", "description": "The SKU"})
    );
    let started = t.harness.children.started();
    assert_eq!(
        started
            .iter()
            .map(|start| start.workflow_id.as_str())
            .collect::<Vec<_>>(),
        ["wf-price", "wf-stock"]
    );
    assert!(
        started
            .iter()
            .all(|start| start.execution_timeout_ms == Some(3_600_000))
    );
    assert!(
        started.iter().all(|start| {
            let Some(perms) = &start.permissions else {
                return false;
            };
            perms.public_http == runtara_dsl::run_permissions::PublicHttpPermission::None
                && perms.connections
                    == runtara_dsl::run_permissions::ConnectionsPermission::Declared
                && perms.signal == runtara_dsl::run_permissions::SignalPermission::Lineage
                && perms.reads == runtara_dsl::run_permissions::ReadsPermission::Lineage
                && !perms.start.is_any()
        }),
        "workflow tools must inherit narrowed run permissions from the agent template: {started:?}"
    );
    assert_eq!(started[0].run_label.as_deref(), Some("turn-0-c2"));
    assert_eq!(t.harness.children.input_of(0)["data"], json!({"sku": "A"}));

    // Relaunched while the tools run: still parked, nothing repeated.
    let mcp_calls = t.provider.mcp_requests.lock().unwrap().len();
    suspended(t.harness.launch(&t.built, &host, asked_with.clone()));
    assert_eq!(t.provider.requests.lock().unwrap().len(), 1);
    assert_eq!(t.harness.children.started().len(), 2);
    assert_eq!(t.provider.mcp_requests.lock().unwrap().len(), mcp_calls);

    t.harness.children.complete("child-1", json!({"price": 10}));
    t.harness
        .children
        .fail("child-2", json!({"code": "STOCK_DB_DOWN"}));
    let output = completed(t.harness.launch(&t.built, &host, asked_with.clone()));
    assert_eq!(output["response"], "A costs 10; stock unknown.");
    assert_eq!(output["memorySaved"], true);

    let second = t.provider.requests.lock().unwrap()[1].clone();
    let answers: HashMap<String, String> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_string(),
                message["content"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(answers["c1"].contains("list_orders"), "{}", answers["c1"]);
    assert!(answers["c2"].contains("10"), "{}", answers["c2"]);
    assert!(answers["c3"].contains("STOCK_DB_DOWN"), "{}", answers["c3"]);
    assert!(
        answers["c4"].contains("No tool named wf_refund"),
        "a workflow the scope did not admit is not started: {}",
        answers["c4"]
    );

    let (messages, version) = t.memory.get("c-1").expect("the conversation is saved");
    assert_eq!(version, 1);
    assert!(!messages.as_array().unwrap().is_empty());

    // Relaunched after the end: nothing is asked or started again.
    completed(t.harness.launch(&t.built, &host, asked_with));
    assert_eq!(t.provider.requests.lock().unwrap().len(), 2);
    assert_eq!(t.harness.children.started().len(), 2);
}

/// A run that parked while another run of the same conversation saved adds
/// its own messages to that one's, once, instead of overwriting them.
#[test]
fn a_conversation_saved_meanwhile_is_added_to_not_overwritten() {
    let t = template();
    t.memory.set(
        "c-2",
        json!([{"role": "user", "content": [{"type": "text", "text": "earlier"}]}]),
        1,
    );
    *t.provider.answers.lock().unwrap() = [
        openai_tools(&[("c1", "wf_price", json!({"sku": "B"}))]),
        openai_answer("B costs 12."),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with =
        input(json!({"memory": {"connection": "postgres:memory", "conversationId": "c-2"}}));
    suspended(t.harness.launch(&t.built, &host, asked_with.clone()));

    // Another run saves the conversation while this one waits on its tool.
    t.memory.set(
        "c-2",
        json!([{"role": "user", "content": [{"type": "text", "text": "meanwhile"}]}]),
        2,
    );
    t.harness.children.complete("child-1", json!({"price": 12}));
    let output = completed(t.harness.launch(&t.built, &host, asked_with));
    assert_eq!(output["memorySaved"], true);

    let (messages, version) = t.memory.get("c-2").unwrap();
    assert_eq!(version, 3);
    let said = messages.to_string();
    assert!(
        said.contains("meanwhile"),
        "the other run's messages stay: {said}"
    );
    assert!(said.contains("B costs 12."), "this run's are added: {said}");
    assert!(
        !said.contains("earlier"),
        "what this run loaded is not repeated: {said}"
    );
}

/// A deadline answers the model that the tool did not finish, and stops the
/// tools still running.
#[test]
fn a_tool_past_the_deadline_is_stopped_and_answered_as_unfinished() {
    let t = template();
    *t.provider.answers.lock().unwrap() = [
        openai_tools(&[("c1", "wf_stock", json!({"sku": "C"}))]),
        openai_answer("Stock is unknown."),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"toolDeadlineMs": 60000}));
    suspended(t.harness.launch(&t.built, &host, asked_with.clone()));

    t.harness.other_runs.expire();
    let output = completed(t.harness.launch(&t.built, &host, asked_with));
    assert_eq!(output["response"], "Stock is unknown.");
    assert_eq!(output["memorySaved"], false);
    assert_eq!(*t.harness.children.cancelled.lock().unwrap(), ["child-1"]);
    let second = t.provider.requests.lock().unwrap()[1].clone();
    let answer = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap()["content"]
        .clone();
    assert!(
        answer.as_str().unwrap().contains("did not finish in time"),
        "{answer}"
    );
}

/// With no scope and no MCP server, the model is offered no tools and
/// answers in one turn.
#[test]
fn with_no_tools_the_model_answers_in_one_turn() {
    let t = template();
    *t.provider.answers.lock().unwrap() = [openai_answer("Hello.")].into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = wrapped_input(json!({
        "system": "Be brief.", "user": "Hi", "model": "model-a", "llm": "openai_api_key:test"
    }));
    let output = completed(t.harness.launch(&t.built, &host, asked_with));
    assert_eq!(output["response"], "Hello.");
    assert!(t.harness.children.scopes.lock().unwrap().is_empty());
    assert!(
        t.provider.requests.lock().unwrap()[0]["tools"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
}

/// An answer that does not match the output schema goes back to the model
/// with what is wrong with it, once; the second answer is the response.
#[test]
fn an_answer_that_misses_the_schema_is_sent_back_to_be_fixed() {
    let t = template();
    *t.provider.answers.lock().unwrap() = [
        openai_answer(r#"{"price": "ten"}"#),
        openai_answer(r#"{"price": 10}"#),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = wrapped_input(json!({
        "system": "Answer in JSON.", "user": "Price of A?", "model": "model-a",
        "llm": "openai_api_key:test",
        "outputSchema": {"type": "object", "properties": {"price": {"type": "number"}},
                         "required": ["price"]}
    }));
    let output = completed(t.harness.launch(&t.built, &host, asked_with));
    assert_eq!(output["response"], json!({"price": 10}));
    assert_eq!(output["validationErrors"], json!([]));
    assert_eq!(output["usage"]["total_tokens"], 4);

    let second = t.provider.requests.lock().unwrap()[1].clone();
    let told = second["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    assert!(told.contains("does not match"), "{told}");
}

/// Past its token budget the run stops calling tools and says why.
#[test]
fn a_run_over_its_token_budget_stops() {
    let t = template();
    *t.provider.answers.lock().unwrap() = [
        openai_tools(&[("c1", "wf_price", json!({"sku": "A"}))]),
        openai_answer("never asked"),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(
        t.harness
            .launch(&t.built, &host, input(json!({"tokenBudget": 2}))),
    );
    assert_eq!(output["stopReason"], "budget");
    assert_eq!(output["response"], Value::Null);
    assert!(t.harness.children.started().is_empty());
    assert_eq!(t.provider.requests.lock().unwrap().len(), 1);
}

/// A workflow tool is offered by the name and JSON Schema list-workflows
/// gives it, when it gives them.
#[test]
fn a_workflow_tool_is_offered_by_its_tool_name_and_schema() {
    let t = template();
    t.harness.children.offer(json!([
        {"workflowId": "wf-refund", "name": "Refund", "toolName": "wf_refund_1a2b3c4d",
         "description": "Refund an order", "version": 1,
         "inputSchema": {"order": {"type": "string", "required": true}},
         "toolSchema": {"type": "object", "properties": {"order": {"type": "string"}},
                        "required": ["order"]},
         "outputSchema": {}}
    ]));
    *t.provider.answers.lock().unwrap() = [openai_answer("Nothing to refund.")].into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    completed(t.harness.launch(&t.built, &host, input(json!({"mcp": []}))));
    let first = t.provider.requests.lock().unwrap()[0].clone();
    let tool = &first["tools"][0]["function"];
    assert_eq!(tool["name"], "wf_refund_1a2b3c4d");
    assert_eq!(tool["parameters"]["required"], json!(["order"]));
}

/// On its last allowed turn the run starts no tool it could not answer to,
/// and saves no call without its answer: the next run of the conversation
/// would be refused.
#[test]
fn the_last_turn_starts_no_tool_and_saves_no_unanswered_call() {
    let t = template();
    *t.provider.answers.lock().unwrap() =
        [openai_tools(&[("c1", "wf_price", json!({"sku": "A"}))])].into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(t.harness.launch(
        &t.built,
        &host,
        input(json!({
            "maxIterations": 1,
            "memory": {"connection": "postgres:memory", "conversationId": "c-last"}
        })),
    ));
    assert_eq!(output["stopReason"], "max_iterations");
    assert!(t.harness.children.started().is_empty());
    let (messages, _) = t.memory.get("c-last").expect("the conversation is saved");
    let last = messages.as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        last["role"], "user",
        "no unanswered call is saved: {messages}"
    );
}
