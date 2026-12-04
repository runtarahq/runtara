#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Self-hosted runtara as its compose files bring it up, from an image built
# from this checkout: the default stack, then the default stack with
# docker-compose.executor.yml, and that again with warm compilers and
# prewarm on. Each must come up healthy, take this
# checkout's examples (examples/seed.py), and run the conditional example to
# its output; with executors, the run must be placed on an executor.
#
#   RUNTARA_IMAGE_TAG=local e2e/test_compose.sh
#
# The image ghcr.io/runtarahq/runtara:$RUNTARA_IMAGE_TAG must be present
# locally (scripts/build-bundle.sh, then docker/Dockerfile over the
# extracted bundle, as the release does). The other images are pulled.
# Needs docker with compose, curl and python3. Each stack is removed,
# volumes and all, when its check ends.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
tag=${RUNTARA_IMAGE_TAG:?the tag of a locally built ghcr.io/runtarahq/runtara image}
docker image inspect "ghcr.io/runtarahq/runtara:${tag}" >/dev/null \
    || { echo "ghcr.io/runtarahq/runtara:${tag} is not here: build it first" >&2; exit 2; }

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
    files=(--project-directory "${root}" "$@")
    export COMPOSE_PROJECT_NAME="runtara-compose-e2e-${stack}"
    export RUNTARA_IMAGE_TAG="${tag}"
    export RUNTARA_PORT RUNTARA_API_PORT
    RUNTARA_PORT=$(free_port)
    RUNTARA_API_PORT=$(free_port)
    mkdir -p "${root}/target"
    echo "==> ${stack}: up"
    docker compose "${files[@]}" pull --ignore-pull-failures --quiet >/dev/null 2>&1 || true
    # Every service but the stack's own seeder, a one-shot `--wait` would
    # count as failed once it exits: this check seeds this checkout's
    # examples itself.
    local services
    services=$(docker compose "${files[@]}" config --services | grep -vx seeder)
    # shellcheck disable=SC2086
    docker compose "${files[@]}" up -d --pull never --wait --wait-timeout 300 ${services}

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

    if [ "${stack}" != default ]; then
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
echo "==> self-hosted compose: every stack runs workflows"
