# runtara-runner-oci agent guide

A runtara runner: each workflow run is `runtara-run` inside an OCI container
of its own (`runc`, or gVisor's `runsc`). It is runtara's runner SDK
(`runtara-runner-sdk`) with an OCI launcher (`src/launcher.rs`).

## Rules

- Upstream first. Anything another runner or runtara itself would use (the
  protocol, registration, the run channel, placement groups, runtara-run's
  contract) lands in runtarahq/runtara by pull request. This repository holds
  the OCI launcher, the binary, its packaging, CI and documentation.
- runtara is pinned by commit: `revisions.env` (`RUNTARA_REF`) and the `rev`s
  in `Cargo.toml` are the same commit. Change both in one pull request.
- Credentials never enter WASM, nor the container: the launch's credential
  stays in the runner, which relays the guest's workflow API calls.
- A container gets no more than its run needs: read-only root, no network
  interface but loopback, no capabilities, an unprivileged user, its own
  cgroup. Widening any of that needs a reason in the pull request.
- Never print, log or commit credential values.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --locked -- -D warnings`
- `cargo test --locked`, and with `RUNTARA_RUNNER_OCI_TEST=1` where `runc` can
  start containers: the memory limit and the network, on real containers
- `e2e/test_with_runtara.sh RUNTARA_CHECKOUT`: rootless `runc` as the user
  running it (cgroup v2 delegated by systemd), Postgres and docker, as
  runtara's suites need.
