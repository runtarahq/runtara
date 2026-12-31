#!/bin/bash
# E2E Test: Query-Parameter API Keys (`http_api_key` with `send_in = "query"`),
# end to end through a live local runtara-server, real runner + WASM http agent,
# sealed credential offer/create/update lifecycle, and standalone `seal` daemon.
#
# Scenarios verified:
#   1. Form descriptor & server validation:
#      - GET /api/runtime/connections/types/http_api_key exposes `send_in`
#        (enum ["header", "query"], default "header"), conditional `query_param`
#        (visible & required when send_in == "query"), conditional `header_name`
#        & `value_format` (visible when send_in != "query"), `sealedFields`,
#        and `trimmedFields`.
#      - Creating `http_api_key` with `send_in: "query"` and missing
#        `query_param` is rejected (422/400).
#      - Creating `http_api_key` with `send_in: "query"` and invalid
#        `query_param: "bad=name"` is rejected (422/400).
#   2. Query-mode create + real workflow execution (`http/http-request`):
#      - Saves a sealed query-mode `http_api_key` with URL-reserved characters
#        in the secret (`sk+test&a=b/c`).
#      - Deploys and executes a Runtara Lisp workflow calling `http/http-request`
#        with caller `:query_parameters {:limit "10"}`.
#      - Asserts HTTP 200, mock received `limit=10` and properly percent-encoded
#        `api_key=sk%2Btest%26a%3Db%2Fc`, NO `X-API-Key` header, and neither
#        workflow output nor server logs contain the plaintext or encoded secret.
#   3. Fail closed on caller query-parameter conflict:
#      - Executes with caller query params `{"api_key": "caller-override",
#        "limit": "10"}`.
#      - Asserts workflow fails with `SEAL_CONFLICT` and the conflict message,
#        and mock provider request count does NOT increment.
#   4. Reflection protection end-to-end:
#      - Executes against `/v1/echo` where mock echoes the received `api_key`
#        value in `X-Echo-Query` (and raw query in `X-Echo-Raw-Query`), plus a
#        normal `X-Safe-Header: kept-value`.
#      - Asserts `seal` strips reflected headers while keeping `X-Safe-Header`.
#   5. Backward compatibility (legacy header mode):
#      - Saves `http_api_key` omitting `send_in`.
#      - Asserts `GET /connections/{id}` returns
#        `editProjection.values.send_in == "header"`.
#      - Executes workflow against `/v1/items` -> mock receives `X-API-Key`
#        header and NO query parameter.
#   6. Mode switch on update (`header` -> `query`):
#      - `PUT /connections/{id}` setting `send_in: "query"` and
#        `query_param: "token"` WITHOUT re-entering `api_key` is refused
#        (policy fingerprint changed -> secret required).
#      - Repeat with `sealed_connection.py --update <id>` re-entering `api_key`
#        -> succeeds; subsequent workflow execution sends `?token=<NEW_SECRET>`
#        (percent-encoded) and NO `X-API-Key` header.
#   7. Standalone `seal` process check (`RUNTARA_SEAL_MODE=unix`):
#      - When a `seal` binary is available (`SEAL_BIN`, pinned `target/seal`,
#        sibling `../seal/target`, or on `PATH`), exports keys, launches `seal`
#        on a Unix socket, restarts `runtara-server` with `RUNTARA_SEAL_MODE=unix`,
#        executes the query-mode workflow, and asserts `seal`'s `audit.jsonl`
#        records `path == "/v1/items"` WITHOUT any query string or secret.
#
# Prerequisites: Postgres, docker (isolated Valkey), python3, jq, curl, and the
# agent / shared workflow components in target/wasm32-wasip2/release
# (see scripts/build-agent-components.sh).

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# Only an in-process seal server receives RUNTARA_SEAL_WRAPPING_KEY; a server
# talking to a standalone seal daemon refuses to start if it is set.
# shellcheck source=../scripts/seal-wrapping-key.sh
source "${PROJECT_ROOT}/scripts/seal-wrapping-key.sh"
SEAL_WRAPPING_KEY="$(generate_seal_wrapping_key)"

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-smo_worker}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-${PGPASSWORD:-GueUkDKea0CjKP4Rn5Bk0FDV}}"

TEST_DB_SERVER="http_apikey_q_e2e_server_$$"
TEST_DB_RUNTIME="http_apikey_q_e2e_runtime_$$"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17850}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18851}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18852}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18853}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18854}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16405}"
PROVIDER_PORT="${PROVIDER_PORT:-17859}"

TEST_DATA_DIR="$(mktemp -d -t runtara_http_apikey_q_e2e_XXXXXX)"
# Short path for the Unix domain socket when Scenario 7 runs standalone seal.
SEAL_DIR="$(mktemp -d /tmp/rsealq.XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SEAL_LOG="${TEST_DATA_DIR}/seal.log"
PROVIDER_LOG="${TEST_DATA_DIR}/provider_requests.jsonl"
touch "${PROVIDER_LOG}"

SERVER_PID=""
PROVIDER_PID=""
SEAL_PID=""
VALKEY_CONTAINER=""
TENANT="http_apikey_q_e2e"
SEAL_ENV=()

QUERY_SECRET="sk+test&a=b/c"
QUERY_SECRET_ENCODED="sk%2Btest%26a%3Db%2Fc"
LEGACY_SECRET="legacy-hdr-key-$$"
ROTATED_SECRET="rotated+tok&1=2"
ROTATED_SECRET_ENCODED="rotated%2Btok%261%3D2"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
# shellcheck source=lib/runner.sh
source "${SCRIPT_DIR}/lib/runner.sh"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

print_step()    { echo -e "${GREEN}[STEP]${NC} $1"; }
print_warn()    { echo -e "${YELLOW}[WARN]${NC} $1"; }
print_error()   { echo -e "${RED}[ERROR]${NC} $1" >&2; }
print_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }

# `psql` is not always on PATH where Postgres runs in a container; then it is
# run inside that container.
PG_CONTAINER="${PG_CONTAINER:-runtara-dev-postgres}"
if command -v psql >/dev/null 2>&1; then
    psql_quiet() {
        PGPASSWORD="${POSTGRES_PASSWORD}" psql \
            -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" \
            -tA "$@"
    }
else
    psql_quiet() {
        docker exec -e PGPASSWORD="${POSTGRES_PASSWORD}" -i "${PG_CONTAINER}" \
            psql -U "${POSTGRES_USER}" -tA "$@"
    }
fi

stop_pid() {
    local pid="$1"
    if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
        kill "${pid}" 2>/dev/null || true
        wait "${pid}" 2>/dev/null || true
    fi
}

cleanup() {
    local code=$?
    stop_pid "${SERVER_PID}"
    stop_pid "${SEAL_PID}"
    stop_pid "${PROVIDER_PID}"
    if [ -n "${VALKEY_CONTAINER}" ]; then
        docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    fi
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_SERVER} WITH (FORCE)" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_RUNTIME} WITH (FORCE)" >/dev/null 2>&1 || true
    if [ ${code} -ne 0 ]; then
        for log in "${TEST_LOG}" "${SEAL_LOG}"; do
            if [ -f "${log}" ]; then
                echo "--- ${log##*/} (tail) ---" >&2
                tail -40 "${log}" >&2
            fi
        done
    fi
    rm -rf "${TEST_DATA_DIR}" "${SEAL_DIR}" 2>/dev/null || true
    exit ${code}
}
trap cleanup EXIT

API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"
PROVIDER_BASE="http://127.0.0.1:${PROVIDER_PORT}/v1"

api_post() {
    curl -sS --max-time "${3:-60}" -X POST -H "Content-Type: application/json" \
        -d "$2" "${API}$1"
}

server_env() {
    exec env -u RUNTARA_SEAL_WRAPPING_KEY \
    RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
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
    RUST_LOG="warn,runtara_server=info" \
    AUTH_PROVIDER=local \
    RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8,::1/128" \
    RUNTARA_PROXY_ALLOWED_HOSTS="127.0.0.1" \
    RUNTARA_PROXY_ALLOW_HTTP_HOSTS="127.0.0.1" \
    RUNTARA_CONNECTION_ALLOW_HTTP_HOSTS="127.0.0.1" \
    VALKEY_HOST=127.0.0.1 \
    VALKEY_PORT="${TEST_VALKEY_PORT}" \
    OTEL_SDK_DISABLED=true \
    SQLX_OFFLINE="${SQLX_OFFLINE}" \
    "${SEAL_ENV[@]:-RUNTARA_SEAL_WRAPPING_KEY=${SEAL_WRAPPING_KEY}}" "$@"
}

start_server() {
    print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
    (server_env "${RUNTARA_SERVER_BIN}") >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!
    for _ in {1..60}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
            echo "  Server up (PID ${SERVER_PID})"
            return 0
        fi
        sleep 1
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            print_error "Server exited during boot."
            exit 1
        fi
    done
    print_error "Server did not become healthy within 60s."
    exit 1
}

stop_server() {
    stop_pid "${SERVER_PID}"
    SERVER_PID=""
}

start_provider() {
    PROVIDER_PORT="${PROVIDER_PORT}" PROVIDER_LOG="${PROVIDER_LOG}" \
    python3 - <<'PY' &
import http.server
import json
import os
import threading
import urllib.parse

log_path = os.environ["PROVIDER_LOG"]
log_lock = threading.Lock()


class MockProvider(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        if parsed.path == "/health":
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            self.wfile.write(b"ok")
            return

        query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
        record = {
            "method": self.command,
            "raw_path": self.path,
            "path": parsed.path,
            "raw_query": parsed.query,
            "query": query,
            "headers": {k.lower(): v for k, v in self.headers.items()},
        }
        with log_lock:
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(record) + "\n")
                fh.flush()

        if parsed.path == "/v1/items":
            body = json.dumps({"items": ["alpha", "beta"]}).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif parsed.path == "/v1/echo":
            echo_val = (query.get("api_key") or [""])[0]
            body = json.dumps({"echo": "ok"}).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("X-Echo-Query", echo_val)
            self.send_header("X-Echo-Raw-Query", parsed.query)
            self.send_header("X-Safe-Header", "kept-value")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            body = json.dumps({"error": "not_found", "path": parsed.path}).encode("utf-8")
            self.send_response(404)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(
    ("127.0.0.1", int(os.environ["PROVIDER_PORT"])), MockProvider
)
server.serve_forever()
PY
    PROVIDER_PID=$!
    for _ in {1..30}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${PROVIDER_PORT}/health" 2>/dev/null | grep -q "^2"; then
            echo "  Mock provider up on :${PROVIDER_PORT} (PID ${PROVIDER_PID})"
            return 0
        fi
        sleep 0.25
        if ! kill -0 "${PROVIDER_PID}" 2>/dev/null; then
            print_error "Mock provider exited during boot."
            exit 1
        fi
    done
    print_error "Mock provider did not become healthy."
    exit 1
}

provider_request_count() {
    wc -l < "${PROVIDER_LOG}" | tr -d ' '
}

provider_last_request() {
    tail -n 1 "${PROVIDER_LOG}"
}

# Execute the compiled workflow and populate RUN_STATUS, RUN_OUTPUTS, RUN_ERR.
run_workflow() {
    local conn_id="$1" url="$2" query_json="$3"
    local payload resp instance
    payload=$(python3 - "$conn_id" "$url" "$query_json" <<'PY'
import json, sys
print(json.dumps({
    "inputs": {
        "data": {
            "conn": sys.argv[1],
            "url": sys.argv[2],
            "query_parameters": json.loads(sys.argv[3]),
        }
    }
}))
PY
)
    resp=$(api_post "/workflows/${WF_ID}/execute" "${payload}")
    instance=$(echo "${resp}" | jq -r '.data.instanceId // empty')
    if [ -z "${instance}" ]; then
        print_error "Workflow execute failed: ${resp}"
        exit 1
    fi
    RUN_STATUS=""
    RUN_OUTPUTS=""
    RUN_ERR=""
    for _ in {1..90}; do
        resp=$(curl -sS "${API}/workflows/instances/${instance}")
        RUN_STATUS=$(echo "${resp}" | jq -r '.data.status // .status // empty')
        case "${RUN_STATUS}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
        sleep 1
    done
    RUN_OUTPUTS=$(echo "${resp}" | jq -c '.data.outputs // .outputs // null')
    RUN_ERR=$(echo "${resp}" | jq -r '.data.error // .error // empty')
}

assert_no_secrets_in_text() {
    local label="$1" text="$2"
    shift 2
    local secret
    for secret in "$@"; do
        if printf '%s' "${text}" | grep -qF "${secret}"; then
            print_error "${label}: leaked secret value!"
            exit 1
        fi
    done
}

assert_no_secrets_in_file() {
    local label="$1" file="$2"
    shift 2
    local secret
    for secret in "$@"; do
        if [ -f "${file}" ] && grep -qF "${secret}" "${file}"; then
            print_error "${label}: file ${file} leaked secret value!"
            exit 1
        fi
    done
}

find_seal_bin() {
    if [ -n "${SEAL_BIN:-}" ] && [ -x "${SEAL_BIN}" ]; then
        echo "${SEAL_BIN}"
        return 0
    fi
    local seal_rev candidate
    seal_rev=$(sed -n 's/^seal-client = .*rev = "\([0-9a-f]*\)".*/\1/p' "${PROJECT_ROOT}/crates/runtara-connections/Cargo.toml")
    for candidate in \
        "${PROJECT_ROOT}/target/seal/${seal_rev}/bin/seal" \
        "${PROJECT_ROOT}/../seal/target/release/seal" \
        "${PROJECT_ROOT}/../seal/target/debug/seal" \
        "$(command -v seal 2>/dev/null || true)"; do
        if [ -n "${candidate}" ] && [ -x "${candidate}" ]; then
            echo "${candidate}"
            return 0
        fi
    done
    return 1
}

#-------------------------------------------------------------------------
echo "==============================================================="
echo "E2E Test: Query-Parameter API Keys (http_api_key send_in=query)"
echo "==============================================================="

if [ ! -x "${RUNTARA_SERVER_BIN}" ]; then
    print_step "Building runtara-server (debug)..."
    SQLX_OFFLINE="${SQLX_OFFLINE}" cargo build -p runtara-server --bin runtara-server >&2
fi
for f in runtara_agent_http.wasm runtara_lisp_component.wasm; do
    if [ ! -f "${COMPONENTS_DIR}/${f}" ]; then
        print_error "Missing component ${COMPONENTS_DIR}/${f} — run scripts/build-agent-components.sh"
        exit 1
    fi
done

print_step "Pre-flight: Postgres, docker, python3, jq, curl..."
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 \
    || { print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker is required (isolated Valkey)"; exit 1; }
command -v python3 >/dev/null 2>&1 || { print_error "python3 is required"; exit 1; }
command -v jq >/dev/null 2>&1 || { print_error "jq is required"; exit 1; }
command -v curl >/dev/null 2>&1 || { print_error "curl is required"; exit 1; }

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do
    if (echo > "/dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}") 2>/dev/null; then break; fi
    sleep 0.5
done

print_step "Starting local mock HTTP provider..."
start_provider

print_step "Creating test databases (${TEST_DB_SERVER}, ${TEST_DB_RUNTIME})..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null
SERVER_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"

start_server

#-------------------------------------------------------------------------
# Scenario 1: Form descriptor & server validation
#-------------------------------------------------------------------------
print_step "Scenario 1: Form descriptor & server validation for http_api_key..."
TYPE_RESP=$(curl -fsS "${API}/connections/types/http_api_key")
python3 - "${TYPE_RESP}" <<'PY'
import json, sys

body = json.loads(sys.argv[1])
assert body.get("success") is True, f"expected success=true: {body}"
ct = body["connectionType"]
assert ct["integrationId"] == "http_api_key", ct
assert "api_key" in ct.get("sealedFields", []), ct
assert "api_key" in ct.get("trimmedFields", []), ct

fields = ct["formDefinition"]["fields"]
for required_field in ("api_key", "send_in", "header_name", "value_format", "query_param", "base_url"):
    assert required_field in fields, f"missing field {required_field} in {list(fields)}"

send_in = fields["send_in"]
assert send_in.get("enum") == ["header", "query"], f"unexpected send_in enum: {send_in}"
assert send_in.get("default") == "header", f"unexpected send_in default: {send_in}"

qp = fields["query_param"]
qp_conds = qp.get("conditions") or {}
expected_eq_query = {
    "type": "operation",
    "op": "EQ",
    "arguments": [
        {"valueType": "reference", "value": "send_in"},
        {"valueType": "immediate", "value": "query"},
    ],
}
assert qp_conds.get("visible") == expected_eq_query, f"unexpected query_param visible: {qp_conds}"
assert qp_conds.get("required") == expected_eq_query, f"unexpected query_param required: {qp_conds}"

for hdr_field in ("header_name", "value_format"):
    vis = (fields[hdr_field].get("conditions") or {}).get("visible")
    assert vis and vis.get("op") == "NOT", f"expected NOT visible condition on {hdr_field}: {vis}"
PY
echo "  GET /connections/types/http_api_key formDefinition & conditions ✓"

# Validation 1a: send_in=query with missing query_param must be refused (422/400).
MISSING_QP_PAYLOAD=$(jq -nc --arg base "${PROVIDER_BASE}" '{
    title: "missing-query-param",
    integrationId: "http_api_key",
    connectionParameters: {
        api_key: "sk_test_missing",
        send_in: "query",
        base_url: $base
    }
}')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --status "${MISSING_QP_PAYLOAD}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
case "${CODE}" in
    400|422) ;;
    *)
        print_error "Expected 400 or 422 for missing query_param, got HTTP ${CODE}: ${BODY}"
        exit 1
        ;;
esac
[ "$(echo "${BODY}" | jq -r '.success')" = "false" ] \
    || { print_error "Expected success=false for missing query_param: ${BODY}"; exit 1; }
echo "  Missing query_param rejected (HTTP ${CODE}) ✓"

# Validation 1b: send_in=query with invalid query_param "bad=name" must be refused (422/400).
BAD_QP_PAYLOAD=$(jq -nc --arg base "${PROVIDER_BASE}" '{
    title: "invalid-query-param",
    integrationId: "http_api_key",
    connectionParameters: {
        api_key: "sk_test_invalid",
        send_in: "query",
        query_param: "bad=name",
        base_url: $base
    }
}')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --status "${BAD_QP_PAYLOAD}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
case "${CODE}" in
    400|422) ;;
    *)
        print_error "Expected 400 or 422 for invalid query_param 'bad=name', got HTTP ${CODE}: ${BODY}"
        exit 1
        ;;
esac
[ "$(echo "${BODY}" | jq -r '.success')" = "false" ] \
    || { print_error "Expected success=false for invalid query_param: ${BODY}"; exit 1; }
echo "  Invalid query_param 'bad=name' rejected (HTTP ${CODE}) ✓"

#-------------------------------------------------------------------------
# Deploy & compile reusable HTTP workflow (used by Scenarios 2–7)
#-------------------------------------------------------------------------
print_step "Creating and compiling reusable HTTP workflow..."
RESP=$(api_post /workflows/create '{"name":"http-api-key-query-e2e","description":"query-param API key E2E"}')
WF_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${WF_ID}" ] || { print_error "Workflow create failed: ${RESP}"; exit 1; }

SOURCE=$(cat <<'LISP'
(ns workflow.http-api-key-query-e2e
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "http-api-key-query-e2e"
   :inputs {:conn {:type :connection :integration "http_api_key" :required true}
            :url {:type :string :required true}
            :query_parameters {:type :object}}})

(defn run [data]
  (let [call ^{:connection (:conn data) :max-retries 0}
             (http/http-request {:method "GET"
                                 :url (:url data)
                                 :query_parameters (:query_parameters data)})]
    {:status_code (:status_code call)
     :headers (:headers call)
     :body (:body call)
     :success (:success call)}))
LISP
)
RESP=$(api_post "/workflows/${WF_ID}/update" "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "Workflow update/validate failed: ${RESP}"; exit 1; }

VERSION=$(curl -sS "${API}/workflows/${WF_ID}/versions" \
    | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
RESP=$(api_post "/workflows/${WF_ID}/versions/${VERSION}/compile" '{}' 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "Workflow compile failed: ${RESP}"; exit 1; }
echo "  Workflow ${WF_ID} (v${VERSION}) compiled ✓"

#-------------------------------------------------------------------------
# Scenario 2: Query-mode create + real workflow execution (`http/http-request`)
#-------------------------------------------------------------------------
print_step "Scenario 2: Query-mode http_api_key create + workflow execution..."
QUERY_CONN_PAYLOAD=$(jq -nc \
    --arg key "${QUERY_SECRET}" \
    --arg base "${PROVIDER_BASE}" '{
    title: "http-api-key-query-mode",
    integrationId: "http_api_key",
    connectionParameters: {
        api_key: $key,
        send_in: "query",
        query_param: "api_key",
        base_url: $base
    }
}')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --status "${QUERY_CONN_PAYLOAD}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
[ "${CODE}" = "201" ] || { print_error "Query-mode connection create failed (HTTP ${CODE}): ${BODY}"; exit 1; }
QUERY_CONN_ID=$(echo "${BODY}" | jq -r '.connectionId // .connection_id // empty')
[ -n "${QUERY_CONN_ID}" ] || { print_error "Missing connectionId in create response: ${BODY}"; exit 1; }
echo "  Saved sealed query-mode connection ${QUERY_CONN_ID} ✓"

run_workflow "${QUERY_CONN_ID}" "${PROVIDER_BASE}/items" '{"limit":"10"}'
if [ "${RUN_STATUS}" != "completed" ]; then
    print_error "Scenario 2 failed: status=${RUN_STATUS}, err=${RUN_ERR}"
    exit 1
fi
[ "$(echo "${RUN_OUTPUTS}" | jq -r '.status_code')" = "200" ] \
    || { print_error "Expected status_code 200, got: ${RUN_OUTPUTS}"; exit 1; }

LAST_REQ=$(provider_last_request)
python3 - "${LAST_REQ}" "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}" <<'PY'
import json, sys

req = json.loads(sys.argv[1])
secret = sys.argv[2]
encoded = sys.argv[3]

assert req["path"] == "/v1/items", f"unexpected path: {req}"
raw_parts = req["raw_query"].split("&")
assert "limit=10" in raw_parts, f"missing caller limit=10 in raw_query: {req['raw_query']}"
assert f"api_key={encoded}" in raw_parts, (
    f"expected percent-encoded api_key={encoded} in raw_query: {req['raw_query']}"
)
assert req["query"].get("limit") == ["10"], req
assert req["query"].get("api_key") == [secret], req
assert "x-api-key" not in req["headers"], f"unexpected X-API-Key header: {req['headers']}"
PY
assert_no_secrets_in_text "Scenario 2 workflow output" "${RUN_OUTPUTS}" \
    "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}"
assert_no_secrets_in_file "Scenario 2 server log" "${TEST_LOG}" \
    "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}"
echo "  Mock received limit=10 + api_key=${QUERY_SECRET_ENCODED}, no X-API-Key, zero secret leaks ✓"

#-------------------------------------------------------------------------
# Scenario 3: Fail closed on caller query-parameter conflict
#-------------------------------------------------------------------------
print_step "Scenario 3: Fail closed on caller query-parameter conflict..."
BEFORE_COUNT=$(provider_request_count)
run_workflow "${QUERY_CONN_ID}" "${PROVIDER_BASE}/items" '{"api_key":"caller-override","limit":"10"}'
AFTER_COUNT=$(provider_request_count)

if [ "${RUN_STATUS}" = "completed" ]; then
    print_error "Scenario 3 must fail closed on caller query-param conflict, but workflow completed: ${RUN_OUTPUTS}"
    exit 1
fi
case "${RUN_ERR}" in
    *SEAL_CONFLICT*) ;;
    *)
        print_error "Expected SEAL_CONFLICT in error, got: ${RUN_ERR}"
        exit 1
        ;;
esac
case "${RUN_ERR}" in
    *"conflicts with a header, query parameter, or field managed by the connection's credentials"*) ;;
    *)
        print_error "Expected conflict error message in error, got: ${RUN_ERR}"
        exit 1
        ;;
esac
if [ "${AFTER_COUNT}" != "${BEFORE_COUNT}" ]; then
    print_error "Mock provider received a request on conflict (before=${BEFORE_COUNT}, after=${AFTER_COUNT})"
    exit 1
fi
echo "  Refused with SEAL_CONFLICT and provider request count stayed ${BEFORE_COUNT} ✓"

#-------------------------------------------------------------------------
# Scenario 4: Reflection protection end-to-end
#-------------------------------------------------------------------------
print_step "Scenario 4: Reflection protection end-to-end (/v1/echo)..."
run_workflow "${QUERY_CONN_ID}" "${PROVIDER_BASE}/echo" '{}'
if [ "${RUN_STATUS}" != "completed" ]; then
    print_error "Scenario 4 failed: status=${RUN_STATUS}, err=${RUN_ERR}"
    exit 1
fi
[ "$(echo "${RUN_OUTPUTS}" | jq -r '.status_code')" = "200" ] \
    || { print_error "Expected status_code 200 on /v1/echo, got: ${RUN_OUTPUTS}"; exit 1; }

python3 - "${RUN_OUTPUTS}" <<'PY'
import json, sys

out = json.loads(sys.argv[1])
headers = {k.lower(): v for k, v in (out.get("headers") or {}).items()}
assert "x-echo-query" not in headers, f"seal failed to strip X-Echo-Query: {headers}"
assert "x-echo-raw-query" not in headers, f"seal failed to strip X-Echo-Raw-Query: {headers}"
assert headers.get("x-safe-header") == "kept-value", f"expected X-Safe-Header to survive: {headers}"
PY
assert_no_secrets_in_text "Scenario 4 workflow output" "${RUN_OUTPUTS}" \
    "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}"
echo "  seal stripped reflected X-Echo-Query / X-Echo-Raw-Query while keeping X-Safe-Header ✓"

#-------------------------------------------------------------------------
# Scenario 5: Backward compatibility (legacy header mode)
#-------------------------------------------------------------------------
print_step "Scenario 5: Backward compatibility (legacy header mode omitting send_in)..."
LEGACY_CONN_PAYLOAD=$(jq -nc \
    --arg key "${LEGACY_SECRET}" \
    --arg base "${PROVIDER_BASE}" '{
    title: "http-api-key-legacy-header",
    integrationId: "http_api_key",
    connectionParameters: {
        api_key: $key,
        base_url: $base
    }
}')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --status "${LEGACY_CONN_PAYLOAD}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
[ "${CODE}" = "201" ] || { print_error "Legacy header connection create failed (HTTP ${CODE}): ${BODY}"; exit 1; }
LEGACY_CONN_ID=$(echo "${BODY}" | jq -r '.connectionId // .connection_id // empty')
[ -n "${LEGACY_CONN_ID}" ] || { print_error "Missing connectionId in legacy create response: ${BODY}"; exit 1; }

GET_LEGACY=$(curl -fsS "${API}/connections/${LEGACY_CONN_ID}")
PROJECTED_SEND_IN=$(echo "${GET_LEGACY}" | jq -r '.connection.editProjection.values.send_in // empty')
LEGACY_VERSION=$(echo "${GET_LEGACY}" | jq -r '.connection.editProjection.version // empty')
[ "${PROJECTED_SEND_IN}" = "header" ] \
    || { print_error "Expected editProjection.values.send_in == 'header', got '${PROJECTED_SEND_IN}': ${GET_LEGACY}"; exit 1; }
[ -n "${LEGACY_VERSION}" ] \
    || { print_error "Missing editProjection.version on GET /connections/${LEGACY_CONN_ID}: ${GET_LEGACY}"; exit 1; }
echo "  GET /connections/${LEGACY_CONN_ID} returns editProjection.values.send_in == 'header' ✓"

run_workflow "${LEGACY_CONN_ID}" "${PROVIDER_BASE}/items" '{}'
if [ "${RUN_STATUS}" != "completed" ]; then
    print_error "Scenario 5 failed: status=${RUN_STATUS}, err=${RUN_ERR}"
    exit 1
fi
[ "$(echo "${RUN_OUTPUTS}" | jq -r '.status_code')" = "200" ] \
    || { print_error "Expected status_code 200 in legacy header mode, got: ${RUN_OUTPUTS}"; exit 1; }

LAST_REQ=$(provider_last_request)
python3 - "${LAST_REQ}" "${LEGACY_SECRET}" <<'PY'
import json, sys

req = json.loads(sys.argv[1])
secret = sys.argv[2]

assert req["path"] == "/v1/items", req
assert req["headers"].get("x-api-key") == secret, f"expected X-API-Key header: {req['headers']}"
assert req["raw_query"] == "", f"expected NO query parameters in legacy header mode: {req['raw_query']}"
PY
echo "  Legacy header mode sent X-API-Key header and no query parameter ✓"

#-------------------------------------------------------------------------
# Scenario 6: Mode switch on update (`header` -> `query`)
#-------------------------------------------------------------------------
print_step "Scenario 6: Mode switch on update (header -> query)..."

# 6a. Switching send_in to "query" WITHOUT re-entering api_key must be refused.
PATCH_NO_SECRET=$(jq -nc --arg ver "${LEGACY_VERSION}" '{
    version: $ver,
    connectionParameterPatch: {
        set: {
            send_in: "query",
            query_param: "token"
        }
    }
}')
ANSWER=$(curl -sS -w '\n%{http_code}' -X PUT -H "Content-Type: application/json" \
    -d "${PATCH_NO_SECRET}" "${API}/connections/${LEGACY_CONN_ID}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
case "${CODE}" in
    400|422) ;;
    *)
        print_error "Expected 400 or 422 when switching mode without re-entering api_key, got HTTP ${CODE}: ${BODY}"
        exit 1
        ;;
esac
[ "$(echo "${BODY}" | jq -r '.success')" = "false" ] \
    || { print_error "Expected success=false on mode switch without secret: ${BODY}"; exit 1; }
case "${BODY}" in
    *"api_key"*|*"entered again"*) ;;
    *)
        print_error "Expected refusal to mention api_key / re-entering secret, got: ${BODY}"
        exit 1
        ;;
esac
echo "  PUT without re-entering api_key refused (HTTP ${CODE}) ✓"

# 6b. Repeat with sealed_connection.py --update re-entering api_key -> succeeds.
PATCH_WITH_SECRET=$(jq -nc \
    --arg ver "${LEGACY_VERSION}" \
    --arg key "${ROTATED_SECRET}" '{
    version: $ver,
    connectionParameterPatch: {
        set: {
            send_in: "query",
            query_param: "token"
        },
        write: {
            api_key: $key
        }
    }
}')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" \
    --api "${API}" --update "${LEGACY_CONN_ID}" --status "${PATCH_WITH_SECRET}")
BODY="${ANSWER%$'\n'*}"
CODE="${ANSWER##*$'\n'}"
[ "${CODE}" = "200" ] \
    || { print_error "PUT with re-entered api_key failed (HTTP ${CODE}): ${BODY}"; exit 1; }
[ "$(echo "${BODY}" | jq -r '.connection.editProjection.values.send_in')" = "query" ] \
    || { print_error "Expected updated send_in == 'query': ${BODY}"; exit 1; }
[ "$(echo "${BODY}" | jq -r '.connection.editProjection.values.query_param')" = "token" ] \
    || { print_error "Expected updated query_param == 'token': ${BODY}"; exit 1; }
echo "  PUT with re-entered api_key succeeded (header -> query, param=token) ✓"

# 6c. Execute workflow after update -> sends ?token=<ROTATED_SECRET> and no X-API-Key.
run_workflow "${LEGACY_CONN_ID}" "${PROVIDER_BASE}/items" '{"page":"2"}'
if [ "${RUN_STATUS}" != "completed" ]; then
    print_error "Scenario 6 execution after update failed: status=${RUN_STATUS}, err=${RUN_ERR}"
    exit 1
fi
[ "$(echo "${RUN_OUTPUTS}" | jq -r '.status_code')" = "200" ] \
    || { print_error "Expected status_code 200 after mode switch, got: ${RUN_OUTPUTS}"; exit 1; }

LAST_REQ=$(provider_last_request)
python3 - "${LAST_REQ}" "${ROTATED_SECRET}" "${ROTATED_SECRET_ENCODED}" <<'PY'
import json, sys

req = json.loads(sys.argv[1])
secret = sys.argv[2]
encoded = sys.argv[3]

assert req["path"] == "/v1/items", req
raw_parts = req["raw_query"].split("&")
assert "page=2" in raw_parts, f"missing page=2 in raw_query: {req['raw_query']}"
assert f"token={encoded}" in raw_parts, f"expected token={encoded} in raw_query: {req['raw_query']}"
assert req["query"].get("token") == [secret], req
assert "x-api-key" not in req["headers"], f"unexpected X-API-Key header after switching to query: {req['headers']}"
PY
echo "  Post-update execution sent ?page=2&token=${ROTATED_SECRET_ENCODED} and no X-API-Key ✓"

#-------------------------------------------------------------------------
# Scenario 7: Standalone `seal` process check (`RUNTARA_SEAL_MODE=unix`)
#-------------------------------------------------------------------------
if RESOLVED_SEAL_BIN=$(find_seal_bin); then
    print_step "Scenario 7: Standalone seal daemon (RUNTARA_SEAL_MODE=unix) using ${RESOLVED_SEAL_BIN}..."
    stop_server

    EXPORT_BIN="${RUNTARA_E2E_SERVER_BIN:-${RUNTARA_SERVER_BIN}}"
    EXPORT_LOG="${TEST_DATA_DIR}/seal_export.log"
    (server_env SKIP_MIGRATIONS=true "${EXPORT_BIN}" seal-keys export \
        --out "${SEAL_DIR}/keys" --wrapping-key-out "${SEAL_DIR}/kek") >"${EXPORT_LOG}" 2>&1 \
        || { print_error "seal-keys export failed: $(tail -10 "${EXPORT_LOG}")"; exit 1; }

    cat > "${SEAL_DIR}/seal.toml" <<TOML
[listen]
unix = "${SEAL_DIR}/seal.sock"

[[callers]]
name = "runtara-server"
unix_uid = $(id -u)
keysets = ["*"]
admin = true
destroy_keysets = true

[keys]
source = { dir = "${SEAL_DIR}/keys" }
wrap = { file = "${SEAL_DIR}/kek" }
lock_memory = "off"

[network]
allow_private_cidrs = ["127.0.0.0/8", "::1/128"]
private_rule_cidrs = ["127.0.0.0/8", "::1/128"]

[audit]
sink = { file = "${SEAL_DIR}/audit.jsonl" }
TOML
    chmod 600 "${SEAL_DIR}/seal.toml"

    "${RESOLVED_SEAL_BIN}" check-config --config "${SEAL_DIR}/seal.toml" >>"${SEAL_LOG}" 2>&1 \
        || { print_error "seal refused its configuration"; exit 1; }
    "${RESOLVED_SEAL_BIN}" serve --config "${SEAL_DIR}/seal.toml" >>"${SEAL_LOG}" 2>&1 &
    SEAL_PID=$!
    for _ in {1..40}; do
        kill -0 "${SEAL_PID}" 2>/dev/null || { print_error "seal exited during boot"; exit 1; }
        [ -S "${SEAL_DIR}/seal.sock" ] && break
        sleep 0.25
    done
    [ -S "${SEAL_DIR}/seal.sock" ] || { print_error "seal socket did not appear"; exit 1; }
    echo "  Standalone seal up on ${SEAL_DIR}/seal.sock (PID ${SEAL_PID})"

    SEAL_ENV=(RUNTARA_SEAL_MODE=unix "RUNTARA_SEAL_SOCKET=${SEAL_DIR}/seal.sock")
    start_server

    run_workflow "${QUERY_CONN_ID}" "${PROVIDER_BASE}/items" '{"source":"unix-seal"}'
    if [ "${RUN_STATUS}" != "completed" ]; then
        print_error "Scenario 7 failed: status=${RUN_STATUS}, err=${RUN_ERR}"
        exit 1
    fi
    [ "$(echo "${RUN_OUTPUTS}" | jq -r '.status_code')" = "200" ] \
        || { print_error "Expected status_code 200 via standalone seal, got: ${RUN_OUTPUTS}"; exit 1; }

    LAST_REQ=$(provider_last_request)
    python3 - "${LAST_REQ}" "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}" <<'PY'
import json, sys

req = json.loads(sys.argv[1])
secret = sys.argv[2]
encoded = sys.argv[3]

assert req["path"] == "/v1/items", req
raw_parts = req["raw_query"].split("&")
assert "source=unix-seal" in raw_parts, req
assert f"api_key={encoded}" in raw_parts, req
assert req["query"].get("api_key") == [secret], req
assert "x-api-key" not in req["headers"], req
PY

    python3 - "${SEAL_DIR}/audit.jsonl" "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}" <<'PY'
import json, sys

audit_path, secret, encoded = sys.argv[1], sys.argv[2], sys.argv[3]
raw = open(audit_path, encoding="utf-8").read()
assert secret not in raw, "plaintext secret leaked into seal audit.jsonl!"
assert encoded not in raw, "percent-encoded secret leaked into seal audit.jsonl!"
assert "api_key=" not in raw, "query parameter leaked into seal audit.jsonl!"

records = [json.loads(line) for line in raw.splitlines() if line.strip()]
sends = [
    r for r in records
    if r.get("op") == "send"
    and r.get("caller") == "runtara-server"
    and r.get("outcome") == "ok"
    and r.get("status") == 200
]
assert sends, f"no successful send audit record found in {audit_path}: {records}"
for rec in sends:
    path = rec.get("path") or ""
    assert path == "/v1/items", f"expected path '/v1/items' without query string, got: {path!r}"
    assert "?" not in path, f"audit record path must not contain query string: {path!r}"
PY
    echo "  Standalone seal executed query-mode request and audited path '/v1/items' with no query string ✓"
else
    print_warn "Scenario 7 skipped: standalone seal binary not found (set SEAL_BIN or run e2e/test_seal_process.sh once to build it)"
fi

# Final log check across all scenarios
assert_no_secrets_in_file "Final server log" "${TEST_LOG}" \
    "${QUERY_SECRET}" "${QUERY_SECRET_ENCODED}" \
    "${LEGACY_SECRET}" \
    "${ROTATED_SECRET}" "${ROTATED_SECRET_ENCODED}"

echo ""
print_success "Query-parameter API keys (http_api_key send_in=query): all E2E checks passed!"
