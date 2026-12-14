# Runtara

**Secure AI automation from workflow design to live operations.**

Runtara is a platform for building, running, and operating AI workflows as
production systems. It brings workflows, triggers, connections, operational
data, conversations, and durable execution together behind one API, with
every workflow step running in a WebAssembly sandbox and every credential
kept sealed.

[Website](https://runtara.com) | [Product docs](https://runtara.com/docs/runtara-platform) 

This repository is the server and runtime. The web console lives in
[runtarahq/runtara-frontend](https://github.com/runtarahq/runtara-frontend)
and is deployed on its own; the Docker Compose stack below runs both.

## Try It With Docker Compose

```bash
curl -fsSL https://raw.githubusercontent.com/runtarahq/runtara/refs/heads/main/docker-compose.yml \
    -o docker-compose.yml \
    && FETCH_EXAMPLES=yes RUNTARA_PORT=3030 docker compose up
```

Open **http://localhost:3030/ui/**. The stack starts the server and console
images plus PostgreSQL and Valkey, wired for password-free local auth so there
is no identity provider to configure. `FETCH_EXAMPLES=yes` seeds the example
workflows from [`examples/`](examples/README.md) (conditionals, error
handling, split, while loops, an HTTP call).

Without `RUNTARA_PORT` the console is on port 3000; the API is on 7001
(`RUNTARA_API_PORT`). This is a turnkey trial stack, not a production
deployment.

## What Runtara Does

- **Workflows**: JSON execution graphs of agent steps, conditionals, splits,
  loops, waits, child workflows, and error paths, validated and compiled to
  WebAssembly components. Workflows are versioned and can be called as tools
  by AI agents, which are workflows themselves
  ([docs/ai-agent-workflow.md](docs/ai-agent-workflow.md)).
- **Triggers**: start workflows from HTTP calls, cron schedules, incoming
  email, and events from connected applications.
- **Integrations**: agent components for HTTP, PostgreSQL, MCP, AI tools and
  S3-compatible storage here (`crates/agents`), and the rest, from CSV, XML,
  XLSX, crypto and archives to OpenAI, Bedrock, Shopify, Stripe, HubSpot,
  Slack, Jira, QuickBooks, Xero, Zendesk, Azure Blob Storage and SharePoint,
  in [runtara-integrations](https://github.com/runtarahq/runtara-integrations).
- **Connections**: provider credentials, OAuth, and rate limits, managed
  outside workflow definitions and stored sealed.
- **Object model**: schema-driven operational records stored in a tenant's own
  PostgreSQL database, reachable from workflows and the API.
- **Operations**: views and processes for running and monitoring work across
  workflows.
- **Executions and analytics**: execution history, step events, metrics,
  usage, and rate-limit visibility.
- **MCP**: an MCP endpoint (`/mcp`) for running and authoring workflows from
  AI clients.

## Security And Runtime Design

- **Sandboxed steps**: agents and workflows are WebAssembly components with no
  raw network, filesystem, or credential access. They run on a runner, never
  in the server: the bundled `runtara-executor` runs each in a sandboxed
  process of its own, on a host that holds none of the server's secrets.
- **Sealed credentials**: a connection's secrets are sealed by
  [seal](https://github.com/runtarahq/seal), which attaches them to outgoing
  requests. Nothing else reads them, and seal can run as a separate process
  (`RUNTARA_SEAL_MODE`).
- **Durable execution**: runs checkpoint, park on waits and signals, resume
  after crashes, and do not replay completed work.
- **Tenant isolation**: every database access runs in a tenant's scope and is
  enforced by PostgreSQL row-level security.
- **Separable roles**: one `runtara-server` binary runs as the API, the
  engine, the intake for public webhooks, or all three (`RUNTARA_ROLE`). Split
  apart, the API holds no runtime state or keys and asks the engine over
  mutual TLS.

```text
                ┌─────────────┐
 webhooks,      │   intake    │  public routes only; no run state, no keys
 OAuth ───────▶ └──────┬──────┘
 redirects             │ mTLS
                ┌──────▼──────┐        ┌──────────┐
 console, API,  │   engine    │◀──────▶│   seal   │  holds connection secrets
 MCP ──▶ api ──▶│ core + env  │        └──────────┘
          mTLS  └──────┬──────┘
                       │ mTLS
                ┌──────▼──────┐
                │  executors  │  one sandboxed process per run
                └─────────────┘
```

The Compose overlays bring up each topology:

| Overlay | Adds |
| --- | --- |
| `docker-compose.seal.yml` | seal as its own process |
| `docker-compose.roles.yml` | API, engine, and intake as separate processes (needs the seal overlay) |
| `docker-compose.engines.yml` | several engine replicas (on top of the split stack) |

Each file's header comment gives the exact `docker compose -f ...` command.

## Running From Source

### Prerequisites

- Rust, pinned by `rust-toolchain.toml` (it also installs the
  `wasm32-wasip2` target).
- PostgreSQL for server and runtime state.
- Valkey (or Redis).

`dev/README.md` describes a Docker Compose stack for these dependencies.

### Start The Server

```bash
./start.sh            # ./start.sh help lists the settings
```

`start.sh` builds and runs `runtara-server` and its runner, `runtara-executor`
(workflows never run in the server), generating the key that wraps seal's keys
once into `.data/seal-wrapping.key` and the server's and the runner's
certificates once into `.data/pki`. It needs the components:
`scripts/build-agent-components.sh` first. The runner's sandbox needs Linux;
elsewhere its runs are plain processes, for development only. Connection secrets are held
by seal alone (see `docs/seal.md`); with seal in the server's own process,
that key is required. To run the two directly:

```bash
cargo run -p runtara-executor -- init-pki --server-dir pki/server --executor-dir pki/executor

RUNTARA_EXECUTOR_SERVER_URL=https://127.0.0.1:7444 RUNTARA_EXECUTOR_TLS_DIR=pki/executor \
RUNTARA_EXECUTOR_STATE_DIR=.data/executor cargo run -p runtara-executor --release &

export RUNTARA_DATABASE_URL=postgres://localhost/runtara
export VALKEY_HOST=localhost
# Keep this key: secrets sealed under a lost key cannot be recovered.
export RUNTARA_SEAL_WRAPPING_KEY="$(openssl rand -base64 32)"
export RUNTARA_EXECUTOR_TLS_DIR=pki/server
export RUNTARA_RUN_CHANNEL_LISTEN=127.0.0.1:7444 RUNTARA_RUN_CHANNEL_ENDPOINT=https://127.0.0.1:7444
cargo run -p runtara-server --release
```

The API listens on port `7001`. Valkey supports auth (`VALKEY_USER` /
`VALKEY_PASSWORD`) and TLS (`VALKEY_TLS=1`, with `VALKEY_TLS_CA_CERT` for a
self-signed certificate).

To give a tenant an object model, enter its PostgreSQL connection with
sealed `postgres` connections (via the Connections API).

### Images And Releases

Each release publishes a multi-arch server image, `ghcr.io/runtarahq/runtara`
(tags `:X.Y.Z`, `:latest`, a rolling `:dev` and each build's `:<commit12>`), and a native bundle:

```bash
curl -fsSL https://github.com/runtarahq/runtara/releases/latest/download/install.sh | sh
```

The server and its console are released together, at one version, by
promoting a build of main unchanged: every push to main is built once and
kept under its commit, and a release `vX.Y.Z` is such a build's files and
image, tagged with the version. A build reports the version it was deployed
as (`RUNTARA_VERSION`), and a build from main `build-<commit12>`.

The image holds `runtara-server` with its toolchain and agent components;
supply PostgreSQL, Valkey, and configuration through the environment, using
`docker-compose.yml` as the reference. State is written under `/data`. Run
the console image (`ghcr.io/runtarahq/runtara-frontend`) beside it with
`RUNTARA_UI_API_BASE_URL` pointing at the server, and list the console's
origin in the server's `CORS_ALLOWED_ORIGINS` and `RUNTARA_UI_PUBLIC_URL`.
The native install is headless: the API and MCP only.

## Build And Test

```bash
cargo build
cargo test                        # runtara-server only (the default member)
cargo test -p runtara-workflows   # one crate
scripts/build-agent-components.sh # agent .wasm components
./e2e/run_all.sh                  # a selected end-to-end suite
```

`.github/workflows/ci.yml` is the authoritative build and lint matrix; some
integration tests need feature flags and test databases.

## Workflow DSL

A workflow is Lisp (DSL 4.0) source: a `config` declaring its name, inputs
and outputs, and a `run` function whose value is the workflow's output. A
minimal one:

```lisp
(ns workflow.simple-passthrough
  (:require [runtara.core :as wf]))

(def config
  {:name "Simple Passthrough"
   :description "A simple workflow that passes input directly to output"
   :inputs {:input {:type :object}}})

(defn run [data]
  {:result (:input data)})
```

The live JSON Schema is served at `GET /api/runtime/specs/dsl`. See also
`crates/runtara-dsl/README.md`, `crates/runtara-workflows/README.md`, and the
workflows in `examples/workflows`.

## Repository Layout

| Path | Contents |
| --- | --- |
| `crates/runtara-server` | The server: HTTP API, auth, MCP, workers, OpenAPI; runs as API, engine, intake, or all |
| `crates/runtara-core` | Durable execution: instances, checkpoints, signals, events, sleep |
| `crates/runtara-environment` | Image and instance lifecycle, runners, wake scheduling |
| `crates/runtara-run`, `runtara-executor`, `runtara-runner-executor` | Running workflows outside the server, one sandboxed process per run |
| `crates/runtara-dsl` | Workflow schema and step metadata |
| `crates/runtara-workflows` | Workflow validation and compilation |
| `crates/runtara-lisp-component` | Guest-side workflow runtime module |
| `crates/runtara-component-host` | The server's side of the workflow API runs reach |
| `crates/runtara-wit` | All WIT contracts |
| `crates/agents/runtara-agent-*` | Workflow agents, one component crate each |
| `crates/runtara-connections` | Connections, OAuth, sealed credentials, rate limiting |
| `crates/runtara-database` | Bounded per-tenant PostgreSQL pool and `/v1/database` SQL execution |
| `crates/runtara-tenant-scope` | Tenant scoping for database work |
| `crates/runtara-validation-wasm` | Workflow validation for the browser console |
| `examples` | Example workflows and the seeding script |
| `e2e` | End-to-end tests |
| `dev` | Development dependencies stack |
| `scripts` | Install, build, and role-provisioning scripts |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), [CLA.md](CLA.md), and
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). Report vulnerabilities as described
in [SECURITY.md](SECURITY.md).

## License

Licensed under `AGPL-3.0-or-later`; see [LICENSING.md](LICENSING.md) for
details and commercial licensing. Contact `hello@syncmyorders.com`.

Copyright (C) 2025 SyncMyOrders Sp. z o.o.
