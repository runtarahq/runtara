# Runtara example workflows

A small set of workflows showcasing core control-flow features. They are
**not** part of the server image — they are seeded into a running instance on
demand by the evaluation stack (`docker-compose.yml` at the repo root), or by
running `seed.py` directly.

| File | Feature | Try it with |
| --- | --- | --- |
| `workflows/01-conditional.rt` | `if` — each branch returns its own output | `{ "amount": 150 }` |
| `workflows/02-error-handling.rt` | `wf/try` — recover instead of failing | `{}` |
| `workflows/03-split.rt` | A split: `map-indexed` over an effectful function — iterate an array, collect per-item results | `{ "items": ["a","b","c"] }` |
| `workflows/04-while.rt` | `loop`/`recur` — a durable loop on the iteration index | `{ "target": 3 }` |
| `workflows/05-api-call.rt` | An agent call (`http/http-request`) — call a public REST API | `{}` |

Each file is a workflow's Lisp (DSL 4.0) source: a `config` declaring its
name, inputs and outputs, and a `run` function whose value is the output.
`index.json` is the manifest `seed.py` reads to find the workflow files.

`integrations/` holds chat platform adapters, each a pair of workflows and
an install script: [`integrations/slack`](integrations/slack/README.md). They
need a connection and a workflow to answer, so they are not seeded.

## Seeding

### Via the evaluation stack (opt-in)

The root `docker-compose.yml` includes a `seeder` service that runs only when
`FETCH_EXAMPLES=yes`. It fetches `seed.py` + these workflow files from GitHub
and installs them into the running server:

```bash
FETCH_EXAMPLES=yes docker compose up
```

Pin a specific ref with `EXAMPLES_REF` (default `main`).

### Manually

`seed.py` is stdlib-only (no pip install). Point it at a running server and
either a local copy of this directory or a base URL:

```bash
# from a local checkout
EXAMPLES_DIR=./examples RUNTARA_API_BASE=http://127.0.0.1:7001 python3 examples/seed.py

# or fetch from a URL
EXAMPLES_BASE_URL=https://raw.githubusercontent.com/runtarahq/runtara/main/examples \
  RUNTARA_API_BASE=http://127.0.0.1:7001 python3 examples/seed.py
```

For each workflow `seed.py` does: create → store the source → compile
(blocking) → set current version. It names the workflow from the source's
`config` `:name`. It is idempotent — a workflow whose name already exists is
skipped.

## Adding an example

1. Add `workflows/NN-name.rt`: an `(ns workflow.<name> ...)` form, a
   `config` with a unique `:name`, a `:description`, and `:inputs` for every
   input `run` reads, and `(defn run [data] ...)`.
2. Add the filename to `index.json`.
