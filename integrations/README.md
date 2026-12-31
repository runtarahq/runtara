# Runtara Integrations

Runtara's integrations, built apart from runtara itself: the agents that call
vendors' APIs, the connection types they connect with, and the agents of data
functions the workflow language does not have (JSON, regex, encodings, CSV,
XML, spreadsheets, archives, hashing). Everything here
builds into one archive of WebAssembly components and declarations, which a
runtara build carries in its components directory. Nothing here is compiled
into runtara.

## Layout

```
Cargo.toml                 workspace; the runtara crates are ../runtara (path)
RUNTARA_REV                the runtara commit everything here is built against
rust-toolchain.toml        runtara's toolchain (wasm32-wasip2)
agents/runtara-agent-<id>/ one agent each; the directory name is the agent id
connections/<id>/          one connection type each; the directory name is its integration id
  connection.json          its declaration (runtara-dsl `declared_connection`)
  samples.json             parameters it was proven on
  conformance.json         what the compiled type did with them (the proof)
  hook/                    its hooks, if it has any: crate runtara-connection-<id>
sdk/runtara-connection-hook/  writing a connection type's hooks
tools/emit-meta/           writes runtara_agent_<id>.meta.json from each agent's agent_info()
tools/conformance/         holds every declaration to its conformance.json
tools/dev/                 runtara-dev: a type and its agent against the vendor, no server
scripts/build.sh           builds everything and packs the archive
scripts/package.py         writes manifest.json and the reproducible tarball
scripts/dev-components.sh  stages runtara's components and these for runtara-dev
```

## Build

With runtara checked out beside this repository at `RUNTARA_REV`:

```bash
cargo test --workspace      # agents, hooks, and every connection type's conformance
scripts/build.sh            # → dist/runtara-integrations-<version>.tar.gz (+ .sha256)
```

CI checks both repositories out side by side the same way.

## Archive

```
manifest.json
runtara_agent_<id>.wasm, runtara_agent_<id>.meta.json         each agent
runtara_connection_<id>.meta.json                             each connection type's declaration
runtara_connection_<id>.wasm                                  its hooks, if it has any
```

These are the names a runtara server loads, so the extracted archive merged
into a components directory needs no renaming. `manifest.json` records the
archive's version and commit, the agent interface (`agentWit`) and hook API
(`hookApi`) it speaks, the runtara commit it was built against, and each
file's sha256. Entries are sorted and timestamps zeroed: the same inputs give
the same archive.

Every push to `main` is built once and kept on the rolling `dev`
pre-release as `runtara-integrations-<commit12>.tar.gz`. runtara pins the
archive it ships (its `INTEGRATIONS` file: version and sha256) and merges it
into its bundle and image.

## Connection types

A connection type here is a **declaration**: its fields, where each secret
may go and how it is attached, or that seal signs each request with it, as
with an Azure storage account key (runtara derives the secret's seal policy
from that), its base URL and headers, its token request or OAuth flow, its named
endpoints, its request allow-list, its rate limit and its webhook check.
Everything in it is data that runtara's own code evaluates; nothing in it can
name a destination a connection's parameters could move. The vocabulary is
documented in runtara's `crates/runtara-dsl/src/declared_connection.rs`.

What only code can do (finding which account an OAuth authorization is for)
is a **hook**: a WASI command in `connections/<id>/hook`, built as
`runtara_connection_<id>.wasm`, which the engine runs on a runner as a guest
of its own during the OAuth callback. It reads its input, may ask the
provider as the connection (seal attaches the fresh token; the hook never
sees it), and hands back the fields the declaration says it writes. See
`sdk/runtara-connection-hook`. Xero, FreshBooks and Zoho CRM have hooks.

### Conformance

The types here were compiled into runtara before. Stored connections keep
their sealed secrets only while each secret's seal policy is byte for byte
what it was, so each declaration was proven against the compiled type with
runtara's tool, sample for sample:

```bash
# in ../runtara
cargo run -q -p runtara-connections --features test-util --example connection_conformance -- skeleton <id>
cargo run -q -p runtara-connections --features test-util --example connection_conformance -- golden ../runtara-integrations/connections/<id>
cargo run -q -p runtara-connections --features test-util --example connection_conformance -- check ../runtara-integrations/connections/<id>
```

`conformance.json` keeps what the compiled type did, and
`tools/conformance` holds every declaration to it on every test run. Where a
declaration is deliberately stricter than the compiled type was, the
parameters are under `accepted` in `samples.json`, each with why.

### Adding a connection type

1. Write `connections/<id>/connection.json`. Its integration id must not be
   one runtara compiles.
2. Add `samples.json` covering every branch, and record `conformance.json`
   from the declaration (for a new type there is no compiled one to prove it
   against: the file is what the type does, reviewed as such).
3. If it needs a hook, add `connections/<id>/hook` (bin
   `runtara_connection_<id>`) and declare `"hooks": {"api": 1, ...}`.

## Agents

Each agent is a crate `runtara-agent-<id>` under `agents/<id>`, exporting
`runtara:agent@1.0.0`. Add it to `tools/emit-meta`'s `agents()` (the build
refuses an agent without metadata). Agents generated from a vendor's OpenAPI
spec are made with runtara's `scripts/connector_gen` from the crate's
`connector.yaml`; CI checks they are what it makes of them.

To try an agent against its vendor, with a connection sealed as runtara
seals it and no server, use `runtara-dev` (`tools/dev/README.md`).

## Bumping runtara

Change `RUNTARA_REV` to the runtara commit, check `../runtara` out at it, and
run `cargo test --workspace`. A change to runtara that changes an agent's
interface, the declaration vocabulary or the hook API is made in both
repositories together.

## License

AGPL-3.0-or-later.
