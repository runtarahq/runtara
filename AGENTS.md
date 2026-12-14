# Runtara Agent Guide

This file is the shared source of truth for coding assistants working in this
repository. Prefer current code and configuration over older prose. When
sources disagree, use this order: implementation, generated contracts, CI,
scoped README files, examples.

## Architecture

- `crates/runtara-server` is the native application and composition root. It
  owns the public/internal HTTP APIs, auth, MCP endpoint, workers, and OpenAPI.
  It serves no UI. It runs as its API, its engine, or both (`RUNTARA_ROLE`): the API role holds nothing of the engine's and asks an
  engine in another process over mutual TLS (`src/engine/`).
- `crates/runtara-core` owns durable execution state: instances, checkpoints,
  signals, events, and sleep.
- `crates/runtara-environment` owns image and instance lifecycle, runners, and
  wake scheduling, and what a guest's connection request becomes on the host
  (`outbound_http`: pinned to the connection's base URL, rate-limited, sent
  by seal), so a test runner reaches a provider as the server does. It is
  embedded by the server.
- `crates/runtara-run`, `crates/runtara-executor` and
  `crates/runtara-runner-executor` run workflows outside the server, which
  runs none in its own process: one sandboxed process per
  run, the executor service that starts them, and the server's side of it.
  `runtara-run` holds a guest and nothing else: give it no credential, no
  address and no dependency it does not need.
- `crates/runtara-dsl` defines workflow schemas and static step metadata.
- `crates/runtara-workflows` validates and compiles workflow graphs.
- A workflow in Runtara Lisp is compiled by the Runtara Lisp compiler, a
  repository of its own (`runtarahq/runtara-compiler`), taken as a git
  dependency at one revision (`docs/lisp-module.md`), into a component of the
  workflow's world, which the ordinary executor runs. There is one way a
  workflow becomes wasm, and no switch. `runtara-workflows`'
  `lisp_declarations` declares the effects and `lisp_forms` Runtara's forms;
  `lisp_component` compiles against `crates/runtara-lisp-component`, the
  runtime module, whose world is in `runtara-wit`; `compile_lisp_workflow`,
  and `compile_request` where the server compiles, compose the artifact with
  the agents it calls. That runtime module answers the engine's own effects
  through `runtara:api`, and every agent's call through the agent's
  `invoke`, which the compiler hands it lowered asynchronously: the calls of
  parallel bodies are started and waited on together, and a call is asked
  to stop at its time limit. A workflow published as an agent is never
  composed in: a call of it runs the published workflow as a child run
  (`runtara:api/tasks`), and what is published is that workflow's own
  artifact. A dry run is built the same way, with its mocks keyed by the
  compiler's step ids. A run names its steps by the compiler's ids: a view
  of a run takes them from the record its image keeps of the artifact's own
  description (`runtara-server`'s `api/services/lisp_module_steps.rs`). Do
  not mirror the compiler's ids from the source.
- A pure expression is evaluated in one place, a compiled module:
  `runtara-validation-wasm`'s `compileExpression` compiles it with the plain
  runtime module, and the console runs the module (no imports) in the
  browser. The server evaluates none, and nothing interprets one: do not add
  an evaluator of expressions. A dry run's mocks are fixed values.
- `crates/runtara-wit` holds every runtara WIT contract, grouped into packages
  by who may import them, plus the interface-name constants and the per-agent
  package generator. Do not add WIT anywhere else.
- `crates/runtara-component-host` is the server's side of the workflow API:
  what runs on runners reach. No guest runs in the server's process.
- Workflow agents are standalone component crates. Only the platform's own
  are here, under `crates/agents/runtara-agent-*`: those that reach the
  engine or a host API of the server (HTTP, control, Postgres, MCP, AI
  tools, storage) and `utils`, which core tests run: register every one in
  `runtara-agent-bundle-emit` in the same change, or the server fails at
  boot. Every other agent, a vendor's or a library of data functions
  (JSON, regex, encodings, CSV, XML, spreadsheets, archives, hashing), is in
  [runtarahq/runtara-integrations](https://github.com/runtarahq/runtara-integrations)
  (`agents/<id>`), a vendor's generated from its spec with
  `scripts/connector_gen` (its `README.md`), and built into that repository's
  archive, which runtara pins (`INTEGRATIONS`) and stages beside its own
  components (`scripts/fetch-integrations.sh`,
  `stage-agent-components.py --integrations`). Do not add such an agent
  here, and do not add a capability that the language does: what a workflow
  can write in Runtara Lisp is not an agent's.
- A vendor's connection type is declared, not compiled: its declaration is
  `connections/<id>/connection.json` in
  [runtarahq/runtara-integrations](https://github.com/runtarahq/runtara-integrations)
  (`runtara-dsl`'s `declared_connection`, read by `runtara-connections`'
  `declared`), with what only code can do as hooks in its component, and
  what seal does with a key (signing each request, `azureSharedKey`) as its
  injection. Prove
  it with the conformance tool (`cargo run -p runtara-connections --features
  test-util --example connection_conformance -- check <dir>`). Only a
  platform type (the generic `http_*` types, AI providers, storage, chat
  platforms, `postgres`, `mcp`) is compiled into `runtara-connections`: its
  `ConnectionParams` struct in `extractors/connection_types.rs`, listed in
  `HTTP_INTEGRATION_IDS` (if HTTP-compatible) and `static_registry.rs`; its base URL and the headers
  that are no secret in `auth/provider_auth.rs`; each
  secret's one destination in `sealed::policy` (and `SEALABLE_TYPES`); and a
  default in `util/rate_limit_defaults.rs`, or, only where the vendor's
  limits are unknowable, an entry in `RATE_LIMIT_OPT_OUT`. Tests fail for a
  secret with no policy and for a type with neither. Refresh the connection
  form snapshots afterwards (`UPDATE_CONNECTION_FORM_SNAPSHOTS=1 cargo test
  -p runtara-connections --test form_definition_snapshots`).
- Users, tenants and roles (`docs/users.md`): the identity provider only
  says who a caller is; a tenant's members (`workspace_members`, written by
  the engine alone, `members.rs`) say what they may do, read on every
  request. Do not put a tenant or a role in a token, or a member record in
  Valkey.
- The server has no code for a chat platform: one integrates for HITL
  through `wf/wait-for-signal` (`:on-wait`), intake webhook triggers with
  declared verification, and `control/send-signal`, and its agent is in
  runtara-integrations. Do not add a platform's webhook route, verifier,
  reply adapter or request binding to the server, nor shape the platform
  around one vendor's protocol.
- `crates/runtara-connections` owns credential storage, OAuth, connection
  schemas, and rate limiting. A connection's secrets are stored and used
  sealed only (its `sealed` module, over
  [seal](https://github.com/runtarahq/seal)): seal attaches them to the
  requests it sends, and nothing else reads them. seal runs in the server
  or as a process of its own (`RUNTARA_SEAL_MODE`); code
  reaches it through `SealedCredentials` either way, never through the keys.
- `crates/runtara-database` owns bounded per-tenant PostgreSQL connection pooling and hardened parameterized SQL execution behind `/v1/database` (called by `crates/agents/runtara-agent-postgres`).
- The console (React/Vite) lives in
  [runtarahq/runtara-frontend](https://github.com/runtarahq/runtara-frontend)
  and is deployed on its own (its image `ghcr.io/runtarahq/runtara-frontend`,
  or a static host), calling the server's API across origins. Console changes
  go to that repository. Every push to main is built once
  (`dev-release.yml`: both architectures, the image, the console's inputs)
  and kept under its commit; a release is such a build promoted unchanged,
  with its console, by Runtara Cloud's Promote workflow: it tags the commit
  `vX.Y.Z`, publishes the build's files as the release's, and tags the image
  `:X.Y.Z` (publishing moves `:latest`, `promote.yml`). The version a build
  reports is given when it starts (`RUNTARA_VERSION`); a build from main
  reports `build-<commit12>`. A tag builds nothing.

## Toolchains

- Rust is pinned by `rust-toolchain.toml`; do not substitute an older toolchain.
- Agent and workflow components target `wasm32-wasip2` and build with plain
  Cargo through `scripts/build-agent-components.sh`. Do not introduce
  `cargo-component` or committed generated `bindings.rs` files.

## Working Rules

- Make the smallest correct change and follow patterns in the affected module.
- The workflow language is Runtara Lisp (`.rt` files; pure namespaces
  `runtara.string`, `runtara.math`, `runtara.time`). A new or changed
  function or form is a change to the language, which lives in the
  compiler's repository (`runtarahq/runtara-compiler`), and comes with its
  cases there. What a call means to Runtara (its steps, its header settings)
  is read in `crates/runtara-dsl/src/lisp_steps/`.
- Search for every exhaustive match or registry when adding DSL variants,
  metadata fields, error types, or connection types.
- Keep host and WASM boundaries explicit. WASM agents do not receive raw
  network, filesystem, or credential access. No component is given a
  connection's credentials, the built-in `trusted` capabilities included:
  what one would do with a key (presigning a URL), the host has seal do.
- Do not add a path that stores a connection secret readable, or that uses
  one except through seal. A new connection type says where each secret goes
  in `runtara-connections`' `sealed::policy`; a secret seal cannot hold is
  refused when the connection is saved. The same holds for a platform OAuth
  app's client secret: it is sealed as it is entered (`runtara-server
  oauth-apps put`) and kept in `platform_oauth_app`; no file, setting or
  host hands one over readable.
- A caller never sends a connection's secret readable, and the engine never
  reads one a caller entered. The caller asks for an offer with the request it
  will save (`POST /connections/offer`, `/connections/{id}/offer`), seals the
  secrets under it (the console with seal's WASM sealer, anything else with
  `seal-sealer`; the e2e scripts with `e2e/sealed_connection.py`), and saves
  the same request with the envelope; seal makes the stored values
  (`SealedCredentials::offer`, `admit_parameters`). The offer and the save
  derive the same policies from the same request (`prepare_create`,
  `prepare_update` in `service/connections.rs`): what one checks or changes,
  the other must. Do not add a route that takes a secret readable, or a check
  at save that needs to read one. Only a command of the server's own (`oauth-apps put`) seals what it is given
  (`seal_parameters`).
- The platform supplies no tenant data database. Workflows access external
  PostgreSQL databases through tenant-owned sealed `postgres` connections and
  `runtara-agent-postgres` over `/v1/database`; do not add a database URL to
  the server's configuration for tenants' data.
- Work that reaches the server or runtime database runs in a scope
  (`runtara-tenant-scope`): a tenant's (`scoped`), or the platform's own
  across tenants (`system`), and only what is no one tenant's is the
  platform's. Work in neither is refused its rows by row-level security.
  A spawned task leaves the scope: spawn with `tenant_scope::spawn`, or wrap
  the work in `inherit`. The test databases connect as a superuser, which
  row-level security does not bind, so CI does not catch a missing scope;
  `e2e/test_served_tenants.sh` runs the server as a plain role and does.
- Code that takes requests (`runtara-server`'s `api/handlers`, `mcp`) reaches
  the engine through `Engine` (`src/engine.rs`) and nothing else: no
  `RuntimeClient`, no `ExecutionEngine`, no connections facade or seal, no
  compile queue. A new operation is a method there,
  naming its tenant; a route whose answer uses a connection's credentials is
  served by the engine (`Engine::serve`). Background work is started through
  `roles::Workers`, for the role it belongs to.
- An operation of `Engine` is also a message in `src/engine/wire.rs` and a
  method of `RemoteEngine`, and what it speaks is serializable: the API may
  be another process. The API's side (`api_app` and `start_as_api` in
  `server.rs`, `api/handlers`, `mcp`) reads nothing the engine set in its own
  process: no artifact store, no staged agents, no installed component
  release. What it needs of those it asks the engine. Do not add to what the
  API role is given (`roles::given_to_the_api_role` lists what it refuses).
- The engine takes nothing on the API's word. A call made for a caller
  crosses with what the caller presented (`auth::presented`), and the
  engine verifies it (`engine/listener.rs`): work that outlives its request
  keeps it with `presented::inherit` or `presented::kept`, as it keeps the
  tenant's scope. Every operation names the permissions it `needs` in
  `wire.rs`: those of the routes that ask it (`permission_for`), which
  `engine::remote::tests` holds it to. What makes a workflow runnable is the engine's
  record in the runtime database (`engine/approvals.rs`), not a row of the
  server database: do not add a path that runs a definition, an image or a
  version because the server database names it. The API's side does not
  write a table the engine's records are in, nor look across tenants; a new
  table the API reads or writes is granted in
  `scripts/roles/api-database-role.sql`, and a new Valkey key in
  `scripts/roles/api-valkey-user.acl`; `docker-compose.roles.yml` carries a
  copy of both, which a test in `roles.rs` holds to them.
- A workflow's graph is compiled and validated on a runner, never in the
  server's process (`compile_placed.rs`, `validation_placed.rs`). What a
  compile hands back is input: do not
  record or act on a field of a build's output that the engine has not
  checked or derived itself (`api/services/compilation.rs`). Give the
  compiler nothing but the request and the component files.
- Intake (`RUNTARA_ROLE=intake`, `start_as_intake` in `server.rs`) receives
  what anyone may send and holds no run state. Do not give it the runtime
  database, a connection's row or the key that opens one
  (`roles::given_to_the_intake_role` lists what it refuses). What it needs
  to check a webhook is kept with the trigger
  (`api/services/webhook_verification.rs`); what it needs of the engine is
  an operation in `wire::ASKED_BY_INTAKE`, which does only what the engine
  does for whoever sent the request. A table or Valkey key it uses is
  granted in `scripts/roles/intake-*`, and copied in
  `docker-compose.roles.yml`.
- An engine that is a process of its own receives nothing anyone may send:
  its listener refuses a part that has no caller (`Served::has_a_caller`).
  A new route anyone may send to is intake's to receive; do not forward one
  to the engine as it arrived. Intake's own listener
  (`RUNTARA_INTAKE_PUBLIC_LISTEN`, `listener::router_for_anyone`) serves
  those routes and nothing else: do not add a route that has a caller to
  it, or have it take what a request says of its caller or tenant.
- Never read, print, log, or commit credential values. Treat `.env*`, tokens,
  connection parameters, and database URLs as sensitive.
- Do not hand-edit generated artifacts or ignored build outputs.
- Do not modify an already committed SQL migration. Add a forward migration.
- Do not kill processes broadly, drop databases, remove caches, rewrite Git
  history, commit, tag, or push unless the user explicitly requests it.
- Preserve unrelated worktree changes.

## Generated Files

- Each release attaches `openapi.json` (from `dump_openapi`) and the browser
  validation WASM package (`runtara-validation-wasm-<version>.tgz`, from
  `crates/runtara-validation-wasm`) for runtara-frontend, which builds against
  them (`.github/workflows/frontend-inputs.yml`).
- Agent `.wasm` and `.meta.json` files are produced under
  `target/wasm32-wasip2/release` by
  `scripts/build-agent-components.sh`.
- Generated agents (in runtara-integrations): `agents/*/src/generated.rs`,
  `spec.slice.json` and the fetched `tests/fixtures/*.json` are produced by
  `scripts/connector_gen` from the crate's `connector.yaml`. Change `connector.yaml` and regenerate;
  changing a generated file any other way, or the templates in
  `scripts/connector_gen/templates/`, needs explicit approval from the user.
- The AI model catalogs, `crates/runtara-ai/src/providers/*_models.generated.json`,
  are generated from the providers' model lists by
  `scripts/update-ai-model-catalogs.py`, which needs each provider's
  credentials. Which models are recommended is its `RECOMMENDED`; change that
  and regenerate.
- SQLx offline metadata under `crates/runtara-server/.sqlx` is generated by
  `cargo sqlx prepare`; update it only when compile-time checked queries change.
- WIT dependencies under `crates/runtara-wit/wit/deps` are committed
  resolved inputs. Update them through the WIT dependency tooling, not by hand.

## Verification

Start with the narrowest relevant checks, then widen based on the changed
boundary. A bare `cargo test` covers only the workspace default member, not the
whole workspace.

- Rust formatting: `cargo fmt --all -- --check`.
- Focused Rust tests: `cargo test -p <crate>`.
- Focused Rust lint: `cargo clippy -p <crate> --all-targets -- -D warnings`.
- The complete feature-gated lint/build matrix is authoritative in
  `.github/workflows/ci.yml`; integration test targets can be silently omitted
  without their required feature.
- Component changes: run `scripts/build-agent-components.sh`, then the relevant
  `runtara-test-runner` (agents on a runner) and `runtara-workflows`
  integration tests from CI.
- Validation WASM changes (`runtara-validation-wasm` and the crates it uses):
  build it with `wasm-pack build crates/runtara-validation-wasm --target web`.
- Database changes: run the owning crate's feature-gated integration tests
  against isolated test databases.
- Use top-level `e2e/test_*.sh` scripts only when their external boundary is
  relevant. `e2e/run_all.sh` is a selected suite, not every tracked E2E script.

Do not claim verification that was not run. Report skipped checks and required
services or credentials explicitly.
