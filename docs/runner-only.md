# Runtara runs workflows only on runners

Status: steps 1-6 done (step 5 as 5a-5c: the server requires runners; the
embedded runner went; runtara-component-host keeps only the server's side of
the workflow API. Step 4: the console evaluates expressions in the browser,
and the server's endpoint and dry-run function mocks went). Step 7 is
Runtara Cloud's. Written against
`main` at e812e6e4a; "Where it stands" describes that state.

## Goal

`runtara-server` runs no WebAssembly in its own process: no workflow,
compile, validation, agent test or expression. Every guest runs on a runner,
over runtara's executor protocol, and pure expressions the console needs are
evaluated in the browser:

- **Locally and self-hosted:** the process runner, `runtara-executor` (one
  sandboxed `runtara-run` process per run). It is already in the bundle and
  in the image. Docker Compose starts it as a service of its own beside the
  server; runtara-runner-oci can take its place where containers per run are
  wanted.
- **Runtara Cloud:** runtara-runner-kvm (a VM per run), as dev runs today.

The embedded runner, the server's in-process fallbacks, and the switch
between the two modes go. There is no compatibility mode: a server that has
no runner to place work on refuses to start and says why.

## Why

- **One execution path.** Today a run, a compile, a validation and an agent
  test each have two implementations: in the server's process and on a
  runner. The cloud runs only the second, self-hosted and local runs only the
  first, so what is tested locally is not what the cloud runs.
- **Isolation.** In-process means a tenant's workflow runs in the process
  that holds the database credentials and seal's keys. The runner path keeps
  them on the server and gives the guest a sandboxed process (or a VM) with
  no secrets, no files and no network but its workflow API.
- **Code.** The embedded runner is about 3,500 lines
  (`runtara-environment/src/runner/embedded.rs`), with an in-process
  precompiler, a dispatcher for in-process agent tests, two in-process
  sandboxes (compiler and validator), native fallbacks for both, and a
  `--internal-precompile-component` worker mode, each with its own settings
  and tests.

## Where it stands (main at e812e6e4a)

### The switch

- `runtara-server` builds the embedded runner unless `RUNTARA_RUNNER=executor`
  (`runtara-runner-executor/src/lib.rs:124-139`, `from_env` :773;
  `server.rs:2596-2603`; the default at `embedded_runtara.rs:96-99`).
- Everything else keys off that flag (`runs_on_executors`): placed compiles,
  placed validation, placed agent tests, warm compilers, prewarm.

### What runs in the server's process without a runner

| What | Where | With a runner |
|---|---|---|
| Workflow runs, REPL, dry runs | `EmbeddedWasmRunner` (`embedded.rs:218-2338`, `test_elsewhere` :1897) | `ProviderRunner` |
| Compiles | `compile_executor::compile_lisp` falls back to `compile_lisp_workflow_direct`, natively (:225-230); `compile_sandbox.rs` (`RUNTARA_COMPILER_WASM`) | `compile_placed` |
| Workflow-agent publishing | `compile_lisp_published_agent_in_process` (`compilation.rs:1445`) | none: always in process |
| Save-time validation | `validation_sandbox.rs` (`RUNTARA_VALIDATOR_WASM`), else natively (:11); `api/services/workflows.rs:759-768` | `validation_placed` |
| Agent tests | `ComponentDispatcherService` (`agent_testing.rs:165-184`, `server.rs:2944`) | `agent_test_placed` |
| Expression evaluation (`POST /api/runtime/expressions/evaluate`: the console's form conditions and Studio previews, MCP's `evaluate_expression`) and dry-run `fn` mocks | `runtara_component_host::expression` in wasmtime (`expression.rs:314-368`, `dry_run/mod.rs:231-271`) | none: always in process |

### Surfaces that start a server with no runner

- `docker-compose.yml` (the evaluation stack): the server alone. Runners are
  the overlay `docker-compose.executor.yml`, which adds `executor-pki` and
  `executor` (the same image, `runtara-executor`) and sets
  `RUNTARA_RUNNER=executor`. `docker-compose.roles.yml` gives the engine
  `RUNTARA_COMPILER_WASM` (the in-process sandbox); `engines.yml` already
  assumes the executor overlay.
- `scripts/install.sh`: one systemd unit or launchd job, `runtara-server`
  (:554-642, `ExecStart` :587).
- `scripts/bootstrap-install.sh`: a generated compose file with one `runtara`
  service.
- `docker/Dockerfile`: `CMD ["runtara-server"]`; the image holds
  `runtara-executor` and `runtara-run` too.
- `start.sh`: `cargo run -p runtara-server`; `dev/docker-compose.yml` brings
  up Postgres, Valkey and OTel only.
- `e2e/install-test`, `.github/workflows/smoke.yml` (the bundle's server
  alone), `e2e/test_compose.sh` (checks the `default` stack beside
  `executor` and `executor-warm`).
- About 38 of the 42 e2e scripts that start a server, `run_all.sh` among
  them. Only `test_executor_runner.sh`, `test_scalable_executors.sh`,
  `test_two_roles.sh` and `test_two_engines.sh` start runners.

### Tests on the embedded path

- `runtara-environment`: `embedded_runner_test.rs` (~30 tests),
  `dry_run_test.rs` (14), `wait_for_instances_runner_test.rs` (1), and ~32
  unit tests in `embedded.rs`, several of which test lifecycle code
  `ProviderRunner` shares.
- `runtara-workflows`: `tests/lisp_component/` (~58) and
  `tests/direct_wasm_execute.rs` (5), on `WorkflowExecutor` directly.
- `runtara-component-host`: `workflow.rs` (8), cleanup-alarm (7), raw HTTP
  (2), and the integration suites that use the in-process dispatcher or
  executor (`workflow_api_entry`, `capability_fixtures`, `control_agent`,
  `dispatcher`, `native_free_agents`, `attachment_downloads`,
  `outbound_http`, `cooperative_cancellation`).
- Harnesses that already run on runners: `runtara-runner-executor`'s
  `executor_runner.rs` (17, a real executor and `runtara-run` over mutual
  TLS), `provider_runner_test.rs` (3, a fake provider), `placed_guests_test.rs`.

## The design

### 1. The server always places work on runners

- `RUNTARA_RUNNER` goes. The server reads the run channel and executor
  settings it reads today under `RUNTARA_RUNNER=executor`
  (`RUNTARA_EXECUTOR_TLS_DIR`, `RUNTARA_RUN_CHANNEL_LISTEN`,
  `RUNTARA_RUN_CHANNEL_ENDPOINT`, …) and refuses to start without them. An
  environment that still sets `RUNTARA_RUNNER` (Runtara Cloud's operator
  does) is unaffected: an unknown variable is not read.
- `ServerOptions::runner_factory` stays, for a host that supplies its own
  runner; there is no built-in default runner left to fall back to.
- The admission default `MAX_CONCURRENT_EXECUTIONS` (`config.rs:651-662`) is
  derived from the embedded runner's `RUNTARA_MAX_CONCURRENT_RUNS` today,
  which is wrong with runners. It becomes the runner limit
  (`RUNTARA_EXECUTOR_RUNNER_LIMIT`) or, without one, an explicit default. The
  boot capacity warning (`server.rs:2826`) goes with it.

### 2. Everything the server ran in process is placed

- **Compiles:** always `compile_placed`, warm or cold. The native fallback in
  `compile_executor::compile_lisp`, `compile_sandbox.rs` and
  `RUNTARA_COMPILER_WASM` go, and so does the build of
  `runtara-compile-sandboxed`.
- **Workflow-agent publishing:** compiled as a placed compile of the
  published-agent role (the request already crosses the wire as
  `CompileRole::PublishedAgent`), not in process.
- **Validation:** always `validation_placed`. `validation_sandbox.rs`, its
  native fallback, the fallback in `api/services/workflows.rs:759-768`,
  `RUNTARA_VALIDATOR_WASM` and the build of `runtara-validate-guest` go.
- **Agent tests:** always `agent_test_placed`. `ComponentDispatcherService`
  and what only it uses (`registry.rs`, `host_state.rs`, `bindings.rs`,
  `removed_abi.rs`) go; `metadata_from_dir` and `metadata_from_release`
  move out first, as the server reads agent metadata from them.
- **REPL and dry runs:** unchanged: they already go through
  `Runner::test_elsewhere`, which `ProviderRunner` implements on runners.

### 3. What goes from runtara-environment

- `EmbeddedWasmRunner` and everything only it uses: the task registry, the
  in-process precompiler (`ChildComponentPrecompiler`,
  `InProcessTestComponentPrecompiler`), the embedded bounds and limits
  (`RUNTARA_MAX_CONCURRENT_RUNS`, `RUNTARA_PREPARATION_CONCURRENCY`,
  `RUNTARA_PRECOMPILE_CHILD_CONCURRENCY`, `RUNTARA_INSTANCE_MEMORY_MAX_BYTES`),
  `runner/common.rs` (`WorkflowRunnerConfig`, `DATA_DIR`,
  `EXECUTION_TIMEOUT_SECS`, `RUNTARA_SKIP_CERT_VERIFICATION`, the legacy
  `RUNTARA_HTTP_URL` and `RUNTARA_SDK_BACKEND` passthrough),
  `build_runner`, `build_embedded_runner`.
- The prepare phase of the `Runner` trait (`try_prepare_launch`,
  `try_launch_prepared_detached`, `PreparedLaunch`, `preparation_occupancy`,
  `traits.rs:855-960`), which only the embedded runner implements; the
  dispatcher's use of it (`launch_dispatcher.rs:495`) and the
  `runtara.precompile.children.reaping` metric.
- **Kept and moved** out of `embedded.rs` into `runner/lifecycle.rs`: what
  `ProviderRunner` shares — `run_launch_lifecycle`, `LaunchLifecycle`,
  `publish_terminal`, `RootLease`, `PersistenceRunState` and their private
  helpers (`mark_running`, the signal-wake group, `park_with_retry`, …),
  with their unit tests.
- `MockRunner` stays: it has no embedded dependency and many test users.

### 4. What goes from runtara-component-host

- In-process execution: `workflow.rs` (`WorkflowExecutor`, `WorkflowState`,
  …), the wasi:http interception in `workflow_api.rs`, `engine.rs`,
  `precompile.rs` (and the server's `--internal-precompile-component` mode in
  `boot.rs`), the wasmtime parts of `lifecycle.rs` and `cleanup_alarm.rs`.
- **Kept**, as the server's side of the workflow API and of runs on runners:
  `api_launches.rs` (the `/v1` backend that relayed calls reach),
  `run_channel.rs`, `compile_worker.rs`, `event_budget.rs`,
  `runtime_host.rs`, `dry_run/`, the host-service traits (control, instance
  waits, run state, operation scope, connections, database, outbound HTTP,
  presign), `lisp_module.rs` and `workflow_manifest.rs` (step and site
  descriptions), and what `ProviderRunner` uses from the deleted modules
  (`InvokeExit`, `RemoteGuestExit`, `remote_invoke_result`,
  `InvokeRunResult`, `WorkflowErrorInfo`, `WorkflowWake`,
  `require_workflow_entry*`, `CleanupAlarmState`, the
  `WorkflowApiTransport` traits), moved where they are used.
- With in-process execution gone, the crate is the server's workflow-API
  host; whether to rename it is left to the last step.

### 5. No expression evaluation in the server

The server compiles and runs pure expressions in wasmtime for three callers.
None of them needs it:

- **Dry-run `fn` mocks go.** A mock is a fixed value
  (`{"total": 3}`) or the agent's error (`{"error": {…}}`). A mock that is a
  function of the call's input (`{"fn": "(fn [input] …)"}`) computed answers
  from code the test supplied, which is not part of the workflow: a dry run
  was never meant to run code of its own, only the published artifact. The
  mock table's docs, the MCP tool's and REST schema's descriptions,
  `DryRunHost`'s `fn` handling (`eval_fn_mock`, `BAD_MOCK` for a failing
  function) and the tests that use `fn` mocks change to fixed values.

  Mocks generated by code, if ever wanted, come from a workflow of their
  own: it computes the values (running on a runner, as any workflow) and
  starts a dry run of the target with them as fixed mocks, then checks the
  output and trace. The values are computed before the dry run starts, from
  what the test gives the target, not from each call's input as it is made.
  A workflow cannot start a dry run today; that needs a capability such as
  `control/dry-run` (target, input, mocks; answers output and trace), added
  when it is wanted, not as part of this plan.
- **MCP's `evaluate_expression` goes.** `eval_repl` already evaluates any
  snippet, on a runner.
- **The console evaluates pure expressions in the browser**: a schema
  field's `:visible-when` and `:required-when` while a form is filled in, and
  the Studio's previews (runtara-frontend `src/lib/studio/wasm.ts`
  `evaluateLispExpression`). It uses runtara's own evaluator, the compiler
  and the plain runtime module built to wasm beside `runtara-validation-wasm`,
  so it gives what a run gives, with no call per keystroke.

Then `POST /api/runtime/expressions/evaluate`, `expression_eval.rs`,
`runtara_component_host::expression` and the server's direct wasmtime
dependency go: no guest runs in the server at all.

### 6. Local runs: Docker Compose starts the runner

- `docker-compose.yml` gains what the executor overlay adds today:
  `executor-pki` (once, makes the deployment's CA and both certificates) and
  `executor` (`runtara-executor`, the same image; replicas
  `${RUNTARA_EXECUTORS:-1}`, `RUNTARA_EXECUTOR_MAX_RUNS`), with the server
  given the run channel settings. `docker-compose.executor.yml` goes; the
  `roles`, `engines` and `seal` overlays stop naming it and drop
  `RUNTARA_COMPILER_WASM`.
- The executor's container needs what `runtara-run`'s sandbox needs (seccomp
  and Landlock); the compose CI job already runs the overlay
  (`e2e/test_compose.sh`), so this is proven. An `oci` profile, with
  runtara-runner-oci's image in place of `executor`, can follow; it is not
  needed to remove anything.
- `scripts/bootstrap-install.sh`'s generated compose file gets the same two
  services.
- **From source** (`start.sh`): the server and `runtara-executor` are built
  from the same checkout, so they never differ, and `start.sh` starts both,
  with the PKI made once into `.data/pki`. Off Linux the runner's processes
  are not sandboxed (`RUNTARA_EXECUTOR_UNSANDBOXED`), which is for
  development only. `dev/docker-compose.yml` keeps the dependencies only.
- **Native install** (`scripts/install.sh`): a second unit,
  `runtara-executor.service` (PKI made at install time), beside
  `runtara-server.service`. `runtara-run`'s sandbox needs Linux, so the
  launchd (macOS) path goes: on macOS, runtara runs in Docker.
- `docker/Dockerfile` keeps `CMD ["runtara-server"]`; the executor service
  overrides the command, as the overlay does now.

### 7. Tests

- **Lifecycle unit tests** move with the shared lifecycle code (step 3).
- **`embedded_runner_test.rs`, `dry_run_test.rs`,
  `wait_for_instances_runner_test.rs`** move onto a runner: a test harness
  that starts a `ProviderRunner` with an in-process `runtara-executor` and
  real `runtara-run` processes, as `executor_runner.rs` does today. It
  becomes a shared test-support module.
- **`runtara-workflows`' `lisp_component` and `direct_wasm_execute`** test
  the compiler and the runtime module, and need a host to run what they
  compile. They move onto the same harness, or onto `runtara-run`'s guest
  host as a library driven by a test `RuntimeHost` over a socket pair. The
  second keeps them fast; to be decided when that step starts.
- **component-host integration suites** that use the in-process dispatcher
  or executor go with what they test; what they cover of agents moves to
  agent tests placed on a runner.
- **e2e:** one helper (`e2e/lib/runner.sh`) makes the PKI and starts
  `runtara-executor` beside every server an e2e script starts, so the ~38
  scripts change in one place; `test_two_roles.sh`'s assertions about
  missing compile/validate guests stay, as they test refusals that remain.
  `test_compose.sh` drops its `default` stack.
- **CI:** `smoke.yml` starts the bundle's `runtara-executor` beside its
  server; the `ci.yml` jobs for the deleted suites go or move.

### 8. Docs

`README.md` (executors stop being optional; the overlay table), `AGENTS.md`,
the crate READMEs and module docs of runtara-environment,
runtara-component-host, runtara-core, runtara-server and runtara-workflows,
`docs/lisp-module.md`, `start.sh`. Code also cites docs that no longer exist
(`docs/executor.md`, `docs/compiler-on-an-executor.md`, `docs/roles.md`,
`docs/seal.md`, `docs/splitting-the-engine.md`,
`docs/multiple-engines-plan.md`); those references are fixed as their code
changes.

## Outside this repository

- **Runtara Cloud:** tenant servers already run with runners
  (`RUNTARA_RUNNER=executor`, operator `agent.rs:628`); the variable becomes
  a no-op, and the operator stops setting it after this lands.
- **runtara-runner-process** wraps `runtara-executor`'s library
  (`ProcessLauncher`), which stays.
- **runtara-runner-kvm, runtara-runner-oci:** unaffected; they speak the
  executor protocol through `runtara-runner-sdk`.

## Order of work

Each step is a pull request that keeps every test green.

1. **Local runs start a runner.** *Done.* Compose (base file, bootstrap, dev),
   `start.sh`, `install.sh`, `smoke.yml`, and the e2e helper: every way of
   starting runtara also starts `runtara-executor` and sets
   `RUNTARA_RUNNER=executor`. Nothing is deleted yet; from here on nothing
   local depends on the embedded runner.
2. **Tests move onto runners.** *Done.* The shared runner harness; the environment
   suites; the `runtara-workflows` suites; the lifecycle unit tests move
   with their code into `runner/lifecycle.rs`.
3. **Placed everything.** *Done.* Workflow-agent publishing placed; agent metadata
   loading split from the dispatcher.
4. **No expression evaluation in the server.** The evaluator built to wasm
   for the browser, and the console's form conditions and previews on it
   (runtara-frontend); dry-run `fn` mocks and MCP's `evaluate_expression`
   removed; then the endpoint and `runtara_component_host::expression`.
5. **Remove the embedded path.** `RUNTARA_RUNNER` goes and the server
   requires runners; the embedded runner, the prepare phase, the in-process
   compile and validation sandboxes and fallbacks, the dispatcher, the
   precompiler and its worker mode, and their settings, builds and tests;
   the admission default is fixed (twice `RUNTARA_EXECUTOR_RUNNER_LIMIT`).
   *Done.*
6. **Shrink runtara-component-host** to the server's workflow-API host,
   and update the docs. *Done with step 5*: in-process execution, the
   dispatcher and the wasi:http interception went; the agent tests that
   covered behaviour that remains run on a runner
   (`runtara-test-runner/tests`).
7. **Runtara Cloud:** the operator stops setting `RUNTARA_RUNNER`.

## Open questions

- **`runtara-workflows` tests:** the shared executor harness, or
  `runtara-run`'s guest host as a library (design 7).
- **Renaming runtara-component-host** once it only hosts the workflow API.
