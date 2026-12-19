#!/bin/bash
# E2E Test: testing a connection (POST /connections/{id}/test and
# POST /connections/test).
#
# A test makes one cheap request through the connection the way a run's
# request goes: seal, the base-URL pin, the egress policy and the address
# guard. Here:
#
#   1. Which types can be tested is on each type (`testable`).
#   2. An HTTP type (anthropic_api_key, stood in for by a local provider that
#      takes one key and refuses the rest): the right key is `ok` and makes
#      the connection ACTIVE, a wrong one `refused` and INVALID_CREDENTIALS.
#      A second test within 5 seconds is refused with 429.
#   3. The same before saving (POST /connections/test): `ok`, and nothing is
#      stored.
#   4. PostgreSQL through the database boundary: the right password `ok`, a
#      wrong one `refused`, a closed port `unreachable` with the status left
#      as it was.
#   5. Neither a key nor the provider's body is in an answer or the log.
#
# Prerequisites: Postgres (a superuser to make a role), docker (an isolated
# Valkey), python3, jq, curl.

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

TEST_DB_SERVER="conn_test_e2e_server_$$"
TEST_DB_RUNTIME="conn_test_e2e_runtime_$$"
TEST_DB_TENANT="conn_test_e2e_tenant_$$"
TEST_ROLE="conn_test_e2e_role_$$"
TEST_ROLE_PASSWORD="p@ss/w%rd-$$"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17760}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18761}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18762}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18763}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18764}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16396}"
PROVIDER_PORT="${PROVIDER_PORT:-17769}"
TEST_DATA_DIR="$(mktemp -d -t runtara_conn_test_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
PROVIDER_PID=""
VALKEY_CONTAINER=""
TENANT="conn_test_e2e"
GOOD_KEY="good-key-$$"
BAD_KEY="bad-key-$$"
PROVIDER_SECRET_BODY="provider-body-$$"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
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
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_TENANT}" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP ROLE IF EXISTS ${TEST_ROLE}" >/dev/null 2>&1 || true
    rm -rf "${TEST_DATA_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"

save() {
    python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" "$1" \
        | jq -r '.connection_id // .connectionId // .data.id // empty'
}

# The test's answer and its HTTP status on a last line.
test_saved() {
    curl -sS --max-time 60 -w '\n%{http_code}' -X POST "${API}/connections/$1/test"
}

expect_test() {
    local answer="$1" status="$2" result="$3" connection_status="$4" label="$5"
    local body="${answer%$'\n'*}" code="${answer##*$'\n'}"
    [ "${code}" = "${status}" ] \
        || { print_error "${label}: HTTP ${code}, not ${status}: ${body}"; exit 1; }
    [ "$(echo "${body}" | jq -r '.data.result')" = "${result}" ] \
        || { print_error "${label}: not ${result}: ${body}"; grep -iE 'seal.audit' "${TEST_LOG}" | tail -2 | grep -oE '"op":"[a-z]*"|"outcome":"[a-z]*"|"code":"?[A-Z_a-z]*"?|"pg_auth":"?[a-z-]*"?'; exit 1; }
    [ "$(echo "${body}" | jq -r '.data.status // "none"')" = "${connection_status}" ] \
        || { print_error "${label}: status not ${connection_status}: ${body}"; exit 1; }
    for secret in "${GOOD_KEY}" "${BAD_KEY}" "${PROVIDER_SECRET_BODY}" "${TEST_ROLE_PASSWORD}"; do
        if echo "${body}" | grep -qF "${secret}"; then
            print_error "${label}: the answer holds a secret or the provider's body"; exit 1
        fi
    done
    echo "  ${label}: ${result} ✓"
}

start_provider() {
    PROVIDER_PORT="${PROVIDER_PORT}" GOOD_KEY="${GOOD_KEY}" BODY="${PROVIDER_SECRET_BODY}" \
    python3 - <<'PY' &
import http.server, os
good, body = os.environ["GOOD_KEY"], os.environ["BODY"].encode()

class Provider(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        # Whatever header seal put the key in, it is the key the provider took.
        accepted = any(good in value for value in self.headers.values())
        self.send_response(200 if accepted else 401)
        self.send_header("content-type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"data":[],"note":"' + body + b'"}')

    def log_message(self, *args):
        pass

http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["PROVIDER_PORT"])), Provider).serve_forever()
PY
    PROVIDER_PID=$!
}

start_server() {
    RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
    RUNTARA_DATABASE_CONNECTION_GUARD=off RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8,::1/128" \
    RUNTARA_DATABASE_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_RUNTIME}" \
    TENANT_ID="${TENANT}" \
    SERVER_HOST=127.0.0.1 \
    SERVER_PORT="${TEST_PORT_PUBLIC}" \
    RUNTARA_CORE_PORT="${TEST_CORE_PORT}" \
    RUNTARA_ENVIRONMENT_PORT="${TEST_ENV_PORT}" \
    RUNTARA_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT}" \
    RUNTARA_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT}" \
    RUNTARA_AGENT_COMPONENTS_DIR="${COMPONENTS_DIR}" \
    RUNTARA_STAND_IN_API_BASES="anthropic_api_key=http://127.0.0.1:${PROVIDER_PORT}" \
    DATA_DIR="${TEST_DATA_DIR}" \
    RUST_LOG="info" \
    AUTH_PROVIDER=local \
    RUNTARA_PROXY_ALLOWED_HOSTS="127.0.0.1,${POSTGRES_HOST}" \
    RUNTARA_PROXY_ALLOW_HTTP_HOSTS="127.0.0.1,${POSTGRES_HOST}" \
    VALKEY_HOST=127.0.0.1 \
    VALKEY_PORT="${TEST_VALKEY_PORT}" \
    OTEL_SDK_DISABLED=true \
    RUNTARA_DEV_MODE=false \
    SQLX_OFFLINE="${SQLX_OFFLINE}" \
    "${RUNTARA_SERVER_BIN}" >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!
    for _ in {1..60}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
            return 0
        fi
        sleep 1
        kill -0 "${SERVER_PID}" 2>/dev/null || { print_error "Server exited during boot."; tail -30 "${TEST_LOG}"; exit 1; }
    done
    print_error "Server did not become healthy."; tail -30 "${TEST_LOG}"; exit 1
}

echo "==============================================================="
echo "E2E Test: testing a connection"
echo "==============================================================="

if [ ! -x "${RUNTARA_SERVER_BIN}" ]; then
    print_step "Building runtara-server (debug)..."
    SQLX_OFFLINE="${SQLX_OFFLINE}" cargo build -p runtara-server --bin runtara-server >&2
fi
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 \
    || { print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker is required (an isolated Valkey)"; exit 1; }

print_step "Starting Valkey, the stand-in provider, the databases and the server..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do (echo > "/dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}") 2>/dev/null && break; sleep 0.5; done
start_provider
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_TENANT}" >/dev/null
psql_quiet -d postgres -c "CREATE ROLE ${TEST_ROLE} LOGIN PASSWORD '${TEST_ROLE_PASSWORD}'" >/dev/null
SERVER_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"
start_server

# --- 1 ------------------------------------------------------------------
print_step "1. Each type says whether it can be tested..."
[ "$(curl -sS "${API}/connections/types/anthropic_api_key" | jq -r '(.connectionType // .data // .) | .testable')" = "true" ] \
    || { print_error "anthropic_api_key is not testable"; exit 1; }
[ "$(curl -sS "${API}/connections/types/http_bearer" | jq -r '(.connectionType // .data // .) | .testable')" = "false" ] \
    || { print_error "http_bearer is testable"; exit 1; }
print_success "anthropic_api_key can be tested; http_bearer cannot"

# --- 2 ------------------------------------------------------------------
print_step "2. An HTTP type: accepted, refused, and once in 5 seconds..."
GOOD=$(save "{\"title\":\"good key\",\"integrationId\":\"anthropic_api_key\",\"connectionParameters\":{\"api_key\":\"${GOOD_KEY}\"}}")
BAD=$(save "{\"title\":\"bad key\",\"integrationId\":\"anthropic_api_key\",\"connectionParameters\":{\"api_key\":\"${BAD_KEY}\"}}")
[ -n "${GOOD}" ] && [ -n "${BAD}" ] || { print_error "the connections were not saved"; exit 1; }
expect_test "$(test_saved "${GOOD}")" 200 ok ACTIVE "right key"
expect_test "$(test_saved "${BAD}")" 200 refused INVALID_CREDENTIALS "wrong key"
ANSWER=$(test_saved "${GOOD}")
[ "${ANSWER##*$'\n'}" = "429" ] || { print_error "a second test within 5 seconds was not refused: ${ANSWER}"; exit 1; }
[ "$(curl -sS -o /dev/null -w '%{http_code}' -X POST "${API}/connections/$(uuidgen | tr 'A-Z' 'a-z')/test")" = "404" ] \
    || { print_error "a connection that does not exist was tested"; exit 1; }
print_success "a test's answer moves the status, once in 5 seconds"

# --- 3 ------------------------------------------------------------------
print_step "3. Before it is saved..."
BEFORE=$(curl -sS "${API}/connections" | jq '[(.data // .connections // .)[]?] | length')
ANSWER=$(python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" --test --status \
    "{\"title\":\"unsaved\",\"integrationId\":\"anthropic_api_key\",\"connectionParameters\":{\"api_key\":\"${GOOD_KEY}\"}}")
expect_test "${ANSWER}" 200 ok none "unsaved, right key"
AFTER=$(curl -sS "${API}/connections" | jq '[(.data // .connections // .)[]?] | length')
[ "${BEFORE}" = "${AFTER}" ] || { print_error "testing an unsaved connection stored one"; exit 1; }
print_success "an unsaved connection is tested, and nothing is stored"

# --- 4 ------------------------------------------------------------------
print_step "4. PostgreSQL: accepted, refused, unreachable..."
pg() {
    save "{\"title\":\"$1\",\"integrationId\":\"postgres\",\"connectionParameters\":{
        \"host\":\"127.0.0.1\",\"port\":$2,\"database\":\"${TEST_DB_TENANT}\",
        \"username\":\"${TEST_ROLE}\",\"database_url\":\"$3\",\"sslmode\":\"disable\"}}"
}
PG_GOOD=$(pg "pg good" "${POSTGRES_PORT}" "${TEST_ROLE_PASSWORD}")
PG_BAD=$(pg "pg bad" "${POSTGRES_PORT}" "not-the-password")
PG_CLOSED=$(pg "pg closed" 1 "${TEST_ROLE_PASSWORD}")
[ -n "${PG_GOOD}" ] && [ -n "${PG_BAD}" ] && [ -n "${PG_CLOSED}" ] \
    || { print_error "the PostgreSQL connections were not saved"; exit 1; }
expect_test "$(test_saved "${PG_GOOD}")" 200 ok ACTIVE "right password"
expect_test "$(test_saved "${PG_BAD}")" 200 refused INVALID_CREDENTIALS "wrong password"
HELD=$(curl -sS "${API}/connections/${PG_CLOSED}" | jq -r '(.data // .connection // .) | .status')
expect_test "$(test_saved "${PG_CLOSED}")" 200 unreachable "${HELD}" "closed port"
print_success "PostgreSQL is tested through the database boundary"

# --- 5 ------------------------------------------------------------------
print_step "5. Nothing secret is logged..."
for secret in "${GOOD_KEY}" "${BAD_KEY}" "${PROVIDER_SECRET_BODY}" "${TEST_ROLE_PASSWORD}"; do
    if grep -qF "${secret}" "${TEST_LOG}"; then
        print_error "the log holds a secret or the provider's body"; exit 1
    fi
done
print_success "no key, password or provider body in the log"

echo
print_success "testing a connection: all checks passed"
