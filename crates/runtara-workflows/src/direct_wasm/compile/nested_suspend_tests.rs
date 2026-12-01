//! What happens when a workflow-agent parks.
//!
//! A published workflow-agent parks by returning the `suspended` outcome with
//! its wakes. The parent forwards it up the chain before retry
//! classification, per-attempt checkpointing or onError routing can read it
//! as a failure. These tests stage a child that waits and pin what the parent
//! does with its park, including when a root Cancel is in flight.
//!
//! A nested `Delay` deliberately does NOT park, even though the same wake
//! channel would carry it. A wait is open-ended and holds a runner slot for an
//! unbounded time; a Delay is bounded, and parking one unwinds and relaunches
//! the whole parent chain, so a five-millisecond nested sleep would cost a full
//! instance teardown. It also changes what four specified contracts in
//! `direct_wasm_execute` mean — `parent_workflow_invokes_published_durable_workflow_agent`
//! asserts the parent completes in a single invoke with exactly one terminal
//! complete, and `composed_durable_child_checkpoints_are_namespaced_per_invocation_site`
//! fans a Split over three durable children and asserts each sleep gets its own
//! checkpoint namespace and that a second run HITs everything. Switching
//! `delay.rs` to `emit_suspend_at_return` makes those four fail first, which is
//! the guard: the wake channel is ready if that trade is ever worth making.
use super::*;
use crate::direct_wasm::WorkflowRole;




fn components() -> String {
    std::env::var("RUNTARA_AGENT_COMPONENTS_DIR")
        .expect("build components and set RUNTARA_AGENT_COMPONENTS_DIR")
}

/// Count how many times the child's own wait step polled, which is how many
/// times the parent actually invoked it.
fn child_invocations(host: &Host) -> usize {
    host.input_polls.load(Ordering::SeqCst)
}







/// One graph with breakpoints on two different step kinds.
fn breakpointed_graph() -> Value {
    json!({"durable":false,"entryPoint":"work","steps":{
        "work":{"id":"work","stepType":"Agent","agentId":"testkit","capabilityId":"random-double",
            "maxRetries":0,"breakpoint":true,"inputMapping":{}},
        "finish":{"id":"finish","stepType":"Finish","breakpoint":true,"inputMapping":{
            "value":{"valueType":"reference","value":"steps.work.outputs"}}}},
        "executionPlan":[{"fromStep":"work","toStep":"finish"}]})
}


/// Publishing is no longer refused over a breakpoint, because the compile
/// removes it. Refusing would reject a workflow for a debugging aid that cannot
/// reach the published artifact.
#[test]
fn a_breakpoint_is_not_a_publication_hazard() {
    let graph: runtara_dsl::ExecutionGraph =
        serde_json::from_value(json!({"durable":false,"entryPoint":"work","steps":{
        "work":{"id":"work","stepType":"Agent","agentId":"testkit","capabilityId":"random-double",
            "maxRetries":0,"breakpoint":true,"inputMapping":{}},
        "finish":{"id":"finish","stepType":"Finish","inputMapping":{}}},
        "executionPlan":[{"fromStep":"work","toStep":"finish"}]}))
        .expect("graph parses");
    let report = crate::direct_wasm::analyze_workflow_agent_safety(&graph, &[], None);
    assert!(
        !report
            .violations
            .iter()
            .any(|violation| violation.feature == "breakpoint-pause"),
        "a breakpoint must not block publication: {:?}",
        report.violations
    );
}
