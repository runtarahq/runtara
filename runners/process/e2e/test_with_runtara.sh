#!/usr/bin/env bash
# runtara's own executor end-to-end suites (its e2e/test_executor_runner.sh)
# with this runner in the executor's place: runtara-server places every
# workflow with runtara-runner-process, which runs each in runtara-run,
# sandboxed on Linux, and relays its calls to the run channel.
#
#   e2e/test_with_runtara.sh RUNTARA_CHECKOUT [suite ...]
#
# RUNTARA_CHECKOUT is runtara at RUNTARA_REF (revisions.env). Needs what
# runtara's suites need: Postgres (POSTGRES_PASSWORD or PGPASSWORD), docker,
# and the agent components, which this builds there first.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
runtara=$(cd "${1:-${here}/../..}" && pwd)
shift || true
(cd "${here}" && cargo build --locked)
(cd "${runtara}" && RUNTARA_NO_INSTALL_TOOLS=1 scripts/build-agent-components.sh >&2)
EXECUTOR_BIN="${here}/target/debug/runtara-runner-process" \
    "${runtara}/e2e/test_executor_runner.sh" "$@"
