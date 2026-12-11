// SPIKE (not for merge): the AI agent written as an ordinary workflow
// (`spikes/ai-agent-workflow/agent.rt`), run on this module's harness: a real
// model turn agent over a fake provider, MCP over a fake server, workflow
// tools as control-started child runs joined by one `wf/wait-for-instances`.

use super::*;

const AGENT: &str = include_str!("../../../../spikes/ai-agent-workflow/agent.rt");

fn spike_input() -> Value {
    wrapped_input(json!({
        "system": "You are an order assistant.",
        "user": "Price and stock for SKU A?",
        "model": "model-a",
        "llm": "openai_api_key:test",
        "workflows": [
            {"name": "price", "workflowId": "wf-price", "description": "Price of a SKU",
             "parameters": {"type": "object", "properties": {"sku": {"type": "string"}}}},
            {"name": "stock", "workflowId": "wf-stock", "description": "Stock of a SKU"}
        ],
        "mcp": [{"toolset": "crm", "connection": "mcp:crm"}],
        "maxIterations": 5,
        "toolTimeoutMs": 600000
    }))
}

fn spike_harness(provider: Arc<Provider>) -> Harness {
    let harness = Harness::over(provider, Arc::new(Service::default()));
    for extension in ["wasm", "meta.json"] {
        let file = format!("runtara_agent_control.{extension}");
        fs::copy(
            shared_components_dir().join(&file),
            harness.agents.path().join(&file),
        )
        .unwrap_or_else(|error| panic!("{file}: {error}"));
    }
    harness
}

#[test]
fn spike_the_ai_agent_as_a_workflow_parks_on_its_workflow_tools_and_asks_nothing_twice() {
    let provider = Arc::new(Provider::default());
    let harness = spike_harness(provider.clone());
    let built = harness.build(AGENT);
    *provider.answers.lock().unwrap() = [
        openai_tools(&[
            ("c1", "crm_search", json!({"query": "orders"})),
            ("c2", "price", json!({"sku": "A"})),
            ("c3", "stock", json!({"sku": "A"})),
            ("c4", "nope", json!({})),
        ]),
        openai_answer("A costs 10; stock unknown."),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());

    // Turn 1: the model asks for an MCP search, two workflows and an unknown
    // tool. The MCP search answers at once; both workflows are started as
    // children and the run parks on them.
    let wakes = suspended(harness.launch(&built, &host, spike_input()));
    eprintln!("spike: first launch parked with wakes {wakes:?}");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let offered: Vec<Value> = provider.requests.lock().unwrap()[0]["tools"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|tool| tool["function"]["name"].clone())
        .collect();
    eprintln!("spike: offered tools {offered:?}");
    assert_eq!(
        offered,
        [
            json!("price"),
            json!("stock"),
            json!("crm_search"),
            json!("crm_invoke")
        ]
    );
    let started: Vec<String> = harness
        .children
        .started()
        .iter()
        .map(|start| start.workflow_id.clone())
        .collect();
    assert_eq!(started, ["wf-price", "wf-stock"]);
    eprintln!("spike: child input {}", harness.children.input_of(0));
    assert_eq!(harness.children.input_of(0)["data"], json!({"sku": "A"}));
    let mcp_after_first = provider.mcp_requests.lock().unwrap().len();
    assert!(mcp_after_first > 0, "the MCP search reached the server");

    // Relaunched with nothing ended: still parked, nothing asked or started again.
    suspended(harness.launch(&built, &host, spike_input()));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(harness.children.started().len(), 2);
    assert_eq!(provider.mcp_requests.lock().unwrap().len(), mcp_after_first);

    // One child ended: the wait is for all of them, so it stays parked.
    harness.children.complete("child-1", json!({"price": 10}));
    suspended(harness.launch(&built, &host, spike_input()));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);

    // Both ended: turn 2 is asked with every tool's answer, and answers.
    // The harness's `Children::fail` tells the wait host the run completed
    // (its fake only knows completions), so the failure is told to the wait
    // host as the real one reports it.
    harness
        .other_runs
        .ended
        .lock()
        .unwrap()
        .push(InstanceWaitOutcome {
            instance_id: "child-2".to_string(),
            status: InstanceWaitStatus::Failed,
            finished_at_ms: Some(2),
            output: None,
            output_bytes: None,
            output_omitted: false,
            error: Some(json!({"code": "STOCK_DB_DOWN"}).to_string().into_bytes()),
            error_omitted: false,
        });
    let output = completed(harness.launch(&built, &host, spike_input()));
    eprintln!("spike: output {output}");
    assert_eq!(output["response"], "A costs 10; stock unknown.");
    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let tool_messages: Vec<(String, String)> = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                message["content"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    eprintln!("spike: tool answers {tool_messages:#?}");
    assert_eq!(tool_messages.len(), 4);
    let answer = |id: &str| {
        tool_messages
            .iter()
            .find(|(call, _)| call == id)
            .map(|(_, content)| content.clone())
            .unwrap_or_else(|| panic!("no answer for {id}"))
    };
    assert!(answer("c1").contains("list_orders"), "{}", answer("c1"));
    assert!(answer("c2").contains("10"), "{}", answer("c2"));
    assert!(answer("c3").contains("STOCK_DB_DOWN"), "{}", answer("c3"));
    assert!(
        answer("c4").contains("No tool named nope"),
        "{}",
        answer("c4")
    );

    // Relaunched after it ended: nothing is asked or started again.
    completed(harness.launch(&built, &host, spike_input()));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(harness.children.started().len(), 2);
}
