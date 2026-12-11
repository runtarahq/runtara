#!/bin/bash
# E2E Test: postgres agent raw SQL capabilities (query / execute / execute-batch)
#
# Exercises the full PostgreSQL workflow SQL boundary (/v1/database + seal)
# against a self-contained server stack:
#
#   Leg 1  Main workflow:
#          execute DDL (CREATE TABLE IF NOT EXISTS)
#          -> execute-batch atomic inserts (3 rows)
#          -> execute computed UPDATE with a $1 param + RETURNING
#          -> execute advisory-locked CTE full-replace with a FILTER
#             aggregate (INSERT...SELECT...GROUP BY write-back)
#          -> query with CROSS JOIN (VALUES ...) and array_agg(... ORDER BY)
#             subscript
#   Leg 2  Run the same compiled binary AGAIN: the full-replace must not
#          duplicate derived rows (idempotent rebuild).
#   Leg 3  SIGTERM exactly-once: counter-bump execute -> delay; drain
#          mid-delay, restart, instance resumes; checkpoint-cache hit means
#          the bump applied exactly once.
#   Leg 4  CRON trigger fires the rebuild workflow through the Valkey trigger
#          stream.

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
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

TEST_DB_SERVER="pg_sql_e2e_server_$$"
TEST_DB_RUNTIME="pg_sql_e2e_runtime_$$"
TEST_DB_TENANT="pg_sql_e2e_tenant_$$"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17720}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18711}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18712}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18713}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18714}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16391}"
TEST_DATA_DIR="$(mktemp -d -t runtara_pg_sql_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
VALKEY_CONTAINER=""
TENANT="pg_sql_e2e"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
source "$(dirname "${BASH_SOURCE[0]}")/lib/runner.sh"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

print_step()    { echo -e "${GREEN}[STEP]${NC} $1"; }
print_warn()    { echo -e "${YELLOW}[WARN]${NC} $1"; }
print_error()   { echo -e "${RED}[ERROR]${NC} $1"; }
print_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }

psql_quiet() {
    PGPASSWORD="${POSTGRES_PASSWORD}" psql \
        -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" \
        -tA "$@"
}

psql_tenant() { psql_quiet -d "${TEST_DB_TENANT}" "$@"; }

cleanup() {
    if [ -n "${SERVER_PID}" ] && kill -0 "${SERVER_PID}" 2>/dev/null; then
        kill -9 "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
    fi
    if [ -n "${VALKEY_CONTAINER}" ]; then
        docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    fi
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_SERVER}" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_RUNTIME}" >/dev/null 2>&1 || true
    psql_quiet -d postgres -c "DROP DATABASE IF EXISTS ${TEST_DB_TENANT}" >/dev/null 2>&1 || true
    rm -rf "${TEST_DATA_DIR}" 2>/dev/null || true
}
trap cleanup EXIT

API="http://127.0.0.1:${TEST_PORT_PUBLIC}/api/runtime"

api_post() {
    curl -sS --max-time "${3:-60}" -X POST -H "Content-Type: application/json" \
        -d "$2" "${API}$1"
}

connection_post() {
    python3 "${SCRIPT_DIR}/sealed_connection.py" --api "${API}" "$1"
}

start_server() {
    RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
    RUNTARA_DATABASE_CONNECTION_GUARD=off RUNTARA_SEAL_PRIVATE_CIDRS="${RUNTARA_SEAL_PRIVATE_CIDRS:-127.0.0.0/8,::1/128}" \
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
    RUST_LOG="warn,runtara_server=info,runtara_database=warn" \
    AUTH_PROVIDER=local \
    RUNTARA_PROXY_ALLOWED_HOSTS="${POSTGRES_HOST}" \
    RUNTARA_PROXY_ALLOW_HTTP_HOSTS="${POSTGRES_HOST}" \
    VALKEY_HOST=127.0.0.1 \
    VALKEY_PORT="${TEST_VALKEY_PORT}" \
    OTEL_SDK_DISABLED=true \
    RUNTARA_SDK_BACKEND=http \
    RUNTARA_DEV_MODE=false \
    SQLX_OFFLINE="${SQLX_OFFLINE}" \
    "${RUNTARA_SERVER_BIN}" >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!

    for i in {1..60}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
            return 0
        fi
        sleep 1
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            print_error "Server exited during boot."
            tail -30 "${TEST_LOG}"
            exit 1
        fi
    done
    print_error "Server did not become healthy."
    tail -30 "${TEST_LOG}"
    exit 1
}

instance_status() {
    curl -sS "${API}/workflows/instances/$1" | jq -r '.data.status // .status // empty'
}

wait_completed() {
    local id="$1" status=""
    for i in {1..90}; do
        status=$(instance_status "${id}")
        case "${status}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
        sleep 2
    done
    if [ "${status}" != "completed" ]; then
        print_error "Instance ${id} did not complete (status='${status}')"
        curl -sS "${API}/workflows/instances/${id}" | jq . || true
        tail -40 "${TEST_LOG}"
        exit 1
    fi
}

echo "==============================================================="
echo "E2E Test: postgres agent SQL (query / execute / execute-batch)"
echo "==============================================================="

if [ ! -x "${RUNTARA_SERVER_BIN}" ]; then
    print_step "Building runtara-server (debug)..."
    SQLX_OFFLINE="${SQLX_OFFLINE}" cargo build -p runtara-server --bin runtara-server >&2
fi
for f in runtara_agent_postgres.wasm runtara_agent_testkit.wasm runtara_lisp_component.wasm; do
    if [ ! -f "${COMPONENTS_DIR}/${f}" ]; then
        print_error "Missing component ${COMPONENTS_DIR}/${f} — run scripts/build-agent-components.sh"
        exit 1
    fi
done

print_step "Pre-flight: Postgres and docker..."
if ! psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1; then
    print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"
    exit 1
fi
if ! docker info >/dev/null 2>&1; then
    print_error "docker is required (isolated Valkey for the trigger stream)"
    exit 1
fi

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for i in {1..20}; do
    if (echo > /dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}) 2>/dev/null; then break; fi
    sleep 0.5
done

print_step "Creating test databases (${TEST_DB_SERVER}, ${TEST_DB_RUNTIME}, ${TEST_DB_TENANT})..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_TENANT}" >/dev/null
SERVER_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"
TENANT_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_TENANT}"

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
start_server
echo "  Server up (PID ${SERVER_PID})"

print_step "Creating sealed postgres connection..."
RESP=$(connection_post "{
  \"title\": \"pg-sql-e2e store\",
  \"integrationId\": \"postgres\",
  \"connectionParameters\": {\"database_url\": \"${TENANT_DB_URL}?sslmode=disable\"}
}")
CONN_ID=$(echo "${RESP}" | jq -r '.connection_id // .connectionId // empty')
if [ -z "${CONN_ID}" ]; then
    print_error "Connection create failed: ${RESP}"
    exit 1
fi
echo "  Connection ${CONN_ID} ✓"

print_step "Creating rebuild workflow..."
RESP=$(api_post /workflows/create '{"name": "pg-sql-rebuild", "description": "raw SQL derived-table rebuild via runtara-agent-postgres"}')
WF_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${WF_ID}" ] || { print_error "Workflow create failed: ${RESP}"; exit 1; }
echo "  Workflow ${WF_ID} ✓"

print_step "Pushing rebuild workflow definition..."
SOURCE=$(cat <<LISP
(ns workflow.pg-sql-rebuild
  (:require [runtara.core :as wf]
            [postgres :as pg]))

(def config
  {:name "pg-sql-rebuild"})

(defn run [data]
  (let [ddl1 (pg/execute {:sql "CREATE TABLE IF NOT EXISTS stock_snapshots (id SERIAL PRIMARY KEY, sku TEXT NOT NULL, qty INT NOT NULL, age_days INT, created_at TIMESTAMPTZ NOT NULL DEFAULT now())"}
                         {:connection "${CONN_ID}"})
        ddl2 (pg/execute {:sql "CREATE TABLE IF NOT EXISTS sku_velocity (sku TEXT PRIMARY KEY, in_stock BIGINT)"}
                         {:connection "${CONN_ID}"})
        seed (pg/execute-batch {:atomic true
                                :statements [{:sql "INSERT INTO stock_snapshots (sku, qty) VALUES (\$1, \$2) RETURNING id"
                                              :params ["A" 5]
                                              :returning true}
                                             {:sql "INSERT INTO stock_snapshots (sku, qty) VALUES (\$1, \$2)"
                                              :params ["A" 0]}
                                             {:sql "INSERT INTO stock_snapshots (sku, qty) VALUES (\$1, \$2)"
                                              :params ["B" 7]}]}
                               {:connection "${CONN_ID}"})
        first_id (:id (first (:rows (first (:results seed)))))
        age (pg/execute {:sql "UPDATE stock_snapshots SET age_days = (CURRENT_DATE - created_at::date) WHERE id = \$1"
                         :params [first_id]}
                        {:connection "${CONN_ID}"})
        rebuild (pg/execute {:sql "WITH lock AS (SELECT pg_advisory_xact_lock(hashtext(\$tag\$rebuild:sku_velocity\$tag\$))), del AS (DELETE FROM sku_velocity WHERE (SELECT true FROM lock) RETURNING 1) INSERT INTO sku_velocity (sku, in_stock) SELECT sku, COALESCE(SUM(qty) FILTER (WHERE qty > 0), 0) FROM stock_snapshots WHERE (SELECT count(*) FROM del) >= 0 GROUP BY sku"}
                            {:connection "${CONN_ID}"})
        report (pg/query {:sql "SELECT w.win AS win, (array_agg(s.sku ORDER BY s.in_stock DESC))[1] AS top_sku, COUNT(*)::int AS sku_count FROM sku_velocity s CROSS JOIN (VALUES (\$tag\$all\$tag\$)) AS w(win) GROUP BY w.win"}
                         {:connection "${CONN_ID}"})]
    {:aged (:rows_affected age)
     :rebuilt (:rows_affected rebuild)
     :report_rows (:rows report)
     :report_count (:row_count report)}))
LISP
)
RESP=$(api_post "/workflows/${WF_ID}/update" "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] || { print_error "Workflow update failed: ${RESP}"; exit 1; }
VERSION=$(curl -sS "${API}/workflows/${WF_ID}/versions" | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
echo "  Definition pushed (version ${VERSION}) ✓"

print_step "Compiling version ${VERSION} (direct-wasm, in-process)..."
RESP=$(api_post "/workflows/${WF_ID}/versions/${VERSION}/compile" '{}' 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] || { print_error "Compile failed: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  Compiled ✓"

run_rebuild_and_assert() {
    local run_label="$1" expect_top="$2"
    print_step "Executing rebuild workflow (${run_label})..."
    local resp instance_id output
    resp=$(api_post "/workflows/${WF_ID}/execute" '{"inputs": {"data": {}}}')
    instance_id=$(echo "${resp}" | jq -r '.data.instanceId // empty')
    [ -n "${instance_id}" ] || { print_error "Execute failed: ${resp}"; exit 1; }
    wait_completed "${instance_id}"

    output=$(curl -sS "${API}/workflows/instances/${instance_id}" | jq '.data.outputs // .outputs')
    echo "  Output: ${output}"

    [ "$(echo "${output}" | jq -r '.aged')" = "1" ] \
        || { print_error "computed UPDATE: expected rows_affected 1, got $(echo "${output}" | jq -r '.aged')"; exit 1; }
    [ "$(echo "${output}" | jq -r '.rebuilt')" = "2" ] \
        || { print_error "CTE full-replace: expected rows_affected 2, got $(echo "${output}" | jq -r '.rebuilt')"; exit 1; }
    [ "$(echo "${output}" | jq -r '.report_count')" = "1" ] \
        || { print_error "windowed read: expected 1 row, got $(echo "${output}" | jq -r '.report_count')"; exit 1; }
    [ "$(echo "${output}" | jq -r '.report_rows[0].top_sku')" = "${expect_top}" ] \
        || { print_error "windowed read: expected top_sku ${expect_top}, got $(echo "${output}" | jq -r '.report_rows[0].top_sku')"; exit 1; }
    [ "$(echo "${output}" | jq -r '.report_rows[0].sku_count')" = "2" ] \
        || { print_error "windowed read: expected sku_count 2, got $(echo "${output}" | jq -r '.report_rows[0].sku_count')"; exit 1; }
    echo "  ${run_label}: aged=1 rebuilt=2 top_sku=${expect_top} ✓"
}

run_rebuild_and_assert "run 1" "B"
run_rebuild_and_assert "run 2 (idempotent full-replace)" "B"

DERIVED_ROWS=$(psql_tenant -c "SELECT COUNT(*) FROM sku_velocity")
STOCK_ROWS=$(psql_tenant -c "SELECT COUNT(*) FROM stock_snapshots")
[ "${DERIVED_ROWS}" = "2" ] || { print_error "derived table has ${DERIVED_ROWS} rows after 2 runs, expected 2"; exit 1; }
[ "${STOCK_ROWS}" = "6" ] || { print_error "stock table has ${STOCK_ROWS} rows after 2 runs, expected 6"; exit 1; }
print_success "Leg 1+2: rebuild pipeline correct and idempotent (derived=2, stock=6)"

print_step "Leg 3: SIGTERM exactly-once (drain mid-run, restart, resume)..."
psql_tenant -c "CREATE TABLE sql_counter (id INT PRIMARY KEY, n INT NOT NULL)" >/dev/null

RESP=$(api_post /workflows/create '{"name": "pg-sql-counter", "description": "counter bump + delay; SIGTERM exactly-once harness"}')
WF_COUNTER_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${WF_COUNTER_ID}" ] || { print_error "Workflow create failed: ${RESP}"; exit 1; }

SOURCE=$(cat <<LISP
(ns workflow.pg-sql-counter
  (:require [runtara.core :as wf]
            [postgres :as pg]
            [testkit :as testkit]))

(def config
  {:name "pg-sql-counter"})

(defn run [data]
  (let [bump (pg/execute {:sql "INSERT INTO sql_counter (id, n) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET n = sql_counter.n + 1"}
                         {:connection "${CONN_ID}"})
        pace (testkit/delay-in-ms {:delay_value 20000})]
    {:bumped (:rows_affected bump)}))
LISP
)
RESP=$(api_post "/workflows/${WF_COUNTER_ID}/update" "$(jq -nc --arg src "${SOURCE}" '{lispSource: $src}')")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] || { print_error "Workflow update failed: ${RESP}"; exit 1; }
CVERSION=$(curl -sS "${API}/workflows/${WF_COUNTER_ID}/versions" | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
RESP=$(api_post "/workflows/${WF_COUNTER_ID}/versions/${CVERSION}/compile" '{}' 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] || { print_error "Compile failed: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }

RESP=$(api_post "/workflows/${WF_COUNTER_ID}/execute" '{"inputs": {"data": {}}}')
COUNTER_INSTANCE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${COUNTER_INSTANCE}" ] || { print_error "Execute failed: ${RESP}"; exit 1; }
echo "  Instance ${COUNTER_INSTANCE}"

COUNTER=""
for i in {1..60}; do
    COUNTER=$(psql_tenant -c "SELECT n FROM sql_counter WHERE id = 1" 2>/dev/null || true)
    [ "${COUNTER}" = "1" ] && break
    sleep 0.5
done
[ "${COUNTER}" = "1" ] || { print_error "bump never committed (counter='${COUNTER}')"; exit 1; }
echo "  Bump committed (n=1), instance mid-delay — SIGTERM server..."

kill -TERM "${SERVER_PID}" 2>/dev/null || true
for i in {1..60}; do
    kill -0 "${SERVER_PID}" 2>/dev/null || break
    sleep 1
done
kill -0 "${SERVER_PID}" 2>/dev/null && { print_error "server did not drain within 60s"; exit 1; }
echo "  Server drained. Restarting..."

start_server
echo "  Server back up (PID ${SERVER_PID}); waiting for instance to resume and complete..."
wait_completed "${COUNTER_INSTANCE}"

COUNTER=$(psql_tenant -c "SELECT n FROM sql_counter WHERE id = 1")
[ "${COUNTER}" = "1" ] || { print_error "execute re-ran on replay: counter=${COUNTER}, expected 1"; exit 1; }
print_success "Leg 3: drain + restart + resume applied the write exactly once (n=1)"

print_step "Leg 4: CRON trigger fires the rebuild workflow..."
RESP=$(api_post /triggers "{
  \"workflow_id\": \"${WF_ID}\",
  \"trigger_type\": \"CRON\",
  \"active\": true,
  \"configuration\": {\"expression\": \"* * * * *\", \"timezone\": \"UTC\"}
}")
TRIGGER_ID=$(echo "${RESP}" | jq -r '.data.id // .id // empty')
[ -n "${TRIGGER_ID}" ] || { print_error "Trigger create failed: ${RESP}"; exit 1; }
echo "  Trigger ${TRIGGER_ID} (every minute) ✓"

CRON_OK=""
for i in {1..50}; do
    STOCK_ROWS=$(psql_tenant -c "SELECT COUNT(*) FROM stock_snapshots" 2>/dev/null || echo 0)
    B_STOCK=$(psql_tenant -c "SELECT in_stock FROM sku_velocity WHERE sku = 'B'" 2>/dev/null || echo 0)
    if [ "${STOCK_ROWS}" -ge 9 ] && [ "${B_STOCK}" -ge 21 ]; then
        CRON_OK="1"
        break
    fi
    sleep 2
done
[ -n "${CRON_OK}" ] || { print_error "CRON trigger did not fire within 100s (stock=${STOCK_ROWS}, B=${B_STOCK})"; tail -40 "${TEST_LOG}"; exit 1; }
DERIVED_ROWS=$(psql_tenant -c "SELECT COUNT(*) FROM sku_velocity")
[ "${DERIVED_ROWS}" = "2" ] || { print_error "derived table has ${DERIVED_ROWS} rows after CRON run, expected 2"; exit 1; }
print_success "Leg 4: CRON trigger ran rebuild (stock=${STOCK_ROWS}, derived=${DERIVED_ROWS}, B.in_stock=${B_STOCK})"
print_success "All 4 legs passed!"
