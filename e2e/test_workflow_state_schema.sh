#!/bin/bash
# E2E Test: a workflow's stateSchema declaration on an isolated live server.
#
#   1. A workflow whose Lisp source declares a :state schema (labels, a
#      currency number, an enum and a datetime) returns it from the workflow
#      GET and the version-schemas endpoint.
#   2. A Lisp source saved with MCP write_source declares a :state schema
#      that read_source and the version schemas return.
#   3. The workflow still compiles: stateSchema is a declaration only.
#   4. A state field with `:required true` draws the W081 warning from the
#      save and from validation.
#
# Usage:  ./e2e/test_workflow_state_schema.sh
#
# Prereqs: Postgres + docker (isolated Valkey), a built runtara-server, and
# prebuilt components (scripts/build-agent-components.sh).

set -euo pipefail

RED='\033[0;31m'; GREEN='\033[0;32m'; NC='\033[0m'
print_step()    { echo -e "${GREEN}[STEP]${NC} $1"; }
print_error()   { echo -e "${RED}[ERROR]${NC} $1" >&2; }
print_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# seal in runtara-server needs a key to wrap seal keys with; a throwaway one per run.
# shellcheck source=../scripts/seal-wrapping-key.sh
source "${PROJECT_ROOT}/scripts/seal-wrapping-key.sh"
ensure_seal_wrapping_key

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-smo_worker}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD-GueUkDKea0CjKP4Rn5Bk0FDV}"

TEST_DB_SERVER="${TEST_DB_SERVER:-state_schema_e2e_server_$$}"
TEST_DB_RUNTIME="${TEST_DB_RUNTIME:-state_schema_e2e_runtime_$$}"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17760}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18761}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18762}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18763}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18764}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16396}"
TEST_DATA_DIR="$(mktemp -d -t runtara_state_schema_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
VALKEY_CONTAINER=""
TENANT="state_schema_e2e_$$"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
source "$(dirname "${BASH_SOURCE[0]}")/lib/runner.sh"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

if [ -n "${POSTGRES_PASSWORD}" ]; then
    CREDENTIALS="${POSTGRES_USER}:${POSTGRES_PASSWORD}"
else
    CREDENTIALS="${POSTGRES_USER}"
fi
SERVER_DB_URL="postgresql://${CREDENTIALS}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"
RUNTIME_DB_URL="postgresql://${CREDENTIALS}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_RUNTIME}"
BASE="http://127.0.0.1:${TEST_PORT_PUBLIC}"
API="${BASE}/api/runtime"

psql_quiet() {
    PGPASSWORD="${POSTGRES_PASSWORD}" psql -X -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" -tA "$@"
}
api_post() {
    curl -sS --max-time "${3:-60}" -X POST -H "Content-Type: application/json" -d "$2" "${API}$1"
}
api_get() {
    curl -sS --max-time 60 "${API}$1"
}

stop_server() {
    if [ -n "${SERVER_PID}" ]; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
        SERVER_PID=""
    fi
}

cleanup() {
    local code=$?
    stop_server
    [ -n "${VALKEY_CONTAINER}" ] && docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_SERVER} WITH (FORCE)" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_RUNTIME} WITH (FORCE)" >/dev/null 2>&1 || true
    [ ${code} -ne 0 ] && [ -f "${TEST_LOG}" ] && { echo "--- server log tail ---"; tail -60 "${TEST_LOG}"; }
    rm -rf "${TEST_DATA_DIR}"
    exit ${code}
}
trap cleanup EXIT

start_server() {
    (
        # dotenvy walks parent directories; start outside the repository.
        cd "${TEST_DATA_DIR}"
        RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
        RUNTARA_DATABASE_URL="${RUNTIME_DB_URL}" \
        TENANT_ID="${TENANT}" \
        SERVER_HOST=127.0.0.1 \
        SERVER_PORT="${TEST_PORT_PUBLIC}" \
        RUNTARA_CORE_PORT="${TEST_CORE_PORT}" \
        RUNTARA_ENVIRONMENT_PORT="${TEST_ENV_PORT}" \
        RUNTARA_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT}" \
        RUNTARA_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT}" \
        RUNTARA_AGENT_COMPONENTS_DIR="${COMPONENTS_DIR}" \
        DATA_DIR="${TEST_DATA_DIR}" \
        RUNTARA_DEV_MODE=true \
        RUST_LOG="${RUST_LOG_OVERRIDE:-warn,runtara_server=info}" \
        AUTH_PROVIDER=local \
        VALKEY_HOST=127.0.0.1 \
        VALKEY_PORT="${TEST_VALKEY_PORT}" \
        OTEL_SDK_DISABLED=true \
        SQLX_OFFLINE="${SQLX_OFFLINE}" \
        exec "${RUNTARA_SERVER_BIN}"
    ) >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!

    for _ in {1..90}; do
        if curl -sS -o /dev/null -w "%{http_code}" "${BASE}/health" 2>/dev/null | grep -q "^2"; then
            return 0
        fi
        sleep 1
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            print_error "Server exited during boot."; exit 1
        fi
    done
    print_error "Server did not become healthy."; exit 1
}

fail() { print_error "$1"; exit 1; }

# Assert jq filter $2 over JSON $1 is `true`, or fail with message $3.
expect_true() {
    local got
    got=$(echo "$1" | jq -r "$2" 2>/dev/null || echo "jq-error")
    [ "${got}" = "true" ] || fail "$3 (filter: $2)
$(echo "$1" | head -c 2000)"
}

# ---------------------------------------------------------------------------
# MCP over Streamable HTTP: initialize once, then JSON-RPC tool calls.
# ---------------------------------------------------------------------------
MCP_URL="${BASE}/mcp"
MCP_SESSION=""
MCP_ID=0

MCP_HEADERS="${TEST_DATA_DIR}/mcp_headers"

# POST a JSON-RPC message; echo the JSON-RPC response body (plain JSON or
# the last SSE `data:` line). Response headers land in ${MCP_HEADERS}.
mcp_post() {
    local body="$1" raw
    local session_header=()
    [ -n "${MCP_SESSION}" ] && session_header=(-H "Mcp-Session-Id: ${MCP_SESSION}")
    raw=$(curl -sS --max-time 120 -D "${MCP_HEADERS}" -X POST "${MCP_URL}" \
        -H "Content-Type: application/json" \
        -H "Accept: application/json, text/event-stream" \
        ${session_header[@]+"${session_header[@]}"} \
        -d "${body}")
    if echo "${raw}" | grep -q '^data:'; then
        echo "${raw}" | grep '^data:' | sed 's/^data: \{0,1\}//' | grep -v '^$' | tail -1
    else
        echo "${raw}"
    fi
}

mcp_init() {
    local resp
    resp=$(mcp_post '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"state-schema-e2e","version":"1"}}}')
    expect_true "${resp}" '.result.serverInfo != null' "MCP initialize failed"
    MCP_SESSION=$(grep -i '^mcp-session-id:' "${MCP_HEADERS}" | head -1 | cut -d' ' -f2 | tr -d '\r\n' || true)
    [ -n "${MCP_SESSION}" ] || fail "MCP initialize returned no session id"
    mcp_post '{"jsonrpc":"2.0","method":"notifications/initialized"}' >/dev/null
}

# Call tool $1 with arguments JSON $2; echo the tool's JSON result.
mcp_tool() {
    local resp
    MCP_ID=$((MCP_ID + 1))
    resp=$(mcp_post "$(jq -nc --arg name "$1" --argjson args "$2" --argjson id "${MCP_ID}" \
        '{jsonrpc: "2.0", id: $id, method: "tools/call", params: {name: $name, arguments: $args}}')")
    if [ "$(echo "${resp}" | jq -r '.result.isError // false')" = "true" ] || [ "$(echo "${resp}" | jq -r 'has("error")')" = "true" ]; then
        fail "MCP $1 failed: ${resp}"
    fi
    echo "${resp}" | jq -c '.result.content[0].text | fromjson'
}

echo "==============================================================="
echo "E2E: workflow stateSchema"
echo "==============================================================="

[ -x "${RUNTARA_SERVER_BIN}" ] || fail "Missing server bin ${RUNTARA_SERVER_BIN} (cargo build -p runtara-server --bin runtara-server)"
[ -f "${COMPONENTS_DIR}/runtara_lisp_component.wasm" ] || fail "Missing components in ${COMPONENTS_DIR} — run scripts/build-agent-components.sh"
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 || fail "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"
docker info >/dev/null 2>&1 || fail "docker required (isolated Valkey)"

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do (echo > /dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}) 2>/dev/null && break; sleep 0.5; done

print_step "Creating databases ${TEST_DB_SERVER} and ${TEST_DB_RUNTIME}..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
start_server

STATE_SCHEMA='{
  "order":    { "type": "string", "label": "Order" },
  "customer": { "type": "string", "label": "Customer" },
  "amount":   { "type": "number", "label": "Amount", "format": "currency" },
  "stage":    { "type": "string", "label": "Stage", "enum": ["received", "credit_check", "approval", "fulfilment", "delivered"] },
  "dueAt":    { "type": "string", "format": "datetime", "label": "Due" }
}'

# Assert that the stateSchema in JSON $1 (at jq path $2) matches the owner
# example: labels, the currency and datetime formats and the stage enum.
expect_owner_state_schema() {
    local json="$1" path="$2" where="$3"
    expect_true "${json}" "(${path} | keys | sort) == [\"amount\",\"customer\",\"dueAt\",\"order\",\"stage\"]" "${where}: state fields"
    expect_true "${json}" "${path}.order.label == \"Order\" and ${path}.customer.label == \"Customer\" and ${path}.amount.label == \"Amount\" and ${path}.stage.label == \"Stage\" and ${path}.dueAt.label == \"Due\"" "${where}: labels"
    expect_true "${json}" "${path}.amount.type == \"number\" and ${path}.amount.format == \"currency\"" "${where}: currency amount"
    expect_true "${json}" "${path}.dueAt.format == \"datetime\"" "${where}: datetime"
    expect_true "${json}" "${path}.stage.enum == [\"received\",\"credit_check\",\"approval\",\"fulfilment\",\"delivered\"]" "${where}: stage enum"
    expect_true "${json}" "[${path}[] | has(\"required\") and .required == true] | any | not" "${where}: no required state field"
}

# The same state schema, as the workflow's Lisp source declares it.
state_source() {
    local stage_extra="$1"
    cat <<LISP
(ns workflow.state-schema-e2e
  (:require [runtara.core :as wf]))

(def config
  {:name "state-schema-e2e"
   :description "stateSchema e2e"
   :durable true
   :inputs {:order {:type :string :required true}}
   :outputs {:ok {:type :boolean}}
   :state {:order {:type :string :label "Order"}
           :customer {:type :string :label "Customer"}
           :amount {:type :number :label "Amount" :format "currency"}
           :stage {:type :string :label "Stage"${stage_extra}
                   :enum ["received" "credit_check" "approval" "fulfilment" "delivered"]}
           :dueAt {:type :string :format "datetime" :label "Due"}}})

(defn run [data]
  {:ok true})
LISP
}
SOURCE=$(state_source "")
BAD_SOURCE=$(state_source " :required true")

# ---------------------------------------------------------------------------
# 1. Save and read back over HTTP.
# ---------------------------------------------------------------------------
print_step "1. Create and save a workflow declaring stateSchema..."
RESP=$(api_post /workflows/create '{"name": "state-schema-e2e", "description": "stateSchema e2e"}')
WF_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${WF_ID}" ] || fail "Workflow create failed: ${RESP}"
RESP=$(api_post "/workflows/${WF_ID}/update" "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')")
expect_true "${RESP}" '.success == true' "Update with stateSchema failed"
expect_true "${RESP}" '[.warnings[]? | select(contains("[W081]"))] | length == 0' "The clean state schema drew W081"
VERSION=$(echo "${RESP}" | jq -r '.version // empty')
[ -n "${VERSION}" ] || VERSION=$(api_get "/workflows/${WF_ID}/versions" | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max')
echo "  workflow ${WF_ID} version ${VERSION}"

WF=$(api_get "/workflows/${WF_ID}?versionNumber=${VERSION}")
expect_owner_state_schema "${WF}" '.data.stateSchema' "workflow GET stateSchema"
expect_owner_state_schema "${WF}" '.data.executionGraph.stateSchema' "workflow GET executionGraph.stateSchema"

SCHEMAS=$(api_get "/workflows/${WF_ID}/versions/${VERSION}/schemas")
expect_owner_state_schema "${SCHEMAS}" '.stateSchema' "version schemas"
expect_true "${SCHEMAS}" '.inputSchema.order.required == true and .outputSchema.ok.type == "boolean"' "version schemas input/output"
print_success "stateSchema round-trips through the workflow GET and version schemas"

# ---------------------------------------------------------------------------
# 2. MCP: a Lisp source declares a :state schema; read_source and the version
#    schemas agree with it.
# ---------------------------------------------------------------------------
print_step "2. MCP write_source / read_source with a :state schema..."
mcp_init
LISP_SOURCE='(ns workflow.state-schema-e2e
  (:require [runtara.core :as wf]))

(def config
  {:name "state schema e2e"
   :durable true
   :inputs {:order {:type :string :required true}}
   :outputs {:ok {:type :boolean}}
   :state {:stage {:type :string :label "Stage"}
           :amount {:type :number :format "currency"}
           :order {:type :string}
           :dueAt {:type :string :format "date-time"}}})

(defn run [data]
  (let [saved (wf/set-state {:stage "received" :order (:order data)})]
    {:ok true}))
'
READ=$(mcp_tool read_source "$(jq -nc --arg wf "${WF_ID}" '{workflow_id: $wf}')")
BASE=$(echo "${READ}" | jq -c '{version: .version, checksum: .checksum}')
WRITE=$(mcp_tool write_source "$(jq -nc --arg wf "${WF_ID}" --arg src "${LISP_SOURCE}" --argjson base "${BASE}" \
    '{workflow_id: $wf, source: $src, base: $base}')")
expect_true "${WRITE}" '.success == true' "write_source with a :state schema"
LATEST=$(echo "${WRITE}" | jq -r '.version')
READ=$(mcp_tool read_source "$(jq -nc --arg wf "${WF_ID}" '{workflow_id: $wf}')")
expect_true "${READ}" "(.version | tostring) == \"${LATEST}\" and (.text | contains(\":stage {:type :string\"))" "read_source returns the written source"
SCHEMAS=$(api_get "/workflows/${WF_ID}/versions/${LATEST}/schemas")
expect_true "${SCHEMAS}" '(.stateSchema | keys | sort) == ["amount","dueAt","order","stage"]' "version schemas after write_source"
print_success "MCP writes and reads a :state schema in source (latest version ${LATEST})"

# ---------------------------------------------------------------------------
# 3. Compilation is unaffected.
# ---------------------------------------------------------------------------
print_step "3. Compile version ${LATEST} with its stateSchema..."
RESP=$(api_post "/workflows/${WF_ID}/versions/${LATEST}/compile" '{}' 900)
expect_true "${RESP}" '.success == true' "Compile with stateSchema failed"
print_success "The workflow compiles with a stateSchema"

# ---------------------------------------------------------------------------
# 4. W081 for a required state field.
# ---------------------------------------------------------------------------
print_step "4. W081 for a state field with required: true..."
RESP=$(api_post "/workflows/${WF_ID}/update" "$(jq -nc --arg src "${BAD_SOURCE}" '{lispSource: $src}')")
expect_true "${RESP}" '.success == true' "Update with a required state field failed (W081 is a warning)"
expect_true "${RESP}" '[.warnings[]? | select(contains("[W081]") and contains("'"'"'stage'"'"'") and contains("required"))] | length == 1' "Save did not warn W081"
echo "  $(echo "${RESP}" | jq -r '.warnings[] | select(contains("[W081]"))')"

RESP=$(api_post /workflows/graph/validate "$(jq -nc --arg src "${BAD_SOURCE}" '{lispSource: $src}')")
expect_true "${RESP}" '.valid == true' "Graph validation rejected a W081-only graph"
expect_true "${RESP}" '[.warnings[]? | select(contains("[W081]"))] | length == 1' "Graph validation did not warn W081"
print_success "W081 surfaces on save and in graph validation"

echo
print_success "All workflow stateSchema checks passed."
