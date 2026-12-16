#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Sourced by an e2e script once it has set RUNTARA_SERVER_BIN: points
# RUNTARA_SERVER_BIN at a wrapper that runs the server with a runner of its
# own. runtara runs workflows only on runners (docs/runner-only.md), so every
# server a script starts that runs workflows (no RUNTARA_ROLE, or engine)
# gets a runtara-executor beside it: started with the
# server, on free ports, with the deployment's certificates made once per
# script, and stopped when the server stops. A script that starts and stops
# its server several times gets a runner each time.
#
# Builds runtara-executor and runtara-run (debug) when they are not there.
# A script run from another that already gave its servers runners (a suite
# that test_executor_runner.sh runs) keeps the wrapper it was given.

if [ -z "${RUNTARA_E2E_RUNNER_WRAPPED:-}" ]; then
    _runner_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
    _runner_target="${CARGO_TARGET_DIR:-${_runner_root}/target}"
    _runner_server="${RUNTARA_SERVER_BIN:-${_runner_target}/debug/runtara-server}"
    _runner_dir="$(mktemp -d -t runtara_e2e_runner_XXXXXX)"

    if [ ! -x "${_runner_target}/debug/runtara-executor" ] || [ ! -x "${_runner_target}/debug/runtara-run" ] \
        || [ ! -x "${_runner_server}" ]; then
        echo "Building runtara-server, runtara-executor and runtara-run for the e2e runner..." >&2
        (cd "${_runner_root}" && SQLX_OFFLINE="${SQLX_OFFLINE:-true}" \
            cargo build -p runtara-server -p runtara-executor -p runtara-run >&2)
    fi
    "${_runner_target}/debug/runtara-executor" init-pki \
        --server-dir "${_runner_dir}/pki-server" --executor-dir "${_runner_dir}/pki-executor" >/dev/null

    # Only Linux has the sandbox; elsewhere the runs are plain processes.
    _runner_unsandboxed=false
    [ "$(uname -s)" = "Linux" ] || _runner_unsandboxed=true

    cat > "${_runner_dir}/runtara-server" <<WRAP
#!/bin/bash
# A script may start the server with env -i: the tools below need a PATH.
PATH="/usr/local/bin:/usr/bin:/bin\${PATH:+:\${PATH}}"
# runtara-server with a runtara-executor of its own (e2e/lib/runner.sh).
# The API and intake roles run nothing, and refuse a runner's settings.
case "\${RUNTARA_ROLE:-}" in api|intake) exec "${_runner_server}" "\$@" ;; esac
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
channel=\$(free_port); listen=\$(free_port)
state=\$(mktemp -d "${_runner_dir}/executor-XXXXXX")
RUNTARA_EXECUTOR_LISTEN="127.0.0.1:\${listen}" \\
RUNTARA_EXECUTOR_SERVER_URL="https://127.0.0.1:\${channel}" \\
RUNTARA_EXECUTOR_TLS_DIR="${_runner_dir}/pki-executor" \\
RUNTARA_EXECUTOR_STATE_DIR="\${state}" \\
RUNTARA_EXECUTOR_UNSANDBOXED="${_runner_unsandboxed}" \\
RUNTARA_EXECUTOR_NO_LANDLOCK="\${RUNTARA_EXECUTOR_NO_LANDLOCK:-false}" \\
RUNTARA_EXECUTOR_RUN_BIN="${_runner_target}/debug/runtara-run" \\
RUST_LOG=info \\
    "${_runner_target}/debug/runtara-executor" >>"${_runner_dir}/executor.log" 2>&1 &
executor=\$!
RUNTARA_EXECUTOR_TLS_DIR="${_runner_dir}/pki-server" \\
RUNTARA_RUN_CHANNEL_LISTEN="127.0.0.1:\${channel}" \\
RUNTARA_RUN_CHANNEL_ENDPOINT="https://127.0.0.1:\${channel}" \\
    "${_runner_server}" "\$@" &
server=\$!
stop() { kill -"\$1" "\${server}" 2>/dev/null; }
trap 'stop TERM' TERM; trap 'stop INT' INT
wait "\${server}"; status=\$?
# A signal interrupts the first wait: wait again for the server's own end.
while kill -0 "\${server}" 2>/dev/null; do wait "\${server}"; status=\$?; done
kill "\${executor}" 2>/dev/null; wait "\${executor}" 2>/dev/null
exit "\${status}"
WRAP
    chmod +x "${_runner_dir}/runtara-server"
    # The real server, for a script that finds what is built beside it.
    RUNTARA_E2E_SERVER_BIN="${_runner_server}"
    RUNTARA_SERVER_BIN="${_runner_dir}/runtara-server"
    export RUNTARA_E2E_RUNNER_WRAPPED=1 RUNTARA_E2E_RUNNER_LOG="${_runner_dir}/executor.log"
    unset _runner_root _runner_target _runner_server _runner_unsandboxed
fi

# SIGKILL a server started through the wrapper above, as a crashed host loses
# it: the runtara-server, its runtara-executor and their runs die with it.
# SIGKILL reaches only the process it is sent to, and the wrapper cannot pass
# it on, so a bare `kill -9` of the wrapper's pid leaves the real server
# running (still holding its engine membership). The tree is killed deepest
# first, then the wrapper.
kill_server_hard() {
    local pid="$1" child
    [ -n "${pid}" ] || return 0
    for child in $(pgrep -P "${pid}" 2>/dev/null); do
        kill_server_hard "${child}"
    done
    kill -9 "${pid}" 2>/dev/null || true
}
