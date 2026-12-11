# runtara-component-host

[![Crates.io](https://img.shields.io/crates/v/runtara-component-host.svg)](https://crates.io/crates/runtara-component-host)
[![Docs.rs](https://docs.rs/runtara-component-host/badge.svg)](https://docs.rs/runtara-component-host)

The server's side of Runtara's workflow API. No workflow or agent runs in the
process that uses this crate: every guest runs on a runner (`runtara-run`, a
sandboxed process per run, or a VM), and reaches the platform only through the
workflow API over the run channel. This crate is what answers it.

- `api_launches`: the `/v1` backend a run's calls reach, one launch per
  placed run, each answered only to its launch's credential.
- `run_channel`: the credentials a run is placed with.
- The host-service traits the server implements: control (`control_host`),
  instance waits, run state, operation scope, connections
  (`connection_resolver_host`), database, outbound HTTP, presign.
- `dry_run`: the host of a dry run, its agent calls answered from mocks.
- `invoke`: how a run that ran elsewhere ended (`remote_invoke_result`).
- `agent_metadata`: what agents say of themselves (`.meta.json`), read without
  loading any component.
- `lifecycle`, `workflow_manifest`, `lisp_module`: what the host reads of a
  compiled workflow (its entry, step and site descriptions).

## Security posture

A guest has no network but the workflow API. Its HTTP goes through
`POST /v1/http`, with explicit connection IDs or public URLs, raw body bytes,
bounded responses and the run's active deadline. `OutboundHttpHost` receives
tenant and instance identity from the launch, never from the guest; guest
headers and environment cannot override it. Missing services fail explicitly.

The server supplies credential resolution, OAuth refresh, request signing,
connection ownership, destination checks, mTLS, presigning (via seal), and rate
limiting. No guest receives stored credentials.

Rebuild host, agent and workflow artifacts together: every runtara contract
lives in `runtara-wit` and moves as one release.

## Where it slots in

`runtara-server` serves `ApiLaunches` behind the run channel
(`runtara-runner-executor`), with its native services installed through the
runner's `HostServices`. Agent tests, REPL evaluations and dry runs are placed
on a runner like any run (`runtara-test-runner` does the same for tests).
