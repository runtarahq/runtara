# Spike: the AI agent as an ordinary workflow

Not for merge. `agent.rt` is the AI agent loop written as a plain Runtara Lisp
workflow, with no `wf/ai-agent` form. Its tools are:

- MCP toolsets, searched and invoked by name at run time;
- tenant workflows, started with `control/start` and joined by one
  `wf/wait-for-instances`.

`crates/runtara-workflows/tests/lisp_component/spike_ai_agent_workflow.rs`
runs it on the lisp-component harness. That harness uses:

- the real `ai-tools` `chat-turn` over a fake provider;
- the real `mcp` agent over a fake MCP server;
- the real `control` agent over fake child runs;
- real suspension and relaunch.

Run it with:

    scripts/build-agent-components.sh
    cargo test -p runtara-workflows --features direct-wasm-integration-tests \
      --test direct_wasm_execute spike_ -- --nocapture

## Result: it works

The test passes and checks the following:

- The model is offered `price`, `stock`, `crm_search` and `crm_invoke`.
  The first two are workflow tools passed in as data; the last two are the
  MCP toolset.
- In one turn it asks for an MCP search, two workflows and an unknown tool.
  The MCP search answers at once. Both workflows start as child runs, with
  the model's arguments as `data`. The run then parks on a single wait for
  both, so the children run in parallel.
- A relaunch while the children are still running stays parked and asks the
  model nothing. It starts no child and calls MCP nothing again.
- With one child ended, the run stays parked (mode `all`).
- With both ended, the next turn gets all four answers: the MCP result, the
  child's output, the failed child's error, and "No tool named nope". The
  model then answers.
- A relaunch after the end repeats nothing.

## What the language required

- **An agent's input must be a map literal (L023).** `(ai/chat-turn (merge base {...}))`
  and `(mcp/mcp-tool-search args)` are refused, so each key is written out.
  This is fine for fixed shapes such as chat-turn and MCP search/invoke. It
  would hurt a capability whose input is fully dynamic.
- **The `wf/wait-for-instances` deadline option is `:deadline-ms`.** The
  control docs' `timeoutMs` is the field name, not the Lisp option.
- **The tool definitions `chat-turn` takes are flat**: `{name, description, parameters}`.
- **Everything else was already there:** `loop`/`recur` for turns, `mapv` with
  effects for dispatch, `try` to turn a failure into an answer, `control/start`
  with a dynamic `workflowId`, and connections passed as values
  (`:connection (:connection server)`).

## Found along the way

- **The hosted dry run is broken.** The Runtara MCP server's `dry_run` rejects
  any artifact that calls an agent ("the node rejected the workflow
  artifact"), even a single mocked `http/http-request`. Pure workflows and
  `wf/now` run. The spike's source does compile there.
- **The harness's fake wait host reports only completions.** `OtherRuns::end`
  marks every ended child `Completed`, so `Children::fail` looks like a
  completion with null output. The spike reports the failure to the wait host
  directly instead.
- **The authoring schema's "publishing" note is stale.** It says a workflow
  with control or suspending steps cannot be published as a workflow-agent
  (`mcp/tools/workflows.rs:518`). `publish_workflow_agent` has no such check,
  and a published workflow always runs as a child run.
- **E131/E132 still bar today's form from suspending or control tools.** In
  `lisp_step_rules.rs:443-462`, a published workflow agent (which suspends)
  cannot be a `wf/ai-agent` tool. As a plain workflow, the agent is not
  subject to that rule.

## Not covered

- **The workflow list comes from the caller.** Discovery by space or tag does
  not exist yet (a new control-surface call).
- **Publishing `agent.rt` as a workflow-agent and calling it from another
  workflow** needs a server. The code shows no refusal.
- **Memory**, through the memory agent's `load-memory`/`save-memory` around
  the loop.
- **Turn timeouts and the capacity retry path.** `control/start` has
  `:max-retries 5`.
- **Run view and console rendering** of a caller's single step and the
  agent's child run.
