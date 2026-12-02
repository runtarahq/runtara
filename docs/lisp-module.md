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
| Where an agent runs | Inside the workflow's artifact | As a component: inside the workflow's artifact. As a bare module: in a store of its own, called by the host |
| What records a step | Guest code, through `runtara:api` | The module's plug: through `runtara:api` as a component, through two imports as a bare module |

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
| Runtime module for a component | `crates/runtara-lisp-component` | The language's runtime, the durable plug over `runtara:api/checkpoints`, step events, the engine's own effects and every agent's call answered inside the module, and the workflow's entry. Staged as `runtara_lisp_component.wasm` |
| Component | `runtara_workflows::lisp_component`, `direct_wasm::compose_lisp_component` | Compiles against that runtime module, refuses what it cannot do yet, encodes the module as the workflow's logic and composes the artifact with the agents it calls |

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
sandbox run it as they run any workflow, with its agents composed into it by
`wac` as today. It is built in stages. **Stages 1 to 3 and the first half
of stage 4 are done: every call a workflow makes is made one after another.**
Futures and a mapping form with `:parallelism` compile and run, and give
what they give anywhere, but as a component their calls do not overlap yet.

### How the artifact is made

1. The workflow is compiled against `runtara_lisp_component.wasm`, with the
   same forms as the bare module and declarations that differ in how an
   agent is reached (`lisp_declarations::component_effect_declarations`).
   That runtime module exports a function for each effect it answers, named
   as the effect's import (`runtara_effect.runtara.core/log`), and the
   compiler has the workflow call it in place of an import.
2. An agent's call is answered by one function of the runtime module,
   `runtara_effect.agent`, whatever the agent. The runtime module is built
   once and imports no agent. Each agent effect is declared with the
   function its call is handed: the agent's own `invoke`
   (`runtara:agent-<id>/capabilities@1.0.0`, lowered synchronously). The
   compiler imports it into the workflow's module, holds it in the function
   table, and gives the call its place there; the runtime module calls it
   through a function pointer and reads the result it wrote. Which agent
   and capability a call is, the function reads from the call's site.
3. The compiler keeps three of the runtime module's exports in the linked
   module: the entry `runtara:agent-workflow-agent/capabilities@1.0.0#invoke`,
   its post-return, and `cabi_realloc`. The entry calls the workflow's `run`.
4. The linked module is encoded as a component. Its world is that of the
   runtime module, `runtara:lisp-logic/logic` (`crates/runtara-wit/wit-p3/lisp`:
   `runtara:api`'s `run`, `time`, `signals`, `checkpoints`, `events`,
   `inputs`, `waits`, `state` and `connections`, and `wasi:random`, with
   the workflow's entry exported), and one import more for each agent the
   module imports: a world made for the workflow when it is compiled.
5. It is composed as any workflow is: each agent's component wired to the
   import of it, the `runtara:api` component in front, the run shim behind.
   The artifact exports `wasi:cli/run`. No stdlib is composed or linked.
6. `artifact-metadata.json` is written beside it, as for any workflow: the
   agents composed (`agentComponents`, each with its id and the digests of
   its component and its metadata), the versions of trusted agents pinned,
   where the run may suspend, the memory floor, the shared components.
   There is no manifest and no support report; the compiler's description
   (`description.json`, and a custom section of the logic) stands where the
   manifest does.

### Nothing is unwound

Every import is lowered synchronously, an agent's `invoke` included, and the
entry is lifted synchronously. While a call is answered the workflow's code
is blocked where it stands, in wasmtime's own stack for it: an agent that
takes its time, and one that itself reaches the host, answer as they would
anywhere. So the code needs no pass that unwinds and resumes it (the way in
use has one, `direct_wasm/asyncify.rs`, because its calls overlap), and the
entry is plain Rust.

A run that suspends does not keep its stack either. The effect that cannot
answer in this launch says so, the workflow's `run` ends with what would
wake it, and the entry reports the outcome `suspended` with those wakes. The
next launch runs the workflow from the top over the same checkpoints, and
the plug answers every step that was recorded.

### What a component does

Each has a test in `crates/runtara-workflows/tests/lisp_component/mod.rs`,
run through `WorkflowExecutor::prepare_path` and `execute_prepared_invoke`.
An effect does what `runtara_component_host::lisp_effects` does for the bare
module, with the run's services reached through `runtara:api`.

| Kind | How |
|---|---|
| Conditionals, bindings, loops, mapping forms, the result | Compiled code |
| A failure, `try` | Compiled code; a failure that is not caught is the run's error |
| A log line | `runtara:api/events`: a `workflow_log` event |
| The clock and random values | `runtara:api/time` and `wasi:random`, recorded |
| The run's state | `runtara:api/state`, written once |
| Checkpoints | `runtara:api/checkpoints`: a relaunch over the same checkpoints replays what was recorded |
| Step events | `step_debug_start` and `step_debug_end`, when the run is debugged |
| An agent call | The agent's component, composed into the artifact. Its result is recorded, so a relaunch does not call it again. Its error is the step's, with `agentId`, `capabilityId` and `stepId`, and `try` catches it |
| `:connection` | The agent is given the connection's id, and under `_connection` what `runtara:api/connections` says of it, with no parameter of it. A connection the run does not have fails the call with `CONNECTION_NOT_RESOLVED` |
| `:timeout-ms` | A call that took longer fails with `STEP_TIMEOUT`, which another attempt may fix. The call is not cut short: see below |
| Retries | The same form as the bare module's: `:max-retries`, `:retry-delay-ms`, and the delay between attempts is a delay like any other |
| A delay | Waited out inside the launch when under a second (`runtara:api/time`'s `sleep`), else the run suspends until it is due. When it is due is kept with the run |
| A wait for a signal | A managed input (`runtara:api/inputs`); the run suspends on it. `:on-wait` and `:on-timeout` are the same form |
| A wait for other runs | `runtara:api/waits`; the run suspends until they have ended. The executor reports the wait beside the run's other wakes |
| A pause | The lifecycle command `checkpoints.put` reports is acknowledged (`runtara:api/signals`), and the run suspends at its next call until it is resumed |
| A child workflow | The form: the child's body in place, with calls of its own |
| The AI agent | The form: a loop of calls of `ai-tools` and of its tools, each recorded |
| Futures, a mapping form with `:parallelism` | Compiled code, run in order: each body's calls are made when the body before it has ended or suspended. The result is the bare module's. A body that suspends does not stop the others: the run suspends once every body has ended or is waiting, with what wakes each |

The run's input is read as the way in use reads it: an object with `data`
is `{data, variables}`, and anything else is the data itself.

### What a component refuses

A workflow with any of these does not compile under the switch, and says
which. The message starts `a workflow compiled to a component by the module
lowering cannot yet`:

| Kind | The message goes on |
|---|---|
| A capability whose metadata says it suspends | ``call an agent that suspends (`<agent>/<capability>`)`` |

An agent that suspends works in neither way: one that does so without saying it does fails its step with
`AGENT_SUSPENSION_NOT_SUPPORTED`.

### What a component does not do yet

- **Calls do not overlap.** The compiler runs parallel bodies ahead of their
  turn only where an effect has a `start` import, and as a component no
  effect has one (`lisp_declarations::component_effect_declarations`): the
  bodies of futures, and the items of a mapping form whatever its
  `:parallelism`, run in order, and three calls of 400 ms take 1.2 s. As a
  bare module they overlap. See stage 4.
- **A call is not cut short at its time limit.** The workflow's code is
  blocked until the agent answers, so a call past its `:timeout-ms`, or past
  the deadline it is under, fails only once the agent has answered, and what
  the agent did is done. The bare module's host drops the call at its limit.
  The time is read only for a call that names a limit or is under a
  deadline; any other has no limit of its own.
- **A pause or a cancel is seen only where the run writes a checkpoint**,
  not while a call is being answered or a short delay waited out. The way in
  use looks every second while it waits.
- **An agent that traps ends the run.** It shares the run's store. The bare
  module's host calls an agent in a store of its own and gives the workflow
  an error.
- **A workflow published as an agent is not composed.** An agent is one of
  the bundle's.
- **A workflow's declared variables are not compiled in.** `(:variables ctx)`
  reads what the run's input has. The environment adds the declared
  defaults to a run's stored input from the image's metadata, so a real run
  has them; a host that passes an input without them does not.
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
2. Done: agent calls, one after another.
3. Done: suspension. A delay, the waits, a pause, as the outcome a
   component reports.
4. Parallel bodies. Done: they compile and run in order (4a). Not done:
   their calls overlapping (4b). A call lowered synchronously blocks the
   whole workflow, so that needs an agent's `invoke` lowered asynchronously
   and a wait on several calls at once, behind the `start`, `wait` and
   `take` the compiler already emits. The same wait can cut a call short at
   its limit.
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
- **An agent that suspends** fails its step, and as a component is refused
  when it is compiled if its metadata says it suspends.
- **Runtara's header settings are not read**: `:durable`, the state schema,
  the rate-limit budget, the label settings and the time limits.
- **Every run is durable**, and writes two checkpoints a step.
- **Step events lack a step's inputs**, and its duration.
- **A retry's attempts are not audited** (`record-retry-attempt`), and the
  rate-limit wait budget is not kept.
- **The dependency on the compiler is a path** to a sibling checkout
  (`../runtara-compiler`), so CI cannot build this branch. It becomes a git
  dependency pinned by revision once that repository is pushed.
