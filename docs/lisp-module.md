# Workflows compiled to a module

A second way a workflow in Runtara Lisp becomes wasm, beside the one in use.
It is built on the Runtara Lisp compiler, which lives in a repository of its
own (`runtarahq/runtara-compiler`), and is behind a switch: nothing uses it
unless asked. This page says what exists, how to try it, and what does not
work yet.

| | The way in use | Compiled to a module |
|---|---|---|
| What the compiler makes | A manifest that the stdlib interprets, in a component composed with the stdlib and the agents | A core module that calls one imported function for each effect |
| Where the language lives | `runtarahq/runtara-compiler` | `runtarahq/runtara-compiler` |
| Where an agent runs | Inside the workflow's artifact | In a store of its own, called by the host |
| What records a step | Guest code, through `runtara:api` | The module's plug, through two imports |

Figures for both are in `lisp-compiler-baseline.md`.

The module is made two ways. As a **bare module** it is run by a host that
answers its imports: that is how every kind below is tested. As a
**component** it is an artifact like any workflow's, run by the ordinary
executor: that is the route a real run will take, and it is built in stages.
See "As a component".

## The parts

| Part | Where | What it does |
|---|---|---|
| Runtime module | `crates/runtara-lisp-module` | The language's runtime, the durable plug over the run's checkpoints, and step events. Built for `wasm32-unknown-unknown`, staged as `runtara_lisp_module.wasm` |
| Effect declarations | `runtara_workflows::lisp_declarations` | Tells the compiler what a workflow may call: every capability of every agent in the catalog, and the engine's own effects under `runtara.core` |
| Forms | `runtara_workflows::lisp_forms` | What a call means when it is more than one call of an effect: retries, a child workflow run in place, a wait's handlers, the AI agent |
| Module host | `runtara_component_host::lisp_module` | Instantiates the bare module and satisfies its imports |
| Effects | `runtara_component_host::lisp_effects` | Answers each effect of the bare module with the services every run is served |
| Runtime module for a component | `crates/runtara-lisp-component` | The language's runtime, the durable plug over `runtara:api/checkpoints`, step events, the engine's own effects answered inside the module, and the workflow's entry. Staged as `runtara_lisp_component.wasm` |
| Component | `runtara_workflows::lisp_component`, `direct_wasm::compose_lisp_component` | Compiles against that runtime module, refuses what it cannot do yet, encodes the module as the workflow's logic and composes the artifact |

## Trying it

```sh
scripts/build-agent-components.sh        # also builds the runtime module
RUNTARA_AGENT_COMPONENTS_DIR=target/agent-components cargo test -p runtara-workflows \
  --features direct-wasm-integration-tests \
  --config 'profile.dev.package.runtara-component-host.opt-level=3' \
  --test direct_wasm_execute lisp_module::
```

`runtara_workflows::lisp_compile::compile_lisp_workflow` compiles with the
Runtara Lisp compiler when `RUNTARA_LISP_LOWERING=module`, or inside
`LispLowering::Module.scope(..)`, and makes a component: see "As a
component". The tests of it are `lisp_component::` in the same test target.

A bare module is made by `lisp_module::compile_lisp_module`, or written as a
build's `workflow.wasm` by `lisp_compile::compile_lisp_workflow_to_module`.
`WorkflowExecutor::prepare_lisp_module` and `execute_lisp_module` run one.

## What a workflow is written in

The language of `runtarahq/runtara-compiler`, for both ways: Runtara no
longer has a copy of its own. What a call means to Runtara, its steps and
its header settings, is read in `runtara_dsl::lisp_steps`. A source saved
before the change may need its spellings updated:

| | Before | Now |
|---|---|---|
| Catching an error | `(wf/try (fn [] ..) (fn [err] ..))` | `(try (fn [] ..) (fn [err] ..))` |
| Raising one | `(wf/fail {..})` | `(fail {..})`, a function |
| A wait's handlers | Keys of the wait's map | Options of the call: `(wf/wait-for-signal {..} {:id "x" :on-wait (fn [request] ..)})` |
| A mapping form's options | Batch size, retries and more | `:id`, `:name`, `:parallelism`, `:timeout-ms` |
| `runtara.core` | Known to the language | Required like any namespace: `[runtara.core :as wf]` |

## What works

Each has a test in `crates/runtara-workflows/tests/lisp_module/mod.rs`.

| Kind | How |
|---|---|
| Conditionals, bindings, the result | Compiled code |
| A log line | `runtara.core/log`: a `workflow_log` event of the run |
| A failure | `fail`: the run's error, with its code, message and category |
| A delay | `runtara.core/delay`: waited out when under a second, else the run suspends until it is due. When it is due is kept with the run |
| The clock and random values | `runtara.core/now`, `rand`, `rand-int`, `random-uuid`: recorded, so a relaunch sees the same |
| The run's state | `runtara.core/set-state`, `get-state`: the state service, written once |
| An agent call | `<agent>/<capability>`: the agent's component, called in a store of its own and served the workflow API as the run. `:connection` and `:timeout-ms` are read from the options |
| Retries | A form: a loop of attempts with a delay between them. 3 retries from 1 s, or 5 from 2 s for a rate-limited capability; `:max-retries` and `:retry-delay-ms` change them. An error is retried when it says it may be and is not permanent |
| `try` | Compiled code |
| Loops and mapping forms | Compiled code; each pass has its own place in the run's record |
| Futures and `pmap` | The calls are started ahead of their turn and overlap |
| A wait for a signal | `runtara.core/wait-for-signal`: a managed input; the run suspends on it. `:on-wait (fn [request] ..)` and `:on-timeout (fn [] ..)` are a form: someone is told once the request is made, and the timeout's value is the wait's when nobody answered |
| A wait for other runs | `runtara.core/wait-for-instances`: the run suspends until the runs it names have ended, or any of them under `:mode :any`. The wait is reported beside the run's other wakes |
| A child workflow | A form: the child's body in place, with the call's input as its input |
| A pause | Seen where the run records an outcome; the run suspends until it is resumed |
| The AI agent | A form (`lisp_forms/ai_agent.rs`): a loop, in Runtara Lisp, around calls that are already effects. See below |

### The AI agent

`(wf/ai-agent {:system .. :user .. :connection ..})` is read as
`runtara_dsl::lisp_steps` reads it for the way in use, and gives the same
`{:response .. :iterations .. :toolCalls [..]}`. No effect is added for it:

| Part | How |
|---|---|
| A turn | A call of `ai-tools/chat-turn`, which keeps the conversation: it is given the conversation and what the tools answered, and gives it back with the answer or the tools the model asks for. It is recorded like any call, so a relaunch does not ask the model again. `:model`, `:temperature`, `:max-tokens` and `:output-schema` are its inputs |
| The loop | Compiled code: a turn, then the tools it asked for, while the model asks for tools and fewer than `:max-iterations` turns (10) have run. With its turns run out the response is `nil` |
| A tool that is a capability | The call of that capability, with the model's arguments and the tool's `:fixed-inputs` over them. The model is not offered the fixed inputs. `:connection`, `:timeout-ms`, `:max-retries` and `:retry-delay-ms` are the call's |
| A tool that is a child workflow | The child run in place, as a child workflow is. The model is offered the child's `:inputs` |
| A tool that is a wait | A wait for a signal: the run suspends, and the model is answered `{:status "received" :human_response ..}` |
| An MCP server (`:mcp`) | Two tools, `<server>_search` and `<server>_invoke`: the `mcp` agent's `mcp-tool-search` and `mcp-tool-invoke`, over the server's connection |
| A tool that fails | Its error is what the model is answered; a tool it was not offered answers `[]` |
| Memory (`:memory`) | The memory agent's `load-memory` before the first turn and `save-memory` after the last. The conversation is cut to `:max-messages` (50) first: its oldest messages dropped, or under `:strategy :summarize` made one by `ai-tools/summarize-memory` |
| Time limits | `:turn-timeout-ms` is the turn's, given to the model's agent, and the host waits 5 s longer. `:timeout-ms` is a deadline over every call the agent makes |
| Retries | A turn that fails is asked again `:max-retries` times (0), `:retry-delay-ms` apart at first (1 s) |
| Steps | The agent is a step, and so is each call inside it: `<id>.turn`, `<id>.tool.<name>`, `<id>.memory_load`, `<id>.memory.compact`, `<id>.memory_save`. A turn's number, and a tool call's place in its turn, are in the step's loop indices |

An agent is given its connection as the host's connection service describes
it (`_connection`, with the integration it is of), as a workflow that is a
component gives it: the model's agent reads its provider from there.

## As a component

The route a real run takes: the compiled module becomes a component of the
world every workflow's logic has, so the executor, the runner and the
sandbox run it as they run any workflow, and an agent will be composed into
it by `wac` as today. It is built in stages. **Stage 1 is done: a workflow
that calls no agent and does not suspend.**

### How the artifact is made

1. The workflow is compiled against `runtara_lisp_component.wasm`, with the
   same effect declarations and forms as the bare module. That runtime
   module exports a function for each effect it answers, named as the
   effect's import (`runtara_effect.runtara.core/log`), and the compiler has
   the workflow call it in place of an import.
2. The compiler keeps three of the runtime module's exports in the linked
   module: the entry `runtara:agent-workflow-agent/capabilities@1.0.0#invoke`,
   its post-return, and `cabi_realloc`. The entry calls the workflow's `run`.
3. The linked module is encoded as a component of the world
   `runtara:lisp-logic/logic` (`crates/runtara-wit/wit-p3/lisp`): it imports
   `runtara:api`'s `run`, `time`, `checkpoints`, `events` and `state` and
   `wasi:random`, and exports the workflow's entry. Every import is lowered
   synchronously and the entry is lifted synchronously: nothing in such a
   workflow waits for anything but the answer of the call it is making.
4. It is composed as any workflow is: the `runtara:api` component in front,
   the run shim behind. The artifact exports `wasi:cli/run`. No stdlib is
   composed or linked, and no agent.
5. `artifact-metadata.json` is written beside it, as for any workflow: the
   agents called (none), the memory floor, the shared components. There is
   no manifest and no support report; the compiler's description
   (`description.json`, and a custom section of the logic) stands where the
   manifest does.

### What a component does (stage 1)

Each has a test in `crates/runtara-workflows/tests/lisp_component/mod.rs`,
run through `WorkflowExecutor::prepare_path` and `execute_prepared_invoke`.

| Kind | How |
|---|---|
| Conditionals, bindings, loops, mapping forms, the result | Compiled code |
| A failure, `try` | Compiled code; a failure that is not caught is the run's error |
| A log line | `runtara:api/events`: a `workflow_log` event |
| The clock and random values | `runtara:api/time` and `wasi:random`, recorded |
| The run's state | `runtara:api/state`, written once |
| Checkpoints | `runtara:api/checkpoints`: a relaunch over the same checkpoints replays what was recorded |
| Step events | `step_debug_start` and `step_debug_end`, when the run is debugged |

The run's input is read as the way in use reads it: an object with `data`
is `{data, variables}`, and anything else is the data itself.

### What a component refuses

A workflow with any of these does not compile under the switch, and says
which. The message starts `a workflow compiled to a component by the module
lowering cannot yet`:

| Kind | The message goes on |
|---|---|
| An agent call, and with it retries and the AI agent | ``call an agent (`<agent>/<capability>`)`` |
| A delay, a wait for a signal, a wait for other runs | ``use `runtara.core/<effect>`, which suspends the run`` |
| Futures, a mapping form with `:parallelism` | ``run calls that overlap (a future, or a mapping form with `:parallelism`)`` |

All of them work as a bare module.

### What a component does not do yet

- **A workflow's declared variables are not compiled in.** `(:variables ctx)`
  reads what the run's input has. The environment adds the declared
  defaults to a run's stored input from the image's metadata, so a real run
  has them; a host that passes an input without them does not.
- **A pause is not seen.** A lifecycle signal waiting at a checkpoint is
  ignored: acting on one is a suspension, which is stage 3.
- **A child workflow run in place** compiles where the child is itself one
  of the kinds above, and has no test as a component.
- **A service of the run's that fails** (a checkpoint, an event, the clock)
  stops the workflow's effects and ends the run with `HOST_ERROR`; the
  outcome that was being recorded is not kept.
- **The image is not told apart.** The lowering is not in the tag that
  identifies a compiled image (`direct_lowering_tag`), and the checkpoint
  scopes of a child are not collapsed, since the artifact has no manifest
  for the host to read them from (`shared_child_steps`).
- **Only `compile_lisp_workflow` goes this way.** The compile service, the
  compile sandbox and the server compile through `compile_request`, which
  does not read the switch: that is stage 5.

### The stages

1. Done: no agent call.
2. One agent call: the agent composed in, its `invoke` lowered
   asynchronously, the workflow's code unwound and resumed around the wait
   by Runtara's own asyncify pass (`direct_wasm/asyncify.rs`).
3. Suspension: a delay, the waits, a pause, as the outcome a component
   reports.
4. Calls that overlap.
5. The switch reaches the compile service and the sandbox.

## What does not work yet

- **No production run goes this way.** See "As a component" for how far the
  route to one has got.
- **As a bare module, a run in a process of its own (`runtara-run`)
  cannot.** That process holds a guest and nothing else, and a bare
  module's agents are called by the host. The component route is the answer
  to this: the bare module stays the test harness.
- **The AI agent** does not compile with either of these:
  - `:durable false` or `:breakpoint true`;
  - on a tool that is a child workflow, `:child-version` other than
    `:latest`, `:timeout-ms`, `:max-retries` or `:retry-delay-ms`.

  And it differs from the way in use in these:
  - a tool's `:fixed-inputs` are merged over the model's arguments key by
    key, not into the maps under a key;
  - a tool that is a wait ends at its `:timeout-ms`, and the model is
    answered the timeout. In the way in use such a wait has no time limit;
  - `:timeout-ms` on the agent is kept here, and is not in the way in use;
  - `:mcp` works here, and is read but not acted on in the way in use;
  - a tool call's step is the tool's own (`Agent`, `WaitForSignal`), told
    apart by its loop indices, not an `AiAgentToolCall` numbered in its id;
    memory has no events of its own beside its calls' steps;
  - every turn's record holds the conversation so far, so a long
    conversation is kept once for each of its turns;
  - it has been tried against no real provider. One test calls the
    `ai-tools` agent itself, with a stand-in where the host sends its
    requests; the others stand in for that agent, the memory and `mcp`.
- **A wait's response schema** reaches the host as written, not converted,
  and a response is not checked against it. `:on-wait` and `:on-timeout`
  are options of the call, beside `:id`, and not keys of the wait's map as
  in `runtara-dsl`.
- **A child workflow** is only run in place. Its inputs are not checked
  against its `:inputs`, its errors are not wrapped as a child's, its
  version is not chosen, and it shares the parent's state.
- **An agent that suspends** is refused.
- **Runtara's header settings are not read**: `:durable`, the state schema,
  the rate-limit budget, the label settings and the time limits.
- **Every run is durable**, and writes two checkpoints a step.
- **Step events lack a step's inputs**, and its duration.
- **A retry's attempts are not audited** (`record-retry-attempt`), and the
  rate-limit wait budget is not kept.
- **The dependency on the compiler is a path** to a sibling checkout
  (`../runtara-compiler`), so CI cannot build this branch. It becomes a git
  dependency pinned by revision once that repository is pushed.
