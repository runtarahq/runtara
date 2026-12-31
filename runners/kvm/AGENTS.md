# runtara-runner-kvm agent guide

A runtara runner: each workflow run is a KVM virtual machine of its own. It
is runtara's runner SDK (`runtara-runner-sdk`) with a KVM launcher:
- `src/launcher.rs`: the shim's spec, its scope, how a run ended;
- `src/channel.rs`: the run channel each shim is given;
- `src/cache.rs`: compiled workflows, per tenant;
- `src/bin/runtara-runner-kvm-helper.rs`: the root helper, a uid per run,
  and `src/fds.rs`, how runner and helper talk.

and the sandbox it runs workflows in, built here
(`scripts/build-sandbox.sh`):
- `shim/`: one per run; its spec (`shim/src/spec.rs`) is what the runner
  and the helper write it;
- `vmm/`: `launch`, the VMM (C);
- `guest/`: `runtime.elf`, the guest runtime;
- `compile/`: compiles a workflow for the guest runtime;
- `engine/`: what `compile` and the guest runtime share.

## Rules

- Upstream first for runtara. What another runner or runtara itself would
  use goes to runtarahq/runtara, by pull request.
- The sandbox is this repository's own. It came from runtarahq/fenders
  (Apache-2.0) and is not kept in step with it: change it here, to what this
  runner needs and no more. Its files stay Apache-2.0 and say what they were
  derived from; `NOTICE` lists them.
- `compile` and `runtime.elf` load each other's output: one Wasmtime (the
  workspace's), one configuration (`engine/`). Move them together.
- Pins: `revisions.env` names runtara (`RUNTARA_REF`, the same commit as the
  `rev` in `Cargo.toml`).
- Credentials never enter WASM, the VM or the shim. A shim gets a credential
  minted for its run, on this runner's own endpoint. The launch credential
  stays in the runner.
- A guest gets no network of its own, and the sandbox has none to give it:
  the shim refuses a spec with a network field, the guest runtime reaches
  only its host origin, `launch` makes no socket and opens no host path for
  it, and the VMM's confinement allows neither. The endpoint refuses
  `/v1/run/egress`. Do not add any of it back.
- It never runs as root. Root is the helper's alone, and the helper does
  only what needs it: never a uid, a path or a sandbox the runner names, no
  network for a guest, and stops only for units it started. Keep it so, and
  keep it small. Rootless (one uid for every run) is asked for by name, for
  hosts whose runs all belong to one owner.
- Never print, log or commit credential values. The shim's spec carries the
  run's credential: it is written to the shim, never logged.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --locked`
- `scripts/build-sandbox.sh OUT`: on Linux x86-64, with the musl target
- `e2e/test_with_runtara.sh RUNTARA_CHECKOUT SANDBOX_DIR`: on Linux x86-64
  with `/dev/kvm` and a systemd user manager, with Postgres and docker as
  runtara's suites need.
