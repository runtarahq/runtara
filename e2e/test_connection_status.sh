#!/bin/bash
# E2E Test: a connection's status follows what its provider says of its
# credentials.
#
# A workflow's http step calls a stand-in provider through an http_bearer
# connection: the server's outbound path, seal and the runner, as in
# production. The provider answers 200 under /ok and 401 under /refused.
#
#   1. A new connection is UNKNOWN: "Not checked yet", and needs no
#      attention.
#   2. A 401 to a request made with it makes it INVALID_CREDENTIALS: it
#      needs attention.
#   3. Its token replaced through the update a console makes (offer, seal,
#      save) makes it UNKNOWN again, and the update does not conflict with
#      the status write before it.
#   4. A 200 makes it ACTIVE.
#
# Prerequisites: Postgres, docker (an isolated Valkey), python3, jq, and the
# components in target/wasm32-wasip2/release (scripts/build-agent-components.sh).

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# shellcheck source=../scripts/seal-wrapping-key.sh
source "${PROJECT_ROOT}/scripts/seal-wrapping-key.sh"
ensure_seal_wrapping_key

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-smo_worker}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-GueUkDKea0CjKP4Rn5Bk0FDV}"

TEST_DB_SERVER="conn_status_e2e_server_$$"
TEST_DB_RUNTIME="conn_status_e2e_runtime_$$"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17740}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18741}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18742}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18743}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18744}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16394}"
PROVIDER_PORT="${PROVIDER_PORT:-17749}"
TEST_DATA_DIR="$(mktemp -d -t runtara_conn_status_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
PROVIDER_PID=""
VALKEY_CONTAINER=""
TENANT="conn_status_e2e"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
source "${SCRIPT_DIR}/lib/runner.sh"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

print_step()    { echo -e "${GREEN}[STEP]${NC} $1"; }
print_error()   { echo -e "${RED}[ERROR]${NC} $1"; }
print_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }

psql_quiet() {
    PGPASSWORD="${POSTGRES_PASSWORD}" psql \
        -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" \
        -tA "$@"
}

cleanup() {
    for pid in "${SERVER_PID}" "${PROVIDER_PID}"; do
        if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
            kill "${pid}" 2>/dev/null || true
            wait "${pid}" 2>/dev/null || true
        fi
    done
    if [ -n "${VALKEY_CONTAINER}" ]; then
        docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    fi
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_SERVER}" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_RUNTIME}" >/dev/null 2>&1 || true
    rm -rf "${TEST_DATA_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"

api_post() {
    curl -sS --max-time "${3:-60}" -X POST -H "Content-Type: application/json" \
        -d "$2" "${API}$1"
}

# A connection's secrets are sealed by the caller: the server takes none
# readable. $1 is the request as written; $2, if given, the id to update.
connection_save() {
    if [ -n "${2:-}" ]; then
        python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --update "$2" "$1"
    else
        python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" "$1"
    fi
}

connection_field() {
    curl -sS "${API}/connections/${CONN_ID}" | jq -r "(.data // .connection // .) | $1"
}

# The connection's entry in the console's list: its health and attention.
summary_field() {
    curl -sS "${API}/connections?view=summary&deep=true" \
        | jq -r --arg id "${CONN_ID}" \
            "[.. | objects | select(.id? == \$id and has(\"needsAttention\"))] | first | $1"
}

# The status is written off the request path: wait for it.
expect_status() {
    local expected="$1" label="$2" status=""
    for _ in {1..50}; do
        status=$(connection_field '.status')
        [ "${status}" = "${expected}" ] && { echo "  ${label} ✓"; return; }
        sleep 0.2
    done
    print_error "${label}: expected ${expected}, got ${status}"
    tail -40 "${TEST_LOG}"
    exit 1
}

expect_equal() {
    local got="$1" expected="$2" label="$3"
    if [ "${got}" != "${expected}" ]; then
        print_error "${label}: expected ${expected}, got ${got}"
        exit 1
    fi
    echo "  ${label} ✓"
}

# Run the workflow against `path` and wait for it to end.
run_against() {
    local resp instance status=""
    resp=$(api_post "/workflows/${WF_ID}/execute" \
        "$(jq -nc --arg path "$1" '{inputs: {data: {path: $path}}}')")
    instance=$(echo "${resp}" | jq -r '.data.instanceId // empty')
    if [ -z "${instance}" ]; then
        print_error "Execute failed: ${resp}"
        exit 1
    fi
    for _ in {1..90}; do
        resp=$(curl -sS "${API}/workflows/instances/${instance}")
        status=$(echo "${resp}" | jq -r '.data.status // .status // empty')
        case "${status}" in completed|cancelled|finished|failed|crashed|stopped) return ;; esac
        sleep 1
    done
    print_error "The run against $1 did not end: ${status}"
    exit 1
}

#-------------------------------------------------------------------------
echo "==============================================================="
echo "E2E Test: a connection's status follows its provider's answers"
echo "==============================================================="

for f in runtara_agent_http.wasm runtara_lisp_component.wasm; do
    if [ ! -f "${COMPONENTS_DIR}/${f}" ]; then
        print_error "Missing component ${COMPONENTS_DIR}/${f}: run scripts/build-agent-components.sh"
        exit 1
    fi
done

print_step "Pre-flight: Postgres, docker, python3, jq..."
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 || { print_error "Cannot reach Postgres"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker required (isolated Valkey)"; exit 1; }
command -v python3 >/dev/null 2>&1 || { print_error "python3 required"; exit 1; }
command -v jq >/dev/null 2>&1 || { print_error "jq required"; exit 1; }

print_step "Starting the stand-in provider on :${PROVIDER_PORT}..."
python3 - "${PROVIDER_PORT}" >"${TEST_DATA_DIR}/provider.log" 2>&1 <<'PY' &
import http.server, sys

class Provider(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        status = 401 if self.path.startswith("/api/refused") else 200
        body = b'{"ok": true}' if status == 200 else b'{"error": "invalid token"}'
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Provider).serve_forever()
PY
PROVIDER_PID=$!

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do
    if (echo > "/dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}") 2>/dev/null; then break; fi
    sleep 0.5
done

print_step "Creating test databases (${TEST_DB_SERVER}, ${TEST_DB_RUNTIME})..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
RUNTARA_SERVER_DATABASE_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}" \
RUNTARA_DATABASE_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_RUNTIME}" \
TENANT_ID="${TENANT}" \
SERVER_HOST=127.0.0.1 \
SERVER_PORT="${TEST_PORT_PUBLIC}" \
RUNTARA_CORE_PORT="${TEST_CORE_PORT}" \
RUNTARA_ENVIRONMENT_PORT="${TEST_ENV_PORT}" \
RUNTARA_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT}" \
RUNTARA_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT}" \
RUNTARA_AGENT_COMPONENTS_DIR="${COMPONENTS_DIR}" \
DATA_DIR="${TEST_DATA_DIR}" \
RUST_LOG="warn,runtara_server=info,runtara_connections=info" \
AUTH_PROVIDER=local \
VALKEY_HOST=127.0.0.1 \
VALKEY_PORT="${TEST_VALKEY_PORT}" \
OTEL_SDK_DISABLED=true \
SQLX_OFFLINE="${SQLX_OFFLINE}" \
RUNTARA_PROXY_ALLOW_HTTP_HOSTS=127.0.0.1 \
RUNTARA_PROXY_ALLOWED_HOSTS=127.0.0.1 \
RUNTARA_CONNECTION_ALLOW_HTTP_HOSTS=127.0.0.1 \
RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8,::1/128" \
"${RUNTARA_SERVER_BIN}" >"${TEST_LOG}" 2>&1 &
SERVER_PID=$!

for _ in {1..60}; do
    if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
        break
    fi
    sleep 1
    if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
        print_error "Server exited during boot."
        tail -30 "${TEST_LOG}"
        exit 1
    fi
done
echo "  Server up (PID ${SERVER_PID})"

#-------------------------------------------------------------------------
print_step "1. A new connection is UNKNOWN..."
RESP=$(connection_save "$(jq -nc --arg base "http://127.0.0.1:${PROVIDER_PORT}/api" '{
    title: "conn-status-e2e", integrationId: "http_bearer",
    connectionParameters: {base_url: $base, token: "first-token"}}')")
CONN_ID=$(echo "${RESP}" | jq -r '.connectionId // .data.id // .id // empty')
if [ -z "${CONN_ID}" ]; then
    print_error "Connection create failed: ${RESP}"
    tail -30 "${TEST_LOG}"
    exit 1
fi
expect_status UNKNOWN "a new connection is untried"
expect_equal "$(summary_field '.health.text')" "Not checked yet" "labelled Not checked yet"
expect_equal "$(summary_field '.needsAttention')" "false" "needs no attention"

print_step "Creating a workflow whose http step uses the connection..."
RESP=$(api_post /workflows/create '{"name":"conn-status-e2e","description":"connection status"}')
WF_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -z "${WF_ID}" ] && { print_error "Workflow create failed: ${RESP}"; exit 1; }
SOURCE=$(cat <<LISP
(ns workflow.conn-status-e2e
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "conn-status-e2e"
   :inputs {:path {:type :string :required true}}})

(defn run [data]
  (let [call ^{:connection "${CONN_ID}"} (http/http-request {:url (:path data)
                                                             :method "GET"})]
    {:result call}))
LISP
)
RESP=$(api_post "/workflows/${WF_ID}/update" "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')")
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "Update failed: ${RESP}"
    exit 1
fi
VERSION=$(curl -sS "${API}/workflows/${WF_ID}/versions" \
    | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
RESP=$(api_post "/workflows/${WF_ID}/versions/${VERSION}/compile" '{}' 900)
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "Compile failed: ${RESP}"
    tail -40 "${TEST_LOG}"
    exit 1
fi
echo "  Compiled ✓"

#-------------------------------------------------------------------------
print_step "2. A 401 makes it INVALID_CREDENTIALS..."
OPENED_VERSION=$(connection_field '.editProjection.version')
run_against "/refused"
expect_status INVALID_CREDENTIALS "the provider refused the token"
expect_equal "$(summary_field '.health.text')" "Invalid credentials" "labelled Invalid credentials"
expect_equal "$(summary_field '.needsAttention')" "true" "needs attention"

#-------------------------------------------------------------------------
print_step "3. A replaced token makes it UNKNOWN, with the version opened before..."
expect_equal "$(connection_field '.editProjection.version')" "${OPENED_VERSION}" \
    "the status write left the edit version alone"
RESP=$(connection_save "$(jq -nc --arg version "${OPENED_VERSION}" '{
    version: $version,
    connectionParameterPatch: {write: {token: "second-token"}}}')" "${CONN_ID}")
if [ "$(echo "${RESP}" | jq -r '(.data // .connection // .) | .id // empty')" != "${CONN_ID}" ]; then
    print_error "Replacing the token failed: ${RESP}"
    exit 1
fi
expect_status UNKNOWN "new credentials are untried"

#-------------------------------------------------------------------------
print_step "4. A 200 makes it ACTIVE..."
run_against "/ok"
expect_status ACTIVE "the provider accepted the token"
expect_equal "$(summary_field '.health.text')" "Healthy" "labelled Healthy"

print_success "A connection's status follows its provider's answers: UNKNOWN when entered, \
INVALID_CREDENTIALS on a 401, UNKNOWN again when its token is replaced, ACTIVE on a 200"
