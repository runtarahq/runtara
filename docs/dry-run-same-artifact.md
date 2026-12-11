# A dry run of the artifact that runs

Status: accepted. Implemented in the pull request that follows this one.

## Goal

A dry run runs **the same `.wasm` a real run runs**, on any runner, and the
server answers its side effects from mocks. There is no dry-run build, no
dry-run import in any guest host, and nothing dry-run-specific in the
executor protocol.

## Why

- **A dry run should test what will run.** Today it runs a sibling build:
  every agent not kept real is composed as a mock agent, step events are
  forced on, and parallel calls are made in order (`lisp_component.rs`
  :205-223, `lisp_declarations.rs` :145-180). A dry run that passes
  therefore says little about the published artifact.
- **Every runner has to carry dry-run code.** The dry-run build imports
  `runtara:dry-run/mocks`, which only `runtara-run` and
  `runtara-component-host` link (`runtara-run/src/dry_run.rs`,
  `component-host/src/dry_run/mod.rs` `add_mocks_to_linker`). A runner on
  another guest host, such as runtarahq/runtara-runner-kvm on Fenders'
  `runtime.elf`, cannot start a dry run at all.
- **Each dry run compiles.** `dry_run_placed.rs` compiles a `__dry_run__`
  build every time (:212-272). The published artifact is not reused.

## What the guest already does for us

All of this is current behaviour, cited at commit 4edcabb9.

- **Every effect leaves through the workflow API.** Agents are composed
  into the guest and run there; what crosses is their I/O, as `/v1` calls
  over `wasi:http` to the API origin (`runtara-workflow-api/src/server.rs`
  :777-900):
  - HTTP is `POST /v1/http`;
  - connections are `/v1/connections/...`;
  - SQL and control have their own `/v1` calls;
  - child runs are `/v1/tasks`.
  
  A guest has no sockets and no files: `runtara-run`'s `guest.rs`
  :389-394, and the component host's equivalent.
- **The clock is the server's.** `wf/now` is `GET /v1/time`, and sleeps
  are `GET /v1/time/sleep`. `DryRunHost` answers both from a virtual clock
  (`dry_run/mod.rs` :882-893). Long delays suspend, and the runner advances
  the clock round by round (`DryRunRounds`, `runner/traits.rs` :554-617).
  This all works on the published artifact unchanged.
- **Signals, actions and instance waits are the server's.** They are
  `/v1/inputs`, `/v1/waits`, `/v1/signals`, and `DryRunHost` already
  answers them from the mock table (:641-837, :898-1098).
- **The guest asks the server about its run.** It reads `GET /v1/run` and
  `/v1/run/input` at start.

What does **not** reach the server today is the **agent call itself**.
`runtara_effect.agent` and `agent!start` in `runtara-lisp-component` call
the composed agent directly (`lib.rs` :20-36, :2143-2207). Mocks are
agent-level answers: an agent's output for a step. So that is the one
place to change.

## The design

### 1. The run says it is a dry run

`GET /v1/run` gains `dry_run: bool` (absent means false). `DryRunHost`
answers true; every other `RuntimeHost` answers false. It is the server's
answer to the guest's own call, so it reaches the guest through every
runner without any runner knowing.

### 2. In a dry run, the runtime asks the server for each agent call

The runtime module (`runtara-lisp-component`) reads the flag once, at the
start of the run.

**Normal run:** nothing changes. Agents are called directly, with no extra
round trip.

**Dry run:** before each agent call, whether `runtara_effect.agent`,
`agent!start`, or a published workflow's `CHILD_RUN_CALL`, the runtime
sends:

```text
POST /v1/dry-run/answer
{ "key": "<effect key>", "iteration": [..], "agent": "..", "capability": "..", "input": {..} }
```

The `key` is the step's effect key, as `dry_run_prepare` names it
(`runtara-dsl/src/lisp_steps/dry_run.rs`), including the embedded-child
prefix. The runtime knows its own step id, scope and loop indices; it
already reports them in `step_debug_*` events. So the server no longer
infers the key from "the step that started last".

The server answers one of:
- `{"output": ..}`: the mock's answer. The runtime returns it as the
  agent's result.
- `{"error": {..}}`: the agent's `ErrorInfo`, as `mock_error` makes it
  today.
- `{"real": true}`: call the composed agent for real. This is today's
  `unmocked: real`, for agents with no side effects. With the published
  artifact every agent is already composed, so nothing is recompiled to
  keep one real.

`DryRunHost::answer` keeps its matching (fixed-value and error mocks),
schema checks, synthesis and trace. It reads the key from the request
instead of from observed step events.

### 3. Parallel calls stay parallel

The request names its own key, so answers no longer depend on call order.
`agent!start` stays available in dry runs. Dropped: the "no `start` in a
dry run" rule (`lisp_declarations.rs` :145-149, `direct_wasm/compile.rs`
:223-224).

As built, a started call asks for its answer when it starts, through the
module's synchronous `runtara:api` import, and a mock's answer is then
ready at once. A call the host answers `real` is started as in a real run,
and real calls overlap as they do there. The answers of mocked calls
arrive in the order the calls start; that order no longer decides which
mock answers which call.

### 4. Step events, always

Every run reports its steps (`step_debug_start`/`step_debug_end`), and there
is no switch.

Today step events are on in a published artifact only when its version has
`track_events` on (`compilation.rs` :617-633, toggled by
`toggle_track_events`, `workflows.rs` :1155), and a dry-run build forces
them on (`lisp_component.rs` :221-223). A dry run needs them: the trace's
journal and the failing step come from them (`dry_run_placed.rs`
:409-421, `dry_run/mod.rs` :523-549). A normal run's step summaries need
them too.

So the runtime module reports every step, always. What goes:
- the module's `trackEvents` (`lisp_component.rs` :95-105) and the
  compile input's `track_events`;
- the version's `track_events` column;
- `toggle_track_events` and its API;
- `TestElsewhere.track_events`.

The dry run then needs no flag for events at all.

**Cost:** every step of every run makes two `POST /v1/events` calls, where
today only versions with tracking on did. Batching them per step boundary,
or per checkpoint, is a later optimisation if it shows; it doesn't change
the design.

### 5. Clock real or virtual, randomness real

- **The clock** stays the server's virtual clock, unchanged. It already
  goes through `/v1/time`.
- **Randomness** is real. `wf/rand`, `rand-int` and `random-uuid` draw
  from `wasi:random`, as in a real run. The `seed` request field and
  `SeededRandom` go: a dry run promises the real artifact's behaviour, not
  reproducible randomness. A workflow that needs a fixed value in a test
  takes it as an input, or gets it from an agent that can be mocked.

### 6. Which artifact a dry run runs

- **A stored version:** its published artifact, from the compile cache.
  No compile.
- **Inline source** (not yet saved): compiled as a normal build, exactly
  as saving would compile it, and cached by digest. Saving it later reuses
  that artifact.

## What goes away

- **WIT and protocol:**
  - `runtara-wit/wit/dry-run/`;
  - `runtara-wit::dry_run` (the mocks interface and the mock agent's
    placeholders);
  - `RunSpec.dry_run` and `struct DryRun` in `runtara-executor-protocol`,
    and their pass-through in `runtara-executor/src/launcher.rs` :172-174.
    The run protocol number stays: a runner built before this change is
    sent no `dry_run`, and runs a dry run as any run. Only a dry run sent
    by a server built before this change is refused by a newer runner, and
    an older server's dry-run build would not link there anyway.
- **The mock agent:** the crate `runtara-dry-run-mock`, and its build step
  in `scripts/build-agent-components.sh`.
- **The compile side:**
  - `DryRunCompile`, `DRY_RUN_MOCK_WASM`;
  - `LispCompilationInput.dry_run`, `CompileRequest.dry_run`;
  - the `mocked` composition in `workflow_wac` and `LispComponentInput`;
  - the `dry_run` parameter of `compile_lisp_component_module` and
    `component_effect_declarations`.
- **The guest hosts:**
  - all of `runtara-run/src/dry_run.rs`, and the `linker(.., dry_run)`
    parameter and seeding in `guest.rs`;
  - in `runtara-component-host`: `prepare_dry_run_from_bytes`, the seeded
    random block, `add_mocks_to_linker`, `SeededRandom`, `round_seed`.
- **The runners:** the seed in `place_dry_run`
  (`runner/provider.rs` :1148).

## What stays, or changes in place

- **`DryRunHost`** stays, server-side, as the dry run's `RuntimeHost`:
  - the mock table, `fn` mocks, schema checks, synthesis and the trace;
  - the virtual clock and its rounds;
  - signals and instance waits;
  - memory-only checkpoints and state.
  
  The one change: `answer()` takes the key from the request.
- **`/v1/dry-run/answer`** stays, called by the runtime module instead of
  the mock agent. Its request gains `key` and `iteration`.
- **The rest stays:** `dry_run_prepare`, the REST and MCP request and
  response shapes (minus `seed`), `DryRunRounds`, and `TestElsewhere`
  without a seed.
- **`runtara-lisp-component`** gains the dry-run branch, in
  `runtara_effect.agent`, `agent!start` and the child-run call, and
  reports every step.

## Runners

Nothing in a runner is dry-run-specific any more:
- **Process and OCI runners** (`runtara-run`): lose their dry-run code.
- **KVM runner:** runs dry runs. It relays every `/v1` call already, and
  `/v1/dry-run/answer` is one more. Its "a dry run is not run in a VM"
  refusal goes.

## Order of work

1. `GET /v1/run` reports `dry_run`. `DryRunHost::answer` accepts the key
   from the request, and falls back to the observed step while old
   artifacts are still dry-run.
2. In `runtara-lisp-component`, add the dry-run branch for agent calls,
   started calls and child-run calls. Report every step, and remove
   `track_events` everywhere (the module, the compile input, the version's
   column and its toggle API).
3. In `dry_run_placed`, run the published artifact, or a normal compile of
   inline source, with `DryRunHost`. Drop the dry-run compile.
4. Remove the dry-run build and the hosts' mocks import, `RunSpec.dry_run`
   and the seed.
5. In runtara-runner-kvm, drop the refusal.

Each step keeps every test green. runtara's dry-run tests
(`runtara-environment/tests/dry_run_test.rs`, the lisp component's dry-run
tests) carry over, on the published artifact, with parallel calls now
started together.

## Open questions

- **Key compatibility:** `dry_run_prepare` keys a child's steps as
  `<calling-step>-<child-step>` (`inner_step_id`), while `DryRunHost`
  prefixes `<child>/` on an observed `EmbedWorkflow` start. This may not
  agree today; it has not been run to confirm. The runtime sends the key,
  so one scheme has to be picked, and that should be `dry_run_prepare`'s.
- **Agents with side effects but no mock**, under `unmocked: real`: today
  they are refused at compile (`dry_run_placed.rs` :106-133). The server
  can refuse at the call instead (`{"error": ..}`). Whether to refuse
  before the run starts, from the plan, is a product choice.
- **Cost in a normal run:** one boolean read at start, and agent calls
  make no extra round trip. Step events are now always reported: see 4.
