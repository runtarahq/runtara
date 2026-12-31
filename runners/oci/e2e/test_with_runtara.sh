#!/usr/bin/env bash
# runtara's own executor end-to-end suites (its e2e/test_executor_runner.sh)
# with this runner in the executor's place: every workflow runs in a
# container of its own. Run as a user other than root, it starts rootless
# containers (runc), so nothing here needs root; OCI_RUNTIME=runsc does.
#
#   e2e/test_with_runtara.sh RUNTARA_CHECKOUT [suite ...]
#
# RUNTARA_CHECKOUT is runtara at RUNTARA_REF (revisions.env). OCI_RUNTIME
# picks runc (default) or runsc. Needs what runtara's suites need: Postgres
# (POSTGRES_PASSWORD or PGPASSWORD), docker, and the agent components, which
# this builds there first.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
runtara=$(cd "${1:?usage: $0 RUNTARA_CHECKOUT [suite ...]}" && pwd)
shift
. "${here}/revisions.env"
actual=$(git -C "${runtara}" rev-parse HEAD)
[ "${actual}" = "${RUNTARA_REF}" ] || {
    echo "runtara at ${runtara} is ${actual}, not RUNTARA_REF ${RUNTARA_REF}" >&2
    exit 2
}
(cd "${here}" && cargo build --locked)
(cd "${runtara}" && RUNTARA_NO_INSTALL_TOOLS=1 scripts/build-agent-components.sh >&2)
RUNTARA_RUNNER_OCI_RUNTIME="${OCI_RUNTIME:-runc}" \
EXECUTOR_BIN="${here}/target/debug/runtara-runner-oci" \
    "${runtara}/e2e/test_executor_runner.sh" "$@"
