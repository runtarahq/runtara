#!/bin/bash
# E2E Test: workflow saves enforce one finite execution-timeout policy.
#
# This starts a local server with a deliberately smaller deployment maximum
# (300 seconds) and exercises the public save route. It proves an invalid
# `:execution-timeout-ms` in a workflow's Lisp source never becomes a stored
# workflow that could later reach the async start,
# resume, or wake paths through a narrowing conversion.
#
# Prereqs: a reachable Postgres (host psql or runtara-dev-postgres container),
# docker (an isolated Valkey) and a built runtara-server binary. A save is
# validated on a runner, so the server runs with one (e2e/lib/runner.sh).

set -euo pipefail

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'; NC='\033[0m'
step() { echo -e "${GREEN}[STEP]${NC} $1"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $1"; }
fail() { echo -e "${RED}[ERROR]${NC} $1"; exit 1; }

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# seal in runtara-server needs a key to wrap seal keys with; a throwaway one per run.
# shellcheck source=../scripts/seal-wrapping-key.sh
source "${PROJECT_ROOT}/scripts/seal-wrapping-key.sh"
ensure_seal_wrapping_key

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-smo_worker}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-GueUkDKea0CjKP4Rn5Bk0FDV}"
PG_CONTAINER="${PG_CONTAINER:-runtara-dev-postgres}"

TEST_DB="execution_timeout_e2e_${$}"
TEST_DB_RUNTIME="execution_timeout_e2e_runtime_${$}"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17790}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16390}"
VALKEY_CONTAINER=""
TEST_LOG="$(mktemp -t runtara_execution_timeout_e2e_XXXXXX)"
SERVER_PID=""
TENANT="execution_timeout_e2e"
RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
source "$(dirname "${BASH_SOURCE[0]}")/lib/runner.sh"
RUNTARA_AGENT_COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SERVER_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB}"
RUNTIME_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_RUNTIME}"
API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"

if command -v psql >/dev/null 2>&1 && PGPASSWORD="${POSTGRES_PASSWORD}" psql -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" -d postgres -c 'SELECT 1' >/dev/null 2>&1; then
    psql_quiet() { PGPASSWORD="${POSTGRES_PASSWORD}" psql -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" -tA "$@"; }
elif docker exec "${PG_CONTAINER}" true >/dev/null 2>&1; then
    warn "host psql unavailable — using docker exec ${PG_CONTAINER}"
    psql_quiet() { docker exec -e PGPASSWORD="${POSTGRES_PASSWORD}" "${PG_CONTAINER}" psql -U "${POSTGRES_USER}" -tA "$@"; }
else
    fail "no reachable psql (host psql or ${PG_CONTAINER} required)"
fi

cleanup() {
    local result=$?
    if [ -n "${SERVER_PID}" ] && kill -0 "${SERVER_PID}" 2>/dev/null; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
    fi
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB} WITH (FORCE)" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_RUNTIME} WITH (FORCE)" >/dev/null 2>&1 || true
    if [ -n "${VALKEY_CONTAINER}" ]; then
        docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    fi
    if [ "${result}" -ne 0 ]; then
        echo "--- server log tail ---"
        tail -40 "${TEST_LOG}" || true
    fi
    rm -f "${TEST_LOG}"
    exit "${result}"
}
trap cleanup EXIT

start_server() {
    RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
    RUNTARA_DATABASE_URL="${RUNTIME_DB_URL}" \
    TENANT_ID="${TENANT}" \
    SERVER_HOST=127.0.0.1 \
    SERVER_PORT="${TEST_PORT_PUBLIC}" \
    RUNTARA_AGENT_COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR}" \
    RUNTARA_MCP_SESSION_STORE=local \
    VALKEY_HOST=127.0.0.1 \
    VALKEY_PORT="${TEST_VALKEY_PORT}" \
    RUNTARA_DEFAULT_EXECUTION_TIMEOUT_SECS=120 \
    RUNTARA_MAX_EXECUTION_TIMEOUT_SECS=300 \
    AUTH_PROVIDER=local \
    OTEL_SDK_DISABLED=true \
    SQLX_OFFLINE="${SQLX_OFFLINE:-true}" \
    "${RUNTARA_SERVER_BIN}" >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!

    for _ in {1..60}; do
        if curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q '^2'; then
            return 0
        fi
        sleep 1
        kill -0 "${SERVER_PID}" 2>/dev/null || fail "server exited during boot"
    done
    fail "server did not become healthy"
}

post_status() {
    local path="$1" body="$2" response_file="$3"
    curl -sS --max-time 30 -o "${response_file}" -w '%{http_code}' \
        -X POST "${API}${path}" -H 'Content-Type: application/json' -d "${body}"
}

lisp_body() {
    jq -nc --arg src "$1" '{lispSource: $src}'
}

# A workflow that returns {:ok true}; $2 is extra config entries (an
# `:execution-timeout-ms`), spliced in as written.
base_source() {
    local name="$1" extra="$2"
    cat <<LISP
(ns workflow.${name}
  (:require [runtara.core :as wf]))

(def config
  {:name "${name}"${extra}})

(defn run [data]
  {:ok true})
LISP
}

# A timeout that is not a positive integer is refused by the parser (naming
# `:execution-timeout-ms`); one above the deployment cap by the save policy
# (naming executionTimeoutSeconds, which the milliseconds round up to).
expect_rejected() {
    local label="$1" src="$2" status
    status="$(post_status "/workflows/${WORKFLOW_ID}/update" "$(lisp_body "${src}")" "${TEST_LOG}.${label}.json")"
    [ "${status}" = "400" ] || fail "${label}: expected HTTP 400, got ${status}: $(cat "${TEST_LOG}.${label}.json")"
    jq -e '.. | strings | select(test("executionTimeoutSeconds|execution-timeout-ms"))' "${TEST_LOG}.${label}.json" >/dev/null \
        || fail "${label}: response did not identify the execution timeout: $(cat "${TEST_LOG}.${label}.json")"
    echo "  ✓ ${label} rejected at save boundary"
}

# Agent and child-workflow step timeouts (`:timeout-ms`) are cooperative guest
# deadlines (E128 was retired with #237): the save is accepted.
expect_step_timeout_accepted() {
    local label="$1" src="$2" status response
    response="$(mktemp -t runtara_execution_timeout_step_XXXXXX)"
    status="$(post_status "/workflows/${WORKFLOW_ID}/update" "$(lisp_body "${src}")" "${response}")"
    [ "${status}" = "200" ] || fail "${label} step timeout: expected HTTP 200, got ${status}: $(cat "${response}")"
    jq -e '.success == true' "${response}" >/dev/null \
        || fail "${label} step timeout: response was not successful: $(cat "${response}")"
    rm -f "${response}"
    echo "  ✓ ${label} timeout accepted as a cooperative deadline"
}

echo '==============================================================='
echo 'E2E: typed execution-timeout save policy'
echo '==============================================================='

[ -x "${RUNTARA_SERVER_BIN}" ] || fail "missing ${RUNTARA_SERVER_BIN}; run cargo build -p runtara-server --bin runtara-server"
[ -d "${RUNTARA_AGENT_COMPONENTS_DIR}" ] || fail "missing ${RUNTARA_AGENT_COMPONENTS_DIR}; run scripts/build-agent-components.sh"
command -v jq >/dev/null 2>&1 || fail 'jq is required'

step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do
    if (echo > "/dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}") 2>/dev/null; then break; fi
    sleep 0.5
done

step 'Creating isolated server and runtime databases...'
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null

step 'Starting server with default=120s and maximum=300s...'
start_server

step 'Creating a workflow...'
CREATE_RESPONSE="$(mktemp -t runtara_execution_timeout_create_XXXXXX)"
CREATE_STATUS="$(post_status /workflows/create '{"name":"execution-timeout-policy","description":"timeout validation harness"}' "${CREATE_RESPONSE}")"
[ "${CREATE_STATUS}" = '200' ] || fail "workflow create failed: $(cat "${CREATE_RESPONSE}")"
WORKFLOW_ID="$(jq -r '.data.id // empty' "${CREATE_RESPONSE}")"
rm -f "${CREATE_RESPONSE}"
[ -n "${WORKFLOW_ID}" ] || fail 'workflow create returned no id'

step 'Rejecting invalid timeout representations through the live API...'
expect_rejected zero "$(base_source execution-timeout-policy $'\n   :execution-timeout-ms 0')"
expect_rejected negative "$(base_source execution-timeout-policy $'\n   :execution-timeout-ms -1')"
expect_rejected string "$(base_source execution-timeout-policy $'\n   :execution-timeout-ms "120000"')"
expect_rejected above_deployment_cap "$(base_source execution-timeout-policy $'\n   :execution-timeout-ms 301000')"

AGENT_STEP_TIMEOUT_SOURCE=$(cat <<'LISP'
(ns workflow.execution-timeout-policy
  (:require [runtara.core :as wf]
            [testkit :as testkit]))

(def config
  {:name "execution-timeout-policy"})

(defn run [data]
  (let [agent ^{:timeout-ms 1000} (testkit/get-current-iso-datetime {})]
    {:ok true}))
LISP
)

step 'Accepting Agent step timeouts as cooperative deadlines through the live API...'
expect_step_timeout_accepted Agent "${AGENT_STEP_TIMEOUT_SOURCE}"

step 'Creating a child workflow to embed...'
CHILD_RESPONSE="$(mktemp -t runtara_execution_timeout_child_XXXXXX)"
[ "$(post_status /workflows/create '{"name":"execution-timeout-child","description":"embedded child"}' "${CHILD_RESPONSE}")" = '200' ] \
    || fail "child workflow create failed: $(cat "${CHILD_RESPONSE}")"
CHILD_ID="$(jq -r '.data.id // empty' "${CHILD_RESPONSE}")"
[ -n "${CHILD_ID}" ] || fail 'child workflow create returned no id'
CHILD_BODY="$(lisp_body "$(base_source execution-timeout-child '')")"
[ "$(post_status "/workflows/${CHILD_ID}/update" "${CHILD_BODY}" "${CHILD_RESPONSE}")" = '200' ] \
    || fail "child workflow update failed: $(cat "${CHILD_RESPONSE}")"
rm -f "${CHILD_RESPONSE}"
EMBED_WORKFLOW_STEP_TIMEOUT_SOURCE=$(cat <<LISP
(ns workflow.execution-timeout-policy
  (:require [runtara.core :as wf]
            [workflow.${CHILD_ID} :as child]))

(def config
  {:name "execution-timeout-policy"})

(defn run [data]
  (let [embed ^{:timeout-ms 1000} (child/run {})]
    {:ok true}))
LISP
)

step 'Accepting child-workflow step timeouts as cooperative deadlines through the live API...'
expect_step_timeout_accepted EmbedWorkflow "${EMBED_WORKFLOW_STEP_TIMEOUT_SOURCE}"

step 'Accepting a timeout within the deployment policy...'
VALID_BODY="$(lisp_body "$(base_source execution-timeout-policy $'\n   :execution-timeout-ms 300000')")"
VALID_RESPONSE="$(mktemp -t runtara_execution_timeout_valid_XXXXXX)"
VALID_STATUS="$(post_status "/workflows/${WORKFLOW_ID}/update" "${VALID_BODY}" "${VALID_RESPONSE}")"
[ "${VALID_STATUS}" = '200' ] || fail "valid timeout save failed: $(cat "${VALID_RESPONSE}")"
jq -e '.success == true' "${VALID_RESPONSE}" >/dev/null || fail "valid timeout response was not successful: $(cat "${VALID_RESPONSE}")"
rm -f "${VALID_RESPONSE}"

echo -e "${GREEN}[SUCCESS]${NC} live server rejects unsafe execution timeouts, accepts bounded ones, and takes step timeouts as cooperative deadlines"
