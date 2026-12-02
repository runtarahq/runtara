# Workflows compiled to a module

A second way a workflow in Runtara Lisp becomes wasm, beside the one in use.
It is built on the Runtara Lisp compiler, which lives in a repository of its
own (`runtarahq/runtara-compiler`), and is behind a switch: nothing uses it
unless asked. This page says what exists, how to try it, how to turn it on,
and what does not work yet.

| | The way in use | Compiled to a module |
|---|---|---|
| What the compiler makes | A manifest that the stdlib interprets, in a component composed with the stdlib and the agents | A core module that calls one imported function for each effect |
| Where the language lives | `runtarahq/runtara-compiler` | `runtarahq/runtara-compiler` |
| Where an agent runs | Inside the workflow's artifact, in as many copies as its calls may overlap | As a component: inside the workflow's artifact, once. As a bare module: in a store of its own, called by the host |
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
| Where Runtara compiles | `runtara_workflows::compile_request` | `compile_lisp_workflow_direct`, and a request handed to a compiler elsewhere, make that artifact under the switch. See "Turning it on" |

## Trying it

```sh
scripts/build-agent-components.sh        # also builds the runtime module
RUNTARA_AGENT_COMPONENTS_DIR=target/agent-components cargo test -p runtara-workflows \
  --features direct-wasm-integration-tests \
  --config 'profile.dev.package.runtara-component-host.opt-level=3' \
  --test direct_wasm_execute lisp_module::
```

`runtara_workflows::lisp_compile::compile_lisp_workflow` (the CLI's and the
REPL's entry) and `compile_request::compile_lisp_workflow_direct` (the
server's) compile with the Runtara Lisp compiler when
`RUNTARA_LISP_LOWERING=module`, or inside `LispLowering::Module.scope(..)`,
and make a component: see "As a component" and "Turning it on". The tests of
it are `lisp_component::` in the same test target.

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
`wac` as today. It was built in stages, and **all five are done**: a
workflow's calls are made through its agents composed into the artifact,
those of parallel bodies overlap, a call is cut short at its time limit, and
the switch reaches where Runtara compiles.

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
   (`runtara:agent-<id>/capabilities@1.0.0`, lowered asynchronously:
   `[async-lower]invoke`). The compiler imports it into the workflow's
   module, holds it in the function table, and gives the call its place
   there; the runtime module calls it through a function pointer, waits for
   the call and reads the result it wrote. Which agent and capability a call
   is, the function reads from the call's site. A call of parallel bodies
   is started through `runtara_effect.agent!start`, and those started are
   waited for and taken through `runtara.wait` and `runtara.take`: three
   more functions of the runtime module, which the compiler's parallel
   forms call where an effect can be started. A call of a workflow published
   as an agent is handed nothing: it goes to `runtara_effect.child-run`,
   and which workflow it starts the module carries. See "A workflow
   published as an agent".
3. The compiler keeps three of the runtime module's exports in the linked
   module: the entry `runtara:agent-workflow-agent/capabilities@1.0.0#invoke`,
   its post-return, and `cabi_realloc`. The entry calls the workflow's `run`.
4. The linked module is encoded as a component. Its world is that of the
   runtime module, `runtara:lisp-logic/logic` (`crates/runtara-wit/wit-p3/lisp`:
   `runtara:api`'s `run`, `time`, `signals`, `checkpoints`, `events`,
   `inputs`, `waits`, `state`, `connections`, `operations` and `tasks`, and
   `wasi:random`, with the workflow's entry exported), and one import more
   for each agent the module imports: a world made for the workflow when it
   is compiled.
5. It is composed as any workflow is: each agent's component wired to the
   import of it, the `runtara:api` component in front, the run shim behind.
   The artifact exports `wasi:cli/run`. No stdlib is composed or linked.
6. `artifact-metadata.json` is written beside it, as for any workflow: the
   agents composed (`agentComponents`, each with its id and the digests of
   its component and its metadata), the versions of trusted agents pinned
   (those of the agents composed, and those each workflow published as an
   agent that it calls was published against),
   where the run may suspend, the memory floor, the shared components, and
   each child workflow compiled into the module (`childWorkflows`, with the
   SHA-256 of its source where a manifest's would be).
   There is no manifest and no support report; the compiler's description
   (`description.json`, and a custom section of the logic) stands where the
   manifest does.

### Nothing is unwound

The entry is lifted synchronously and the run's services are lowered
synchronously. While a service answers, the workflow's code is blocked where
it stands, in wasmtime's own stack for it. So the code needs no pass that
unwinds and resumes it (the way in use has one, `direct_wasm/asyncify.rs`,
for a workflow published as an agent, whose entry is lifted with a
callback), and the entry is plain Rust.

An agent's `invoke` is lowered asynchronously, and the workflow's code is
still not unwound: the runtime module starts a call, puts the subtask in a
waitable set and blocks in `waitable-set.wait` until it has returned. A
component may block there from an entry lifted synchronously because the
entry is an `async func`: wasmtime suspends the entry's stack and runs
whatever else is ready. See "Calls that overlap, and a call cut short".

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
| The run's state | `runtara:api/state`, written once, each value checked against the field the header declares and kept in canonical form. See "State, and a workflow that is not durable" |
| Checkpoints | `runtara:api/checkpoints`: a relaunch over the same checkpoints replays what was recorded. What was recorded inside a step goes when the step's outcome is recorded. See "What a run keeps of a step that is done" |
| Step events | `step_debug_start` and `step_debug_end`, on every run of a workflow compiled under `track_events`, and on none of one compiled without it: see "Step events" below |
| An agent call | The agent's component, composed into the artifact. Its result is recorded, so a relaunch does not call it again. Its error is the step's, with `agentId`, `capabilityId` and `stepId`, and `try` catches it |
| `:connection` | The agent is given the connection's id, and under `_connection` what `runtara:api/connections` says of it, with no parameter of it. A connection the run does not have fails the call with `CONNECTION_NOT_RESOLVED` |
| `:timeout-ms` | A call past its limit is asked to stop and fails with `STEP_TIMEOUT`, which another attempt may fix: what the agent was waiting for is given up. An agent that does not give way while it works is found late once it has answered, and fails the same way |
| Retries | The same form as the bare module's: `:max-retries`, `:retry-delay-ms`, and the delay between attempts is a delay like any other |
| A delay | Waited out inside the launch when under a second (`runtara:api/time`'s `sleep`), else the run suspends until it is due. When it is due is kept with the run |
| A wait for a signal | A managed input (`runtara:api/inputs`); the run suspends on it. `:on-wait` and `:on-timeout` are the same form. `:on-timeout` is `(fn [] value)` or the value itself, as an option of the call or a key of the wait's map, as the way in use reads it |
| A wait for other runs | `runtara:api/waits`; the run suspends until they have ended. The executor reports the wait beside the run's other wakes. A settled wait is released once its result is recorded, as the way in use drops one; a wait still open when its run ends is not released by the run, here or the way in use |
| A pause | The lifecycle command `checkpoints.put` reports is acknowledged (`runtara:api/signals`), and the run suspends at its next call until it is resumed |
| A child workflow | The form: the child's body in place, with calls of its own |
| The AI agent | The form: a loop of calls of `ai-tools` and of its tools, each recorded |
| An agent that suspends | A capability whose metadata says it suspends is called inside an operation of the run's (`runtara:api/operations`), as the way in use calls one. See "An agent that suspends" |
| The control agent | Its calls are made inside an operation of the run's, as the way in use makes them. See "An agent that suspends" |
| A workflow published as an agent | The published workflow run as a child run of this one (`runtara:api/tasks`), which the run suspends on a wait for (`runtara:api/waits`). See "A workflow published as an agent" |
| A dry run | The same module with the mock agent composed in place of every agent not kept real, its calls answered by mocks under the compiler's step ids. See "A dry run" |
| Futures, a mapping form with `:parallelism` | Compiled code: the agent calls of the bodies are started ahead of their turn and waited on together, so they overlap, as many at once as there are bodies or as `:parallelism` says. The result is what running them in order gives. A body that suspends does not stop the others: the run suspends once every body has ended or is waiting, with what wakes each |

The run's input is read as the way in use reads it: an object with `data`
is `{data, variables}`, and anything else is the data itself.

### Step events

The way in use compiles a step's events into the workflow under
`track_events` (the server compiles with it unless a workflow's version says
otherwise, and keeps an image for each setting), and a launch changes
nothing: a debugged launch is one where breakpoints stop the run. This route
does the same. The runtime module is built once, so the setting cannot be
built into it: the compiler has the module carry it
(`lisp_component::ComponentSettings`, the compiler's
`compile_kernel_carrying`), as a text written with the module's tables,
which the plug reads once when the first step is entered. A workflow
compiled without it asks nothing of the host for a step's events: no event,
and no reading of the clock. `LispCompileOptions::track_events` and a
compile request's `track_events` both reach it.

### Calls that overlap, and a call cut short

The runtime module answers an agent's call over the agent's `invoke` lowered
asynchronously (`crates/runtara-lisp-component`, "An agent's call"):

| | How |
|---|---|
| A call | `invoke` is called and gives the call's state. Where it has not returned, its subtask is put in a waitable set and the module blocks in `waitable-set.wait` until the subtask has |
| Parallel bodies | The compiler's parallel forms start each body's call through the effect's `start` (`runtara_effect.agent!start`, which gives a ticket), wait for those started (`runtara.wait`) and take each answer in order (`runtara.take`). The calls started are in one waitable set, so they are under way together |
| A time limit | Where a call under way names a `:timeout-ms` or is under a deadline, the host's timer (`runtara:api/time`'s `sleep`, lowered asynchronously) is in the set with it. When the timer returns first the call is taken out of the set and asked to stop (`subtask.cancel`), and its answer is `STEP_TIMEOUT`. A call with no limit of its own and under no deadline has none, and the clock is not read for it |
| What is left at the end | A call started and never waited for is asked to stop before the entry returns |

**Tried before it was built** (2026-12-02, wasmtime 50.0.3, wit-bindgen
0.58, this repository's agents), with the test agent's `delay-in-ms`, which
blocks in a synchronous sleep, and the `http` agent against a service that
waits before it answers. Times are of a second launch, after wasmtime had
compiled the artifact:

| What was run | Took | What it shows |
|---|---|---|
| Two futures, each `http` to a service that waits 400 ms | 448 ms, two requests in flight at once | Two calls of one agent overlap, in the one instance the artifact has: its `invoke` is lifted with a callback, and is entered again while a call waits |
| A future of `http` (400 ms), then one of `delay-in-ms` (400 ms) | 464 ms | A call that waits in the host goes on while another agent works |
| A future of `delay-in-ms` (400 ms), then one of `http` (400 ms) | 862 ms | An agent that does not give way runs to its end inside its start: the next call starts after it |
| Two futures of `delay-in-ms` (400 ms each) | 863 ms | The same, for one agent |
| `http` to a service that waits 2 s, under `:timeout-ms 200` | 236 ms, `STEP_TIMEOUT`, the request given up | The call is cut short at its limit |
| `delay-in-ms` of 2 s under `:timeout-ms 200` | 2.05 s, `STEP_TIMEOUT` | An agent that does not give way cannot be asked to stop, and is found late |

So what was read in wasmtime's sources held: whether a task may block is
decided by the type of the function called, and the entry is an `async
func`. What was expected of an instance did not: an agent's instance is
entered again while a call of it waits, so no copies of an agent are needed
for its calls to overlap, and none are composed (the way in use composes
them, `parallel_pools`).

Tested, in `lisp_component::` of `direct_wasm_execute`, with no assertion on
how long anything took: the service the agents' requests reach holds each
request until two are in flight at once, and counts
(`the_calls_of_parallel_bodies_overlap_and_a_relaunch_makes_none`: two
futures, and a mapping form of three items under `:parallelism 2`, are never
more nor fewer than two at once); a service that would answer in a minute is
not waited for, and the request is seen to be dropped
(`a_call_past_its_time_limit_is_cut_short`, which also holds the agent that
is found late).

### An agent that suspends

A capability may answer that it is to be called again later, with a state
to be given back (`suspended`, in `runtara:agent/types`). The runtime module
is built once and knows no agent, so the module carries which of the
workflow's effects those are (`suspending`, beside `trackEvents`, in what
`lisp_component::ComponentSettings` has it carry). For such a call:

| When | What is done |
|---|---|
| Before the call | The operation is entered (`operations.enter`), under the key the way in use gives an agent's step (`runtara:v2:["agent","",[],[<path>],[[],"<step>"]]`), and what it kept of an earlier launch is put in the agent's input under `_operation` |
| The agent suspends | The operation keeps the state (`operations.suspend`), and the run suspends until the soonest time the agent named, or until the call's time is up. An agent may name times only. Launched again, the run replays to this call and makes it again, with the state |
| The agent completes | The operation is left, and released once the call's outcome is recorded |
| The agent fails, or its time is up | The operation is left with nothing kept: another attempt starts afresh |

Such a call always has a time limit, 180 s where it names none, counted
from the first call and kept with the run (`lisp/deadline/<site>/<path>`),
so a relaunch does not start it again. A suspension that leaves a second or
less of it fails the call with `AGENT_TIMEOUT`; one the host refuses fails
it with `AGENT_INVALID_SUSPENSION`.

Tested (`an_agent_that_suspends_is_given_back_what_it_kept_when_the_run_is_launched_again`)
with a capability of the test agent made for it, `testkit/park`: none of
the bundle's agents suspends.

**The control agent's calls** do not suspend and are made inside an
operation all the same (`runtara_dsl::agent_meta::is_operation_scoped`): the
host names what such a call does to another run by the operation, so a
relaunch that makes the call again does it once. The module carries which
effects those are (`operationScoped`), the operation is entered under the
same key and left when the call has ended, and the agent is given its id
under `_operation`. A mutation made outside one was refused by the host
(`requires-operation`), so no control call that starts, cancels or signals a
run worked before. Tested with `control/start`
(`a_control_call_is_made_inside_an_operation_of_the_run_s`), and with
`control/get`, `control/cancel` and a wait for the runs started
(`a_run_starts_reads_waits_for_and_cancels_its_children_through_control`);
the agent's other calls go the same way and were not run.

**A call that is not durable** (`:durable false` among a call's options)
records nothing: not its outcome, nor its step's. Launched again, the run
makes the call again. For a control call that is the point: the operation
is entered under the same key, the host answers from what it kept of the
operation, and the answer says it is a replay (`replayed`). The operation
of such a call is not released when the call ends. Tested:
`a_control_call_that_is_not_durable_is_made_again_under_the_same_operation`.

### A workflow published as an agent

A workflow published as an agent (`publish-agent`) is called like any agent,
`(<slug>/run {..inputs} {..options})`, and **always runs as a child run of
its caller**, whether or not it may suspend. Nothing of it is composed into
the caller, so nothing in the caller has to unwind when the call is given
up: the child is a run, and is cancelled as one.

**The call.** The catalog says which workflow and version a capability runs
(`workflowRun`). Such an effect is declared to call
`runtara_effect.child-run` (`lisp_declarations::component_effect_declarations`),
and the module carries what each starts (`childRuns`, beside `trackEvents`
and `suspending`: `workflow:<workflow id>@<version>`). The runtime module
(`crates/runtara-lisp-component`, "A workflow published as an agent"):

| When | What is done |
|---|---|
| The call is first made | When it was made and when its time is up are kept with the run, where an agent's call keeps its deadline (`lisp/deadline/<site>/<path>`). Its time is the sooner of `:timeout-ms` and the deadline the call is under; a call that names neither has none |
| Every launch, until the outcome is recorded | The child is started (`tasks.start`, with the call's input as the child's `data`) under the call's key and the time it was first made, so the host finds the child an earlier launch started, and its outcome is read without waiting (`tasks.outcome`) |
| The child still runs | A wait on it is registered under the call's key as an agent's step (`runtara:v2:["agent","",[],[<path>],[[],"<step>"]]`, with the call's deadline), and the run suspends on it, to be woken when the child ends and, where the call has a time limit, when that time is up |
| The child completed | Its output is the call's value. The task and the wait are released |
| The child failed | Its error is the call's, with `agentId`, `capabilityId` and `stepId`; `try` catches it, and one that says another attempt may fix it is retried with a child of its own (each attempt is another place in the run's record) |
| The call's time is up and the child still runs | The child is cancelled (`tasks.release`) and the call fails with `AGENT_TIMEOUT`, which is not retried |
| The child was cancelled, or trapped | `CANCELLED`, `CHILD_RUN_TRAPPED` |
| The tenant has no room for another run (`capacity`, with when to try again) | The run suspends until then, and starts the child when it is launched again |
| The host cannot start or read the child | `CHILD_RUN_UNAVAILABLE` |

**Parallel bodies.** The effect has a `start` (`runtara_effect.child-run!start`),
so the children of a mapping form's bodies under `:parallelism`, and of
futures, are all started before the run suspends on any, each with a wait of
its own. The run is launched again when any of them ends, and goes on once
all have. A suspension may name sixteen wakes and the host refuses one that
names more, which ends the launch with no outcome: so a run names the
soonest time it is to be woken at, once, and as many of its waits for other
runs as there is room for. The host wakes the run for every wait the run
registered, named or not.

**Publishing.** `publish-agent` under the switch compiles the workflow as
its own run's artifact (`compile_request::compile_lisp_published_agent_as_component`,
and a publish request carries the lowering to a compiler elsewhere), with no
step events, and stages that artifact with the agent's metadata where it
staged the agent's component: `runtara_agent_<slug>.wasm` and `.meta.json`
in the tenant's directory. The metadata's `workflowRun` names the version
and always says `parks`, which is what makes a caller start it as a run. The
version's own image is compiled too, as it was for one that suspends: the
child run is a run of it. What keeps a workflow from being composed into a
caller (`analyze_lisp_workflow_agent_safety`) keeps none from being
published: any workflow can be run.

**Trusted pins.** A caller records what the published workflow was published
against, as it did when it composed it: the compile reads the pins of the
staged artifact (`direct_wasm::compile::trusted::pin_called_workflow_agents`)
and adds them to the caller's. When the bundle has another version of a
trusted built-in than the staged artifact pins, the caller's compile is
refused as before (`StaleTrustedDependency`, naming the agent to publish
again), and a republish releases it.

**A retry from a step** clears the call's record with its outcome, and the
wait under its key (`runtara_component_host::lisp_module::retried_records`),
so the call starts another child.

Tested in `lisp_component::` of `direct_wasm_execute`, over a control host
that keeps child runs in memory:
`a_workflow_published_as_an_agent_runs_as_a_child_run_started_once`,
`a_child_run_s_failure_is_the_call_s_and_a_retry_starts_another_child`,
`a_child_run_past_the_call_s_time_limit_is_cancelled`,
`the_children_of_parallel_bodies_run_at_once`,
`a_child_run_there_is_no_room_for_is_started_when_there_is` and
`a_published_workflow_s_trusted_pins_are_its_caller_s_and_a_stale_one_is_refused`
(which also sends the publish request to a compiler elsewhere). Each
publishes through the publish compile. Not run: `publish-agent` through a
server, a child run a server starts, and a retry from a step of such a
call, all of which need a database.

What differs from the way in use, and what is not done:

- **A published workflow that does not suspend is a child run too.** The way
  in use composes it into its caller and runs it in the caller's launch. Here
  the caller suspends, and goes on when the child has ended: a launch more,
  and a run more in the tenant's count.
- **What a published workflow starts is its own child, not its caller's.**
  Composed into its caller, a published workflow that calls
  `control/start` starts a child of the caller, which the caller may cancel.
  Run as a child run it starts a child of its own.
  `e2e/test_workflow_agent_parity.sh` checked the first in its last step,
  and now checks this.
- **`:parallelism` bounds how many children run at once.** A child still
  running holds its place: the run suspends at the end of a group of that
  many items with a body waiting, and the items after it are begun when
  none of the group waits (the compiler's doing, for any body that
  suspends). A group is taken whole: the next begins when all of it is done.
- **A deadline around the call**: a call given up because the `:timeout-ms`
  of a mapping form or a loop around it passed fails as that form's timeout,
  `SPLIT_TIMEOUT` or `WHILE_TIMEOUT`, as the way in use fails the form. A
  child still running then is not cancelled by the call, as it is at the
  call's own limit: it is cancelled when the run ends, by the host, and one
  that ends in the meantime has completed. An
  agent's call under such a deadline fails the same way. The module carries
  which steps have a limit (`deadlines`), and the form is taken to be the
  nearest such step around the call. A form whose bodies make no call when
  its time passes (they only wait) is not failed by it.
- **A bare module** has no child runs: there a published workflow's call is
  an agent's call, which the host would have to answer.
- **The staged file is a workflow's artifact, not an agent's component.** A
  compile the way in use never composes it, since its metadata says `parks`.

### A dry run

A dry-run build (`compile_request`'s `dry_run`) is the same module, built so
that a dry run's host can answer it (`runtara_component_host::dry_run`):

| | How |
|---|---|
| Agents | Every agent the workflow calls, but those the request keeps real (`real_agents`), is composed as a copy of the mock agent (`runtara_dry_run_mock.wasm`), which asks the host for each answer. Its entry is what the runtime module calls as it calls any agent's |
| A workflow published as an agent | Called as an agent, and so mocked: a dry run starts no run. Keeping one real is refused when the build is compiled |
| Step events | Always on, whatever the request says: the host learns which step is calling from them |
| Parallel bodies | Made in order: no effect has a `start` in such a build, so the step that started last is the one calling |
| The clock, random values, waits and delays | The host's, through `runtara:api` and `wasi:random`, as for any run of a component: the virtual clock, the seed, a wait answered from its mock, a delay that ends at once. A delay of a second or more suspends the run, and the runner launches it again with the clock moved on |

**Mocks are keyed by the compiler's step ids**, which are what such a run
reports: the name a call is bound to, its `:id`, or the compiler's number
for it (`Call:2`). A child workflow's step is under the id of the call that
runs the child, once for each such call (`first/page`), not under the
child's id. The AI agent is answered a turn at a time, under `<id>.turn`,
with what `ai-tools/chat-turn` gives (`{"action": "complete", "response":
..}` ends its loop); the tools it calls are steps of their own,
`<id>.tool.<name>`. A mock set saved under the ids of the way in use names
nothing here.

`runtara_dsl::lisp_steps::dry_run::dry_run_prepare_named` gives a caller the
effects under those ids (`StepNaming::Module`), from the compiler's own
(`runtara_lisp::node_ids::step_ids`), so a call held inside a value is named
too. The server names them by the switch (`config::dry_run_step_naming`),
in the handler that lists a dry run's effects and where it runs one: both
roles of a server are given the switch.

Tested: `a_dry_run_is_answered_by_mocks_under_the_compiler_s_step_ids` in
`lisp_component::` (a run answered with the plan's own mocks leaves nothing
unmocked; value, function and error mocks; a child's step, a mapping form's
items, a published workflow, a delay, a wait, an agent kept real),
`runtara-environment`'s `dry_run_test` under the switch (15 tests, on the
embedded runner), and `runtara-dsl`'s `dry_run` tests of the plan. Not run:
a dry run through a server's API.

Not done: the plan lists the AI agent as one effect, its turn; its tool
calls and memory calls are not listed, and no dry run of an AI agent has
been tried.

### State, and a workflow that is not durable

The runtime module is told of the header what the language does not read
(`lisp_component`'s `Header`, carried as `state`, `durable`):

| | How |
|---|---|
| A value written to the state | Checked against the field `:state` declares for it, by the code the way in use checks it with (`runtara_dsl::state::check_value_parts`): its type, its `enum`, its format. Kept in canonical form: a date-time in UTC with milliseconds. A value that does not fit, and a field that is not declared, fail the step with `STATE_INVALID_VALUE` |
| A child workflow's state | Its own, for each run of the child, checked against the child's `:state`, and not published. It is kept with the run (`lisp/state/<step>/<pass>/<n>`, one record a write, since a checkpoint is written once), so a relaunch has it |
| `:durable false` | A delay, a retry's among them, is waited out in the launch through the host (`runtara:api/time`'s `sleep`), which is what reports the run `waiting_in_process`; nothing of it is kept and the run does not suspend. The workflow's state is local and is not published |
| A wait's name | A wait written as one map is named by the map's `:name`, as the way in use reads it: it is the request's `step_name`, which is what a conversation says it waits for |

Tested: `a_state_value_is_checked_against_its_field_and_kept_in_canonical_form`,
`a_child_s_state_and_a_state_that_is_not_durable_are_local`,
`a_retry_s_delay_is_waited_out_in_the_launch_when_the_workflow_is_not_durable`
and `a_wait_says_what_it_waits_for`.

Not done: a workflow that is not durable still writes its steps'
checkpoints, and a pause or a cancel is not looked for while it waits in
the launch. The check costs the runtime module its size: with
`runtara-dsl` linked in it is about 2.3 MB, from 1.3 MB.

### What a run keeps of a step that is done

The host keeps each record of the plug's, and each of the runtime module's
own, under the plug's key followed by where the record is among the
workflow's steps: `e/3/0/1@m:1/2.0/e3.0.1` is the effect at site 3 inside
step 2 on pass 0, inside step 1. A step's outcome ends in `=`
(`g/1@m:1=`). The store reads that address as it reads the scope of a
canonical key (`runtara_core`'s `checkpoint_scope`): recording a step's
outcome drops, in the same write, everything recorded inside the step on
that pass, which no replay reads again. So a mapping form leaves one record
however many items it had, as a Split's result does the way in use, and a
run keeps a record for each step it has finished at the root.

Kept all the same, with no address: the record of each write of the
published state (`e/<site>/<path>` of a `set-state`) and of each wait
(`lisp/wait/..`). A retry from a step finds by them the write and the wait
to clear.

A retry from a step still names records by the plug's keys: the address is
no part of the pass (`RetryRecordTarget::pass_of`). What it clears of a
step that was done is the step's outcome and those kept records; the rest
went with the outcome.

Tested: `a_step_that_is_done_keeps_its_outcome_and_nothing_recorded_inside_it`,
`checkpoint_scope`'s test of the address, and the two retry tests. Not run
on Postgres, which drops by the same address through its `scope` column.

### What a component refuses

A workflow with any of these does not compile under the switch, and says
which:

| Kind | The message |
|---|---|
| A call no function of the runtime module answers | ``a workflow compiled to a component by the module lowering cannot yet use `<effect>` `` |
| A dry run that keeps a workflow published as an agent real | ``a dry run cannot keep `<agent>` real: it is a workflow published as an agent, which runs as a child run, and a dry run starts no run`` |

Through `compile_request` the first is an error of the kind `Unsupported`.

An agent that suspends without its metadata saying it does fails its step
with `AGENT_UNEXPECTED_SUSPEND`.

### What a component does not do yet

- **An agent that works without giving way is neither overlapped nor cut
  short.** A call lowered asynchronously runs the agent until it first
  waits for something (the host answering a request, a timer of the
  component model), and only then is the caller given its turn. An agent
  that never waits that way (a capability that computes, or one that blocks
  in a synchronous call of its own, as the test agent's `delay-in-ms` does)
  runs to its end inside the call that starts it: the calls started after
  it begin when it has answered, and it is found late only then. Composing
  the agent in several copies, as the way in use does for parallel bodies,
  does not change this: the copy is another instance, and the caller is
  blocked all the same. So no copies are composed.
- **The engine's own effects are not started ahead.** A delay, a wait, a
  log line and the rest are answered at once or suspend the run; only an
  agent's call overlaps another.
- **A pause or a cancel is seen only where the run writes a checkpoint**,
  not while a call is being answered or a short delay waited out. The way in
  use looks every second while it waits.
- **An agent that traps ends the run.** It shares the run's store. The bare
  module's host calls an agent in a store of its own and gives the workflow
  an error.
- **A workflow published as an agent is not composed.** It runs as a child
  run: see "A workflow published as an agent" for what that changes.
- **A workflow's declared variables are not compiled in.** `(:variables ctx)`
  reads what the run's input has. The environment adds the declared
  defaults to a run's stored input from the image's metadata, so a real run
  has them; a host that passes an input without them does not.
- **A service of the run's that fails** (a checkpoint, an event, the clock)
  stops the workflow's effects and ends the run with `HOST_ERROR`; the
  outcome that was being recorded is not kept.

### Turning it on

Set `RUNTARA_LISP_LOWERING=module` in the environment of the process that
compiles: the server (its engine role), the CLI, a test. Nothing else is
configured. It is off by default, and anything but `module` is the way in
use. With it set:

| What | How it follows the switch |
|---|---|
| A compile in the server's process | `compile_executor::compile_lisp` calls `compile_request::compile_lisp_workflow_direct`, which reads the switch and makes the component-route artifact in the build directory the way in use has (`<workflow>-v<n>-direct`) |
| The compile sandbox, the placed compiler | They have no environment. The request carries the lowering (`CompileRequest::lisp_lowering`, absent for the way in use, so a request for that is what it was), set where the request is made (`request_lisp`), and `compile` and `compile_verified` compile under it |
| The runtime module | `runtara_lisp_component.wasm` is staged in the components directory by `scripts/build-agent-components.sh` (`scripts/stage-agent-components.py`), beside the stdlib and the agents. A request lists that directory's files by SHA-256, and the compiler fetches the runtime module by its digest when it first reads it, as it fetches an agent. No stdlib is fetched |
| What identifies an image | `direct_lowering_tag()` ends `,lisp-lowering=module-v8` under the switch, and is what it was without it (`v2` since an image keeps its module's steps, `v3` since a module carries `track_events`, `v4` since a step says which step it is inside and an image keeps the module's effect sites, `v5` since an agent's calls overlap and are cut short, `v6` since an agent that suspends is called in an operation, `v7` since a workflow published as an agent is called as a child run and published as its run's artifact, `v8` since state is checked, a workflow that is not durable waits in its launch and a step's inside is dropped with its outcome: one made before is rebuilt, and an agent staged before is published again when the server starts). The server keeps the tag on an image (`loweringMode`) and compares it before it serves one: turning the switch on rebuilds every workflow on its next use, turning it off finds the images the way in use had |
| The artifact's metadata | `artifact-metadata.json` as above, which the server stores on the image (`directArtifact`): the agents composed, against which a tenant's allowed agents are checked, the trusted pins, the memory floor. `child_dependencies` names each child compiled in, so the server records it and a changed child rebuilds its parent |
| Checkpoint scopes | The host reads from an artifact which steps share a child's checkpoints (`runtara_component_host::workflow_manifest::shared_child_steps`). This artifact has no manifest: its logic carries the compiler's description, which the host takes to mean none are shared. Its checkpoints are keyed by where a call is in the program, and are never collapsed |
| The precompile worker, the embedded runner, `runtara-run` | Unchanged: the artifact is a workflow component. No stdlib is linked into its run |

A compiler elsewhere must be of this build. One built before the request
had a lowering ignores it and compiles the way in use, and the server would
keep that artifact under the module lowering's tag: nothing checks which
way a compiler elsewhere went. Rebuild `runtara-compile-sandboxed` and the
compile guest with the server.

Nothing stays the way in use under the switch: a workflow published as an
agent and a dry-run build are compiled this way too.

### How a run's steps are named

A run compiled this way reports its steps by the ids the Runtara Lisp
compiler gives them (`runtara_lisp::node_ids`), and the server's views of
such a run name them the same. They are not the ids of the way in use:

| Source | The way in use | Compiled to a module |
|---|---|---|
| `(if c (wf/log :info "a") (wf/log :info "b"))` | `cond_2`, `log_3`, `log_4` | `Call:2`, `Call:3`; a conditional, a `try` and a `fail` are no steps |
| `(wf/set-state {:x 1})` after them | `set_state_5` | `Call:4` |
| A loop with a `:name` and no `:id` | an id counted with the others | `While:2` |
| `(wf/wait-for-signal {:id "approval" ..})` bound to `answer` | `approval` | `answer`: `:id` is an option of the call, not a key of the map |
| A child workflow's step `page`, in the call `first` | not listed | `first/page` |
| The AI agent `assistant` | `assistant`, `assistant_tool_<name>_<n>` | `assistant`, `assistant.turn`, `assistant.tool.<name>`, `assistant.memory_load` .. |

Nothing mirrors the compiler. The compiler's description names every step
of the module, in order, with its kind, its name and the steps whose passes
it is inside (`path`), and that is what each reader takes its steps from:

| What | How |
|---|---|
| Which lowering compiled an artifact | Read from the artifact. When the engine registers an image it looks for the compiler's description in the artifact's bytes (`runtara_component_host::workflow_manifest::lisp_description`) and keeps the steps with the image, under `workflow.lispModule` (`api/services/lisp_module_steps.rs`). An image with that record was compiled to a module; one without it was compiled the way in use. It is per image, so a version compiled once each way has two, and each run is read by its own. Neither the switch nor the tag the image was asked for (`loweringMode`) is read for this: a compiler elsewhere that ignored the request leaves no description, and its artifact is read as what it is |
| A run's steps (`api/handlers/step_summaries.rs`) | Asks the engine for the steps of the run's image (`Engine::lisp_module_steps`), and lists those where it would list the mirror's: every step, in the module's order, `not_run` for one the run did not reach. A loop is `While`, a mapping form `Split`, a child workflow `EmbedWorkflow`, as the views know them |
| A step in a loop | A step is reported once a pass, in the pass's scope: `scope_id` is `sc_<step>_<index>` for each entry of the step's path, outermost first, where `<step>` is the loop, the mapping form or the step around parallel bodies that counts the entry (`run` for futures at the root), and `parent_scope_id` is the scope around it. The store pairs a start with its end by step and scope, and the server matches a scope to a step's loops, as for the way in use; a step's passes are counted in `iterationStats` |
| The failed step (`workers/execution_engine.rs`) | Found over the module's steps. A step that fails ends with its error, and so do the loop and the mapping form it is in; the failed step is the innermost |
| The canvas (`runtara_dsl::lisp_steps::flow_projection`) | `FlowProjectionOptions::step_naming` (`stepNaming` in the browser's options) is `manifest` by default and `module` for such a run. Under `module` a node's `runtimeStepId` is the node's own id for a call, a mapping form and a loop, and absent for a conditional, a `try`, a `fail` and the output: the compiler names a step as the canvas names its node, so nothing is mirrored. `source_map::step_source_map_named` and `step_notes_named` follow it, and the MCP tools that show where a run's step is in the source ask the engine which naming the run has |
| A retry from a step | The run's records are cleared by the keys its plug wrote, named from the image's record of the module's steps and effect sites, and the run is launched again. See "A retry from a step" |
| A dry run | Built this way under the switch, and its mocks are keyed by these ids (`dry_run_prepare_named` with `StepNaming::Module`). See "A dry run" |

Tested: `lisp_component::tests` in `runtara-workflows` (the canvas against
the lowering, over the control-flow patterns, loops, waits, futures, a child
workflow and this repository's example workflows), four tests of
`lisp_component::` in `direct_wasm_execute` (a real run's step events
against the steps its artifact names, their scopes, a failed step, a child's
steps and the AI agent's), and the server's tests of its views over the
steps of the same workflow (`lisp_module_steps`, `step_summaries`,
`execution_engine`).

### A retry from a step

A run compiled the way in use is retried by clearing what it recorded of a
step and of what follows, under canonical keys (`runtara:v2:..`, matched in
`runtara_core`'s `checkpoint_scope`). A module's plug records under keys of
its own, and a retry of such a run clears those:

| Record | Key | Cleared by |
|---|---|---|
| A step's outcome | `g/<step>/<path>`, the step's place among the module's steps | Prefix `g/<step>` |
| An effect's outcome | `e/<site>/<path>` | Prefix `e/<site>` |
| When a delay is due, when a wait ends, when a suspended call's time is up | `lisp/delay/<site>/<path>`, `lisp/wait/<site>/<path>`, `lisp/deadline/<site>/<path>` | Prefix |
| A state write | The state service's, under the hash of `runtara:v2:["state","",[],[<path>],[[],"<step>"]]` | For each `e/<site>/<path>` cleared of a `set-state` site, the write of that pass |
| A wait's request | `runtara:v2:["wait","",[],[<path>],[[],"<step>","<run>"]]` | For each `lisp/wait/<site>/<path>` cleared, the request and its signal |
| A wait for other runs | The hash of `runtara:v2:["wait-instances","",[],[<path>],[[],"<step>"]]` | The same |
| Step events, and the attempts kept of them | By step and scope | As for the way in use: the scopes are the same shape |

**What is cleared** is the rule of the way in use, which clears the whole
root step a step is in and every root step after it: here the outermost step
around the one asked for (a loop or a mapping form with every pass, a child
workflow with every step of its own), and every step after it in the
program. The plug replays a run from its start and takes each recorded
outcome where there is one, and a step's recorded outcome stands for those
of the steps inside it, so what is cleared is exactly what runs again. The
compiler's description says which step a step is directly inside (`parent`)
and lists the steps in the program's order, a step before those inside it.

**How it is named.** When an image is registered the engine keeps, with the
module's steps, each step's `parent` and the module's effect sites
(`workflow.lispModule.sites`). A retry reads them
(`lisp_module_steps::ModuleRecord::retry`,
`runtara_component_host::lisp_module::retried_records`) and hands the store
a list of record targets beside the step targets it always had
(`runtara_core::persistence::RetryRecordTarget` in the plan of
`prepare_retry_from_step`): a checkpoint prefix, and the keys of what the
same pass recorded elsewhere with `{path}` for the pass. The store finds the
passes from the checkpoints it deletes, in the same transaction, in Postgres
and in memory alike. No table or column changed.

What it does not do:

- **An image recorded before its sites were kept** (`lisp-lowering` before
  `module-v4`) cannot name the records, and a retry of its run is refused
  with `invalid_step` (422) as before.
- **An effect site in no step** is not cleared, unless the retry is from the
  first step, which clears every checkpoint: nothing says where in the
  program such a site is. Every call Runtara's forms and a workflow's own
  calls make is in a step.
- **Two steps with one id** (a form that uses a function's body twice) are
  told apart by their place for the checkpoints, and not for the events.

Tested: `runtara-core`'s conformance case `retry_records` on the in-memory
store and on Postgres (`runtara-store-postgres --features
db-integration-tests --test conformance`), the server's naming of the
records over a module with a loop, a child and both waits
(`lisp_module_steps::tests`), and two tests of `lisp_component::` in
`direct_wasm_execute`: a real run that failed in a mapping form is cleared
by those targets and launched again, makes the calls of the mapping form and
of the step after it again and not the one before, and writes its state
again; and the ids of a pass's waits are the ids the run gave them. Not
run: a retry through a server's API over a real database.

### What a run's views still lack


- **A step's inputs.** The plug is told a group began before the call in
  it is made, so a start event has no inputs. A step's duration is there:
  the store takes it from the times of its two events.
- **A step's connection.** `:connection` is an option of the call, which
  the description does not carry: a step is listed with no connection.
- **A call inside a literal** (`{:id (wf/random-uuid)}`) is a step with no
  node on the canvas: the construct ids do not reach inside a literal. The
  run lists it; the canvas does not draw it.
- **The console.** It has to learn that a run was compiled this way to ask
  the canvas for `stepNaming: module`, and no field of the API says so yet.
  Adding one changes the API's shape, and is not decided.
- **Scope events.** `scope_enter` and `scope_exit` are not emitted; a
  scope's id carries what they would say.
- **A step's kind in its events** is the compiler's (`Loop`, `Each`,
  `workflow.<id>/run`). The run's steps view names it as the views know it;
  the raw step events do not.

### What was run under both lowerings

Each suite below runs with `RUNTARA_LISP_LOWERING` unset and set to
`module`, and passes both ways (2026-12-02, on a developer's machine).

| Suite | Tests | What it shows under the switch |
|---|---|---|
| `runtara-workflows --test direct_wasm_execute` | 75, 1 ignored | The emitter's four Lisp tests run compiled to a module; `lisp_component::` and `lisp_module::` set their own lowering |
| `runtara-workflows --lib` | 567 | A compile request, with no filesystem, makes the artifact, a dry-run build among them; the canvas names a module's steps as the lowering does |
| `runtara-lisp-cli` (`differential_wasm`) | 5 | The REPL and a compiled workflow agree. Both are compiled this way under the switch, so it compares the route with itself |
| `runtara-runner-executor --test executor_runner` | 12 | A workflow compiled this way runs in a real `runtara-run` placed on an executor |
| `runtara-environment --test dry_run_test` | 15 | A workflow compiled this way runs on the embedded runner, and so does a dry-run build of one, answered by its mocks |
| `runtara-server --lib` | 1290 | Nothing there compiles Lisp through the switch but the tag; its views of a run compiled to a module are tested over a module's steps, whatever the switch says |
| `runtara-server --lib --features compiler-sandbox-tests` | 5 | The compiler as a WASI command in the sandbox makes the bytes a compile in this process makes, and fails as it does |

Each was run again after the views of a run took their steps from its
image. `dry_run_test` needs no database.

After a published workflow became a child run and a dry run was built this
way, these were run again: `direct_wasm_execute` both ways, `dry_run_test`
both ways, and `runtara-workflows --lib` and `runtara-server --lib` with the
switch unset. The other suites of the table were not.

Where a test reads what only one lowering has, it says so and reads the
other's: the checkpoint keys of recorded values (`runtara:v2:["journal"..`
against the plug's `e/<site>`), the manifest's tables, the linked stdlib's
digest in an artifact.

What differed, beside step ids:

- **A wait whose time is almost up.** The way in use waits out a timeout of
  a millisecond inside the launch. Here the run suspends on the wait when
  its time has not passed as it is asked, and goes on when it is launched
  again: the same result, a launch later.
- **`:on-timeout` as a key of the wait's map, or as a value.** It was
  ignored, and the run failed with `WAIT_TIMEOUT`. Fixed: the form reads it
  as the way in use does.
- **Checkpoints.** Other keys, two a step, and a value is kept as the plug
  writes it.
- **A dry run**: its mocks are keyed by other ids, as above.
- **A workflow published as an agent**: always a child run, as above.

Not run, for want of a database or a server: the server's integration
tests (`crates/runtara-server/tests`), `runtara-environment`'s tests of the
embedded runner's `run()` over Postgres (which run no Lisp workflow), the
placed compiler against a real executor, and any run through the server's
API. No workflow compiled this way has been run by a server.

### The stages

1. Done: no agent call.
2. Done: agent calls, one after another.
3. Done: suspension. A delay, the waits, a pause, as the outcome a
   component reports.
4. Done: parallel bodies, first run in order (4a), then with their calls
   overlapping (4b). See "Calls that overlap, and a call cut short".
5. Done: the switch reaches where Runtara compiles. See "Turning it on".

## What does not work yet

- **No production run goes this way**, and no server has run one. See "As
  a component" for how far the route has got, and "How a run's steps are
  named" for what a server's views of such a run still lack.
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
  version is not chosen. As a bare module it shares the parent's state; as a
  component its state is its own.
- **An agent that suspends** fails its step as a bare module. As a
  component it works: see "An agent that suspends".
- **Of Runtara's header settings, `:durable` and `:state` are read** as a
  component (see "State, and a workflow that is not durable"). The
  rate-limit budget, the label settings and the time limits are not.
- **A workflow that is not durable still records its steps**: only its
  delays and its state differ.
- **Step events lack a step's inputs.** Its duration is taken from the
  times of its two events.
- **A retry's attempts are not audited** (`record-retry-attempt`), and the
  rate-limit wait budget is not kept.
- **The dependency on the compiler is a path** to a sibling checkout
  (`../runtara-compiler`), so CI cannot build this branch. It becomes a git
  dependency pinned by revision once that repository is pushed.
