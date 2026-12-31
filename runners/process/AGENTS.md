# runtara-runner-process agent guide

A runtara runner: each workflow run is a `runtara-run` process of its own,
sandboxed by seccomp and Landlock. It is runtara's runner SDK
(`runtara-runner-sdk`) with runtara's process launcher
(`runtara_executor::ProcessLauncher`), released as its own binary and image.

## Rules

- Upstream first. Anything another runner or runtara itself would use (the
  protocol, registration, the run channel, placement groups, the launcher)
  lands in runtarahq/runtara by pull request. This repository holds the
  binary, its packaging, its CI and its documentation, and nothing runtara
  would want.
- runtara is pinned by commit: `revisions.env` (`RUNTARA_REF`) and the `rev`s
  in `Cargo.toml` are the same commit, on runtara's `main`. Change both in one
  pull request.
- Credentials never enter WASM, nor the guest's process: the launch's
  credential stays in the runner, which relays the guest's workflow API calls.
- Never print, log or commit credential values.
- This repository is public. Its CI runs on GitHub-hosted runners only, never
  on self-hosted ones, which would run forks' pull requests.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo build --release`
- `e2e/test_with_runtara.sh`: runtara's own executor end-to-end suites
  (`e2e/test_executor_runner.sh` at `RUNTARA_REF`), with this runner in the
  executor's place. Needs Linux with Landlock for the sandbox, Postgres and
  docker, as runtara's suites do.
