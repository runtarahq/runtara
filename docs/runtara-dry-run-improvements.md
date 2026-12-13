# Brief: dry-run improvements (runtara)

Written 2026-12-12. Status: proposal.

## Decision

Keep the current design (runtara#521): **a dry run runs the published artifact,
and the runtime module intercepts each agent call.** The interception is one
deliberate branch, on agent calls only. Any other dry-run branch in the guest
goes.

We considered answering mocks as checkpoint records instead, with no branch at
all, and rejected it:
- it loses the evaluated input of each mocked call, so you can't see what
  Shopify would receive before you write its mocked answer;
- a call with no mock would run for real and would have to be stopped at the
  HTTP layer.

A replayed checkpoint skips the agent's timeouts, operations and suspension
exactly as an intercepted call does, so checkpoints gain nothing there.

## Where we are

- **The artifact is the same.** A dry run compiles as a save does. Measured on
  the build host, the two `.wasm` files are byte-identical (same SHA-256). Only
  the metadata next to the module differs: the workflow id `__dry_run__`,
  version 1 and the source checksum.
- **Interception (kept).** The runtime module, `runtara-lisp-component`, reads
  `dryRun` from `GET /v1/run` into `DRY_RUN`. `start_agent` and `child_run` call
  `dry_run_answer`, which sends `POST /v1/dry-run/answer` with `agentId`,
  `capabilityId`, the evaluated `input` and the step. The server answers with
  the mock's output (or a synthesized one under `unmocked: synthesize`), the
  agent's error, or `real` (under `unmocked: real`). Otherwise it refuses a
  call with no mock, and the run ends there.
- **Two further branches (to remove)**, both on `DRY_RUN`:
  1. `event_time`: stamps each event with the server's virtual clock.
  2. `event`: sends each event at once instead of in batches.

## Changes

### PR 1: one dry-run branch in the guest

Remove the two event branches. Only the agent-call interception remains.

**Prerequisite:** the dry-run host follows the current step from step events
as they arrive (`DryRunHost::observe` sets `state.current` and appends `Delay`
and `Journal` entries to `state.trace`). `register_input` already carries
`step_id` in its descriptor, but reads `state.current` for loop `iteration`,
while `instance_wait` (`waits::register`) has no step id and reads both key and
`iteration` from `state.current`. With batched events, a wait registration can
arrive before its step's start event, and `Journal` / 0 ms `Delay` events can
arrive after a later `dry_run_answer` (scrambling trace order, since `wait_for`
skips `flush_events` when all calls were mocked). Fix this in one of two ways:
- **(a) Send pending events first (recommended):** before `inputs::register`
  and before `waits::register`, the guest sends its pending events (applies to
  every run, not only dry runs: each is the start of a wait, and the guest
  already sends events before sleeps and before waiting on real agent calls),
  and inside `dry_run_answer` (already the one permitted `DRY_RUN` branch) so
  prior `Journal` / 0 ms `Delay` trace entries arrive before the agent call.
- **(b) The requests name their step,** as `dry_run_answer` does (and
  `DryRunHost` does not depend on event arrival order for trace ordering). This
  changes the `runtara:api` calls and is larger.

**Event times:** without the virtual-clock stamp, event times come from the
launch's clock (`CLOCK_BASE`) plus the guest's monotonic clock. Each round of a
dry run relaunches and reads the virtual clock again; within a single launch,
clear `CLOCK_BASE` after `time::sleep` so in-launch delays (`!durable` or
`< 1000 ms`, where `DryRunHost::virtual_sleep` jumps the virtual clock without
advancing `monotonic_clock`) do not leave `event_time()` behind `wf/now`.
(`DryRunTraceEntry` itself has no timestamp field; timestamps appear only on
raw step and log events.)

**Epoch:** the runtime module changes, so bump `direct_lowering_tag()` from
`module-v10` to `module-v11`. If PR 2 lands at the same time, one bump covers
both.

**Tests:**
- every existing dry-run suite passes unchanged: `runtara-component-host`
  `dry_run` unit tests, `runtara-dsl` `dry_run` unit tests,
  `runtara-environment` `dry_run_test`, the `runtara-workflows` dry-run tests,
  and `runtara-runner-executor` `executor_runner`;
- add a dry run whose signal, action and instance wait sit inside loops and
  embedded children, plus a `Journal` / 0 ms `Delay` before an agent call,
  verifying keys, iterations and trace order with batched events;
- add a test that `DRY_RUN` is read only by `dry_run_answer`.

### PR 2: pick up runtara-compiler main

runtara pins runtara-compiler at `426fd35`. The new compiler main (`95c3aa1`,
#5 and #6) brings:
- **Stable step ids:** pure edits no longer rename steps (`call-1` no longer
  becomes `call-2`), so saved mocks, which are keyed by step, stop drifting.
  Existing mocks keyed by old synthetic ids change once.
- **Stable effect keys:** sites are numbered within their step (`_e0`), and
  keys no longer carry the branch of a parallel block.
- **Provenance in the tables:** each step and site records its effect.
- **Versioned durable records,** checked against their effect.
- **`Abort`:** a refusal `try` can't catch (run status 3).

Follow #5's migration guide, which is in git history as
`docs/upgrade-readiness-plan.md` at runtara-compiler `62b1583`, §4.2 (note that
§4.2 predates #505, which removed `runtara-lisp-module`, and #532, which
removed `ai_agent.rs`; `lisp_forms.rs` has no `Step` struct literals):
- bump all 8 compiler git dependencies;
- implement `keys::Tables::site` (`ordinal`) in `runtara-lisp-component` and
  `runtara-component-host/src/lisp_module.rs`;
- handle `Skipped` and `Abort` in `impl Hook for Steps`
  (`runtara-lisp-component`), and status 3 as a permanent, non-retryable
  failure (forcing `category: "permanent"` and `retryable: false`, since
  durable aborts omit `category`);
- parse `ordinal`, `effect`, `resultUsed` and `caught` in
  `runtara-component-host/src/lisp_module.rs` and persist them in
  `runtara-server/src/api/services/lisp_module_steps.rs` (reading
  `step.effect` directly instead of deriving it from `sites`);
- update the tests and snapshots that pin synthetic step ids and `_e<N>` keys
  (with a follow-up in `runtara-frontend` for console snapshots once
  `runtara-validation-wasm` is updated);
- rebuild the runtime modules (`runtara_rt_plain.wasm`,
  `runtara_lisp_component.wasm`) and `runtara-validation-wasm`;
- bump the epoch (`module-v11`, or `module-v12` after PR 1). The guide's
  "v9" predates #521 and #530.

**Required: a refusal `try` can't catch.** A refused call (no mock) — and any
malformed or unknown answer from `/v1/dry-run/answer` — must end the run with
`Abort` so that a `try` in the workflow can't swallow it or run its `catch`
body. Today, a refused call latches `FAULT` and returns `Stop::Error`, which
`try` catches (executing its `catch` body before `execute_workflow` /
`DryRunRounds::after` override the outcome), while malformed/unknown answers do
not even latch `FAULT` and are completely swallowed by `try`. Because
`rt_effect_settle` only accepts effect statuses `0`/`1`/`2`, latch `FAULT` on
every refusal and malformed/unknown answer and return `Abort` from
`impl Hook for Steps` (`After::Abort` / `Before::Abort` / `GroupEnter::Abort`).
For a dry run a swallowed refusal is a cosmetic bug; for the upgrade check
(below) it would be a false "pass".

### Small items

- Fix stale dry-run comments left behind by #521 (seed removed; randomness in a
  dry run is real) and #543 (function mocks removed):
  - the MCP `dry_run` tool text (`mcp/server.rs`): "random draws seeded by
    `seed` (reproducible)", plus `dry_run_prepare`'s `<child-id>/<id>`
    (module lowering keys embedded children as `<embed>-<id>`);
  - the doc comment on `place_dry_run` in
    `runtara-environment/src/runner/provider.rs` (~L1212), which still mentions
    `runtara:dry-run/mocks` and a seed;
  - the `mocked` doc comments in `runtara-component-host/src/dry_run/mod.rs`
    and `runtara-server/src/api/dto/dry_run.rs` that still list `fn`.
- **Required:** when the request names a saved version (and no inline `source`
  was given), dry-run its stored artifact instead of compiling again. That
  saves one compile per dry run (the bytes are already the same), and the
  upgrade check always runs the stored artifact of its target version. Keep
  inline `source` distinct from saved `workflowId`/`version` across
  `dry_run_handler` → `Engine::dry_run`, and on the engine side verify
  `workflow_approvals` (`Verdict::Run`), current `direct_lowering_tag()`, and
  `ArtifactStore` presence (never trusting server-DB `registered_image_id`
  alone), falling back to compiling when no fresh approved image exists yet.

## For the upgrade check

The upgrade check for sleeping runs (`workflow-run-upgrades.md`, next to this
brief) is a future user of this interception: it runs a target version's
stored artifact against a read-only copy of a run's records, and each call
with no record reaches `dry_run_answer`. Build these in now so it needs no
rework later:

- **The answer can grow.** `runtara_workflow_api::dry_run::Answer` is already
  an externally-tagged enum (`{"output": …}`, `{"error": …}`, `{"real": true}`);
  keep that wire format so it can additively take `reattach` (a child run that
  already exists and is still running) and, if needed for inline tentative
  skips without seeded `encode_skipped` records, `skipped` (a seeded skipped
  record is already handled by `runtara-plug-durable` before `dry_run_answer`
  is reached). The guest treats any answer it doesn't know as an uncatchable
  hard failure (`FAULT` + `Abort`), never as `real` or a catchable error.
- **Keep the request's payload whole:** the step, `agentId`, `capabilityId`
  and the evaluated input. The check reports exactly these for a new step;
  don't simplify them away.
- **The refusal `try` can't catch** and **the stored artifact** (above) are
  required, not optional.

Before starting: base the work on current `origin/main` (the references here,
`DRY_RUN` and `provider.rs` ~L1212, match it), and read
`workflow-run-upgrades.md` for context. It is not in scope here.

## Not changing

- The interception and its endpoint: `/v1/dry-run/answer`, `dryRun` in
  `GET /v1/run`, and the trace with each mocked call's evaluated input and
  schema checks.
- Mocks are fixed values (`{"error": …}` for an error), as since #543.
- Signals, actions, instance waits and the virtual clock are answered by the
  dry-run host through `/v1`. There is no guest branch for them.
