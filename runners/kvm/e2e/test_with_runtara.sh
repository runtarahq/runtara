#!/usr/bin/env bash
# runtara's own executor end-to-end suites (its e2e/test_executor_runner.sh)
# with this runner in the executor's place: every workflow runs in a KVM
# virtual machine of its own, rootless, as the user running this.
#
#   e2e/test_with_runtara.sh RUNTARA_CHECKOUT SANDBOX_DIR [suite ...]
#
# RUNTARA_CHECKOUT is runtara at RUNTARA_REF (revisions.env); SANDBOX_DIR
# holds the sandbox (scripts/build-sandbox.sh builds it). Needs
# /dev/kvm, a systemd user manager, and what runtara's suites need: Postgres
# (POSTGRES_PASSWORD or PGPASSWORD), docker, and the agent components, which
# this builds there first.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
runtara=$(cd "${1:-${here}/../..}" && pwd)
sandbox=$(cd "${2:?usage: $0 RUNTARA_CHECKOUT SANDBOX_DIR [suite ...]}" && pwd)
shift 2
(cd "${here}" && cargo build --locked)
# Staged fresh: runtara refuses to stage over another build's component set
# (a cached target from an earlier RUNTARA_REF). It holds only copies.
rm -rf "${CARGO_TARGET_DIR:-${runtara}/target}/agent-components"
(cd "${runtara}" && RUNTARA_NO_INSTALL_TOOLS=1 scripts/build-agent-components.sh >&2)
RUNTARA_RUNNER_KVM_ROOTLESS=true \
RUNTARA_RUNNER_KVM_SANDBOX="${sandbox}" \
EXECUTOR_BIN="${here}/target/debug/runtara-runner-kvm" \
    "${runtara}/e2e/test_executor_runner.sh" "$@"
