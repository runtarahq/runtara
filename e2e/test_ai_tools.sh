#!/bin/bash
# E2E Test: AI Agent tool argument schemas and fixed inputs.
#
# A stand-in OpenAI provider on this machine records the tool schemas offered
# by an AI Agent step through a running server, with seal attaching the key:
#
#   - `calculate` takes all its inputs from the model (expression, variables).
#   - `country_code` has `code_type` fixed, so only `country_name` is offered.
#
# Usage:  POSTGRES_PORT=5432 POSTGRES_USER=postgres ./e2e/test_ai_tools.sh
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
# shellcheck source=../scripts/seal-wrapping-key.sh
source "${PROJECT_ROOT}/scripts/seal-wrapping-key.sh"
ensure_seal_wrapping_key

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-postgres}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD-}"

TEST_DB_SERVER="${TEST_DB_SERVER:-ai_tools_server_$$}"
TEST_DB_RUNTIME="${TEST_DB_RUNTIME:-ai_tools_runtime_$$}"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17980}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18981}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18982}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18983}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18984}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16421}"
TEST_DATA_DIR="$(mktemp -d -t runtara_ai_tools_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
PROVIDER_PID=""
PROVIDER_PORT="${PROVIDER_PORT:-17989}"
PROVIDER_LOG="${TEST_DATA_DIR}/provider.jsonl"
VALKEY_CONTAINER=""
TENANT="${TENANT_ID_OVERRIDE:-ai_tools_$$}"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"

if [ -n "${POSTGRES_PASSWORD}" ]; then
    CREDENTIALS="${POSTGRES_USER}:${POSTGRES_PASSWORD}"
else
    CREDENTIALS="${POSTGRES_USER}"
fi
SERVER_DB_URL="postgresql://${CREDENTIALS}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"
RUNTIME_DB_URL="postgresql://${CREDENTIALS}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_RUNTIME}"
API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"

psql_quiet() {
    PGPASSWORD="${POSTGRES_PASSWORD}" psql -X -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" -tA "$@"
}
api_post() {
    curl -sS --max-time "${3:-60}" -X POST -H "Content-Type: application/json" -d "$2" "${API}$1"
}
connection_post() {
    python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" "$1"
}

cleanup() {
    local code=$?
    [ -n "${PROVIDER_PID}" ] && kill "${PROVIDER_PID}" 2>/dev/null || true
    if [ -n "${SERVER_PID}" ]; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
    fi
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
        RUNTARA_PROXY_ALLOWED_HOSTS="127.0.0.1:${PROVIDER_PORT}" \
        RUNTARA_PROXY_ALLOW_HTTP_HOSTS=127.0.0.1 \
        RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8" \
        RUNTARA_MCP_SESSION_STORE=local \
        DATA_DIR="${TEST_DATA_DIR}" \
        RUNTARA_DEV_MODE=false \
        RUST_LOG="warn,runtara_server=info" \
        AUTH_PROVIDER=local \
        VALKEY_HOST=127.0.0.1 \
        VALKEY_PORT="${TEST_VALKEY_PORT}" \
        OTEL_SDK_DISABLED=true \
        SQLX_OFFLINE=true \
        exec "${RUNTARA_SERVER_BIN}"
    ) >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!
    for _ in {1..90}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
            return 0
        fi
        sleep 1
        kill -0 "${SERVER_PID}" 2>/dev/null || { print_error "Server exited during boot."; exit 1; }
    done
    print_error "Server did not become healthy."; exit 1
}

workflow() {
    local name="$1" source="$2" resp wf version
    resp=$(api_post /workflows/create "{\"name\": \"${name}\", \"description\": \"ai tools e2e\"}")
    wf=$(echo "${resp}" | jq -r '.data.id // empty')
    [ -n "${wf}" ] || { print_error "Workflow create failed: ${resp}"; exit 1; }
    resp=$(api_post "/workflows/${wf}/update" "$(jq -nc --arg src "${source}" '{lispSource: $src}')")
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Update of ${name} failed: ${resp}"; exit 1; }
    version=$(curl -sS "${API}/workflows/${wf}/versions" | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
    resp=$(api_post "/workflows/${wf}/versions/${version}/compile" '{}' 900)
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Compile of ${name} failed: ${resp}"; exit 1; }
    echo "${wf}"
}

PROVIDER="${SCRIPT_DIR}/stand_in_model_provider.py"

echo "==============================================================="
echo "E2E: AI Agent tool schemas and fixed inputs"
echo "==============================================================="

[ -x "${RUNTARA_SERVER_BIN}" ] || { print_error "Missing server bin ${RUNTARA_SERVER_BIN}"; exit 1; }
[ -f "${COMPONENTS_DIR}/runtara_agent_ai_tools.wasm" ] || { print_error "Missing ai-tools component: run scripts/build-agent-components.sh"; exit 1; }
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 || { print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker required (isolated Valkey)"; exit 1; }

print_step "Starting the stand-in provider on :${PROVIDER_PORT}..."
python3 "${PROVIDER}" "${PROVIDER_PORT}" "${PROVIDER_LOG}" &
PROVIDER_PID=$!
for _ in {1..20}; do (echo > /dev/tcp/127.0.0.1/${PROVIDER_PORT}) 2>/dev/null && break; sleep 0.25; done

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "127.0.0.1:${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do (echo > /dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}) 2>/dev/null && break; sleep 0.5; done

print_step "Creating databases ${TEST_DB_SERVER}, ${TEST_DB_RUNTIME}..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC} (tenant ${TENANT})..."
start_server

print_step "Creating an OpenAI connection to the stand-in..."
RESP=$(connection_post "$(jq -nc --arg base "http://127.0.0.1:${PROVIDER_PORT}/v1" '{
    title: "stand-in model", integrationId: "openai_api_key",
    connectionParameters: { api_key: "sk-stand-in", base_url: $base } }')")
CONN=$(echo "${RESP}" | jq -r '.connectionId // .data.id // .id // empty')
[ -n "${CONN}" ] || { print_error "Connection create failed: ${RESP}"; exit 1; }

print_step "1. A tool is shown its arguments; what its step maps is fixed, and not shown..."
tooled_source() {
    cat <<LISP
(ns workflow.ai-tooled
  (:require [runtara.core :as wf]))

(def config
  {:name "ai-tooled"
   :inputs {:message {:type :string}}})

(defn run [data]
  (let [answer (wf/ai-agent {:name "answer"
                             :connection "${CONN}"
                             :system "Use the tools."
                             :user (:message data)
                             :model "gpt-4o-mini"
                             :tools {:calculate {:tool-type :agent
                                                 :description "Work out an arithmetic expression"
                                                 :agent-id "testkit"
                                                 :capability-id "calculate"}
                                     :country_code {:tool-type :agent
                                                    :description "Look up a country code"
                                                    :agent-id "utils"
                                                    :capability-id "country-name-to-iso-code"
                                                    :fixed-inputs {:code_type "alpha2"}}}})]
    {:response (:response answer)}))
LISP
}
TOOLED=$(workflow ai-tooled "$(tooled_source)")
RESP=$(api_post "/workflows/${TOOLED}/execute" '{"inputs": {"data": {"message": "What is 2+2?"}, "variables": {}}}')
RUN=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${RUN}" ] || { print_error "Execute failed: ${RESP}"; exit 1; }
for _ in {1..90}; do
    STATUS=$(curl -sS "${API}/workflows/instances/${RUN}" | jq -r '.data.status // empty')
    case "${STATUS}" in completed|cancelled|finished|failed|stopped) break ;; esac
    sleep 1
done
[ "${STATUS}" = "completed" ] || { print_error "The run ended ${STATUS}"; exit 1; }
OFFERED=$(tail -n 1 "${PROVIDER_LOG}" | jq -c '.tools')
echo "  offered: ${OFFERED}"
[ "$(echo "${OFFERED}" | jq -c '.[] | select(.name == "calculate") | .parameters.required')" = '["expression","variables"]' ] \
    || { print_error "calculate was not shown its inputs: ${OFFERED}"; exit 1; }
[ "$(echo "${OFFERED}" | jq -r '.[] | select(.name == "calculate") | .parameters.properties.expression.type')" = "string" ] \
    || { print_error "calculate's expression is not a string: ${OFFERED}"; exit 1; }
[ "$(echo "${OFFERED}" | jq -c '.[] | select(.name == "country_code") | .parameters.properties | keys')" = '["country_name"]' ] \
    || { print_error "country_code's fixed code_type was shown, or country_name was not: ${OFFERED}"; exit 1; }
[ "$(tail -n 1 "${PROVIDER_LOG}" | jq -c '[.stream, .authorized]')" = '[false,true]' ] \
    || { print_error "Expected unstreamed authorized request: $(cat "${PROVIDER_LOG}")"; exit 1; }
print_success "calculate shows expression and variables; country_code shows country_name and not its fixed code_type ✓"
