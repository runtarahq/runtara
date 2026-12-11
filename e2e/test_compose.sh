#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Self-hosted runtara as its compose files bring it up, using published GHCR
# images (ghcr.io/runtarahq/runtara, runtara-frontend, and seal): the default
# stack, with docker-compose.executor.yml (cold and warm), and the split-roles
# stack with seal and executors. Each must come up healthy, serve the console,
# take this checkout's examples (examples/seed.py), and run the conditional
# example to its output; stacks with executors must place guests on an executor.
#
#   RUNTARA_IMAGE_TAG=dev e2e/test_compose.sh
#   RUNTARA_IMAGE_TAG=0.5.0 e2e/test_compose.sh
#
# All Runtara images are pulled from GHCR (no local build). Defaults:
#   RUNTARA_IMAGE_TAG   = latest
#   RUNTARA_CONSOLE_TAG = dev when RUNTARA_IMAGE_TAG is dev or a 12-char commit,
#                         else RUNTARA_IMAGE_TAG
#   RUNTARA_SEAL_TAG    = main
#
# Needs docker with compose, curl and python3. Each stack is removed,
# volumes and all, when its check ends.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
tag=${RUNTARA_IMAGE_TAG:-latest}
if [ -n "${RUNTARA_CONSOLE_TAG:-}" ]; then
    console_tag="${RUNTARA_CONSOLE_TAG}"
elif [ "${tag}" = "dev" ] || [[ "${tag}" =~ ^[0-9a-f]{12}$ ]]; then
    console_tag="dev"
else
    console_tag="${tag}"
fi
seal_tag=${RUNTARA_SEAL_TAG:-main}

export RUNTARA_IMAGE_TAG="${tag}"
export RUNTARA_CONSOLE_TAG="${console_tag}"
export RUNTARA_SEAL_TAG="${seal_tag}"

pull_ghcr() {
    local image=$1
    echo "==> pulling ${image}"
    docker pull "${image}" >/dev/null
    local digest
    digest=$(docker image inspect --format '{{if .RepoDigests}}{{index .RepoDigests 0}}{{end}}' "${image}")
    echo "    ${digest:-${image}}"
}

pull_ghcr "ghcr.io/runtarahq/runtara:${tag}"
pull_ghcr "ghcr.io/runtarahq/runtara-frontend:${console_tag}"
pull_ghcr "ghcr.io/runtarahq/seal:${seal_tag}"

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }

# json PATH: the value at a dotted PATH of the JSON on stdin.
json() { python3 -c 'import json,sys; v=json.load(sys.stdin)
for k in sys.argv[1].split("."): v=v[k]
print(v if not isinstance(v,(dict,list)) else json.dumps(v))' "$1"; }

stack=""
cleanup() {
    if [ -n "${stack}" ]; then
        docker compose "${files[@]}" logs --no-color > "${root}/target/compose-${stack}.log" 2>&1 || true
        docker compose "${files[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

check() {
    stack=$1; shift
    files=(--env-file /dev/null --project-directory "${root}" "$@")
    export COMPOSE_PROJECT_NAME="runtara-compose-e2e-${stack}"
    export RUNTARA_PORT RUNTARA_API_PORT
    RUNTARA_PORT=$(free_port)
    RUNTARA_API_PORT=$(free_port)
    mkdir -p "${root}/target"
    echo "==> ${stack}: up"
    # Every service but the stack's own seeder, a one-shot `--wait` would
    # count as failed once it exits: this check seeds this checkout's
    # examples itself.
    local services
    services=$(docker compose "${files[@]}" config --services | grep -vx seeder)
    # shellcheck disable=SC2086
    docker compose "${files[@]}" pull --quiet ${services}
    # shellcheck disable=SC2086
    docker compose "${files[@]}" up -d --pull never --wait --wait-timeout 300 ${services}

    local console_ok=0
    for _ in $(seq 1 15); do
        if curl -fsS "http://127.0.0.1:${RUNTARA_PORT}/healthz" >/dev/null; then
            console_ok=1
            break
        fi
        sleep 1
    done
    [ "${console_ok}" = 1 ] || { echo "${stack}: console did not answer /healthz" >&2; exit 1; }

    local api="http://127.0.0.1:${RUNTARA_API_PORT}/api/runtime"
    echo "==> ${stack}: seeding this checkout's examples"
    local seeded
    seeded=$(EXAMPLES_DIR="${root}/examples" RUNTARA_API_BASE="http://127.0.0.1:${RUNTARA_API_PORT}" \
        python3 "${root}/examples/seed.py")
    echo "${seeded}"
    local workflow
    workflow=$(echo "${seeded}" | sed -nE 's/.*done: Example: Conditional branching \(id=([^,]+),.*/\1/p')
    [ -n "${workflow}" ] || { echo "${stack}: the conditional example was not seeded" >&2; exit 1; }

    echo "==> ${stack}: running it"
    local instance status="" outputs=""
    instance=$(curl -fsS -X POST -H 'content-type: application/json' \
        -d '{"inputs":{"data":{"amount":150}}}' "${api}/workflows/${workflow}/execute" | json data.instanceId)
    for _ in $(seq 1 120); do
        status=$(curl -fsS "${api}/workflows/instances/${instance}" | json data.status)
        case "${status}" in completed|failed|cancelled) break ;; esac
        sleep 1
    done
    outputs=$(curl -fsS "${api}/workflows/instances/${instance}" | json data.outputs)
    echo "${stack}: ${status} ${outputs}"
    [ "${status}" = completed ] || { echo "${stack}: the run ended ${status}" >&2; exit 1; }
    [ "$(echo "${outputs}" | json tier)" = high ] || { echo "${stack}: wrong output" >&2; exit 1; }

    if echo "${services}" | grep -qx executor; then
        local placed
        placed=$(docker compose "${files[@]}" logs --no-color executor 2>&1 | grep -c "run placed" || true)
        [ "${placed}" -gt 0 ] || { echo "${stack}: no run was placed on the executor" >&2; exit 1; }
        echo "${stack}: ${placed} guests (compiles, validations, the run) were placed on the executor"
    fi
    cleanup
    stack=""
}

check default -f "${root}/docker-compose.yml"
check executor -f "${root}/docker-compose.yml" -f "${root}/docker-compose.executor.yml"
# The same, with warm compilers and workflows offered ahead of their first
# run, which must leave the same workflow running to the same output.
RUNTARA_EXECUTOR_WARM_COMPILERS=true RUNTARA_EXECUTOR_PREWARM=true \
    check executor-warm -f "${root}/docker-compose.yml" -f "${root}/docker-compose.executor.yml"
# Split roles (api, engine, intake) with dedicated seal processes and executors.
check roles-split -f "${root}/docker-compose.yml" -f "${root}/docker-compose.seal.yml" \
    -f "${root}/docker-compose.executor.yml" -f "${root}/docker-compose.roles.yml"
echo "==> self-hosted compose: every stack runs workflows"
