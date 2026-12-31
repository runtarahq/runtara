# runtara-runner-process

A [runtara](https://github.com/runtarahq/runtara) runner that runs each
workflow in a sandboxed process of its own.

Every run is a `runtara-run` process. Before it reads anything it sandboxes
itself with seccomp and Landlock: it can open no file, make no socket, start
no program and signal no other process. Its workflow API calls come out over a
socket pair, and the runner relays them to the server's run channel with the
launch's credential, which the process never sees. A guest that escapes
Wasmtime finds nothing to take and nowhere to go. The kernel is still shared,
so this is defence in depth, not the boundary a virtual machine is.

The runner speaks runtara's executor protocol. It tells each server it is
here, takes the runs placed with it over mutual TLS, and serves only the
tenants its server's placement groups give it.

After a run ends it keeps what the guest wrote to standard error, for its
server to read (`GET /v1/runs/{id}/stderr`).

## Run it

It needs `runtara-run` from the same runtara revision, beside it or named by
`RUNTARA_EXECUTOR_RUN_BIN`, and Linux with Landlock (ABI 1 or later) for the
sandbox.

```sh
runtara-executor init-pki --server-dir pki/server --executor-dir pki/executor   # once, from runtara

RUNTARA_EXECUTOR_SERVER_URL=https://runtara:7444 \
RUNTARA_EXECUTOR_TLS_DIR=pki/executor \
RUNTARA_EXECUTOR_STATE_DIR=/var/lib/runtara-runner \
RUNTARA_EXECUTOR_NAME=runner-1 \
    runtara-runner-process
```

| Variable | Meaning |
|---|---|
| `RUNTARA_EXECUTOR_SERVER_URL` | The server's run channel, `https://host:port`; several comma-separated |
| `RUNTARA_EXECUTOR_TLS_DIR` | `ca.pem`, `tls.pem` and `tls.key`: the executor's certificate |
| `RUNTARA_EXECUTOR_STATE_DIR` | Where compiled workflows are kept |
| `RUNTARA_EXECUTOR_LISTEN` | Where the server connects (default `0.0.0.0:7443`) |
| `RUNTARA_EXECUTOR_ADVERTISE_URL` | Where the server reaches it, when not where its calls come from |
| `RUNTARA_EXECUTOR_MAX_RUNS` | Runs at once (default 16) |
| `RUNTARA_EXECUTOR_NAME` | Its name in the server's placement groups; unset, it serves every tenant in no group |
| `RUNTARA_EXECUTOR_PULL` | `true`: it asks each server for its calls instead of listening for them, for a runner nothing can connect to (behind NAT, or a firewall that admits nothing in) |
| `RUNTARA_EXECUTOR_RUN_BIN` | The `runtara-run` to start (default: beside this binary) |
| `RUNTARA_EXECUTOR_NO_LANDLOCK` | `true` on a kernel without Landlock; seccomp still applies |
| `RUNTARA_EXECUTOR_UNSANDBOXED` | `true` runs without any sandbox: development only |

The image `ghcr.io/runtarahq/runtara-runner-process` carries both binaries.

## Install

Ready to run on Linux x86-64 (glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+), no
compile needed:
- every push to main: `runtara-runner-process-<commit12>.tar.gz` on the rolling `dev`
  pre-release;
- every tag `vX.Y.Z`: the release `vX.Y.Z`, `runtara-runner-process-X.Y.Z.tar.gz`.

Each has its `.sha256` and holds
the runner and the `runtara-run` it starts, built from the same runtara, with
`SHA256SUMS`.

```sh
gh release download dev -R runtarahq/runtara-runner-process -p 'runtara-runner-process-*.tar.gz*'
sha256sum --check runtara-runner-process-*.tar.gz.sha256
tar -xzf runtara-runner-process-*.tar.gz
```

## Build

```sh
cargo build --release
docker build -t runtara-runner-process .   # with runtara-run from RUNTARA_REF
```

runtara is pinned by commit in `revisions.env` and `Cargo.toml`.

## License

AGPL-3.0-or-later, as runtara.
