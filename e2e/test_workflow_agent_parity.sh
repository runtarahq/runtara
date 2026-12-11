#!/bin/bash
# E2E Test: full workflow<>agent parity on a live server (direct-wasm engine).
#
# Proves the whole publish-and-invoke pipeline end to end:
#
#   1. SLUG — created workflows get an auto-derived slug (WIT-safe capability
#      id); an explicit duplicate slug 409s; the dedicated slug endpoint edits
#      it (identity-level, never a source save).
#   2. PUBLISH — POST /workflows/{id}/publish-agent compiles the child with the
#      AgentCapabilities ABI under its slug and stages
#      runtara_agent_<slug>.wasm + synthesized .meta.json into the tenant's
#      workflow-agent dir.
#   3. PARENT INVOKE — a parent workflow requires the published child as an
#      agent namespace (`[<slug> :as alias]`) and calls `(alias/run {...})`;
#      save-time validation sees the
#      published child through the catalog overlay, composition finds its
#      .wasm through the extra search dir, and execution returns the child's
#      output through standard agent-output shaping.
#   4. PARKING AGENTS — a workflow that sleeps or waits publishes and parks
#      its caller rather than holding a runner: a sleep
#      completes through the wake scheduler, and a wait is discoverable
#      through pending-input and resumes on its signal.
#   5. A WORKFLOW-AGENT'S OWN CHILDREN — a workflow-agent runs as a child run
#      of its caller, so a run its control start admits is that run's child.
#
# Prerequisites: Postgres + docker (isolated Valkey) and the agent / shared
# workflow components in target/wasm32-wasip2/release
# (scripts/build-agent-components.sh).

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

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

TEST_DB_SERVER="wf_agent_e2e_server_$$"
TEST_DB_RUNTIME="wf_agent_e2e_runtime_$$"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17720}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18721}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18722}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18723}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18724}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16392}"
TEST_DATA_DIR="$(mktemp -d -t runtara_wf_agent_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
VALKEY_CONTAINER=""
TENANT="wf_agent_e2e"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
# The server runs workflows on a runner of its own (e2e/lib/runner.sh).
source "$(dirname "${BASH_SOURCE[0]}")/lib/runner.sh"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

print_step()    { echo -e "${GREEN}[STEP]${NC} $1"; }
# stderr so failures inside $(command substitution) helpers stay visible.
print_error()   { echo -e "${RED}[ERROR]${NC} $1" >&2; }
print_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }

psql_quiet() {
    PGPASSWORD="${POSTGRES_PASSWORD}" psql \
        -U "${POSTGRES_USER}" -h "${POSTGRES_HOST}" -p "${POSTGRES_PORT}" \
        -tA "$@"
}

cleanup() {
    if [ -n "${SERVER_PID}" ] && kill -0 "${SERVER_PID}" 2>/dev/null; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
    fi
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
    curl -sS --max-time "${3:-120}" -X POST -H "Content-Type: application/json" \
        ${2:+-d "$2"} "${API}$1"
}

api_put() {
    curl -sS --max-time 60 -X PUT -H "Content-Type: application/json" \
        -d "$2" "${API}$1"
}

# The update body that saves a workflow's Lisp source.
# A durability key (runtara-durable-keys): `frame(.frame)*` and an optional
# `_record`, a frame a step ID with its passes.
DURABILITY_KEY_RE='^([a-z0-9-]{1,64}(~(0|[1-9][0-9]*))*([.][a-z0-9-]{1,64}(~(0|[1-9][0-9]*))*)*)?(_[a-z]{1,2}(0|[1-9][0-9]*)?)?$'

lisp_body() {
    jq -nc --arg src "$1" '{lispSource: $src}'
}

# Create a workflow, save its Lisp source, compile it; echoes the workflow id.
create_and_compile() {
    local name="$1" source="$2"
    local resp wf_id version
    resp=$(api_post /workflows/create "{\"name\":\"${name}\",\"description\":\"parity e2e\"}")
    wf_id=$(echo "${resp}" | jq -r '.data.id // empty')
    [ -n "${wf_id}" ] || { print_error "create failed: ${resp}"; exit 1; }
    resp=$(api_post "/workflows/${wf_id}/update" "$(lisp_body "${source}")")
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] \
        || { print_error "update/validate failed for ${name}: ${resp}"; exit 1; }
    version=$(curl -sS "${API}/workflows/${wf_id}/versions" \
        | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
    resp=$(api_post "/workflows/${wf_id}/versions/${version}/compile" '{}' 900)
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] \
        || { print_error "compile failed for ${name}: ${resp}"; tail -40 "${TEST_LOG}" >&2; exit 1; }
    echo "${wf_id}"
}

# Execute a workflow and assert the completed output equals the expected JSON.
execute_and_assert() {
    local wf_id="$1" inputs="$2" expected="$3" label="$4"
    local resp instance status outputs
    resp=$(api_post "/workflows/${wf_id}/execute" "{\"inputs\": ${inputs}}")
    instance=$(echo "${resp}" | jq -r '.data.instanceId // empty')
    [ -n "${instance}" ] || { print_error "execute failed (${label}): ${resp}"; exit 1; }
    status=""
    for _ in {1..90}; do
        resp=$(curl -sS "${API}/workflows/instances/${instance}")
        status=$(echo "${resp}" | jq -r '.data.status // .status // empty')
        case "${status}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
        sleep 2
    done
    if [ "${status}" != "completed" ]; then
        print_error "${label}: instance ended '${status}': $(echo "${resp}" | jq -c '.data.error // empty')"
        tail -40 "${TEST_LOG}"
        exit 1
    fi
    outputs=$(echo "${resp}" | jq -cS '.data.outputs')
    local expected_sorted
    expected_sorted=$(echo "${expected}" | jq -cS .)
    if [ "${outputs}" != "${expected_sorted}" ]; then
        print_error "${label}: output mismatch"
        print_error "  expected: ${expected_sorted}"
        print_error "  actual  : ${outputs}"
        exit 1
    fi
    echo "  ${label}: completed with expected output ✓"
}

#-------------------------------------------------------------------------
echo "==============================================================="
echo "E2E Test: workflow<>agent parity (publish + parent invoke)"
echo "==============================================================="

if [ ! -x "${RUNTARA_SERVER_BIN}" ]; then
    print_step "Building runtara-server (debug)..."
    SQLX_OFFLINE="${SQLX_OFFLINE}" cargo build -p runtara-server --bin runtara-server >&2
fi
for f in runtara_lisp_component.wasm; do
    if [ ! -f "${COMPONENTS_DIR}/${f}" ]; then
        print_error "Missing component ${COMPONENTS_DIR}/${f} — run scripts/build-agent-components.sh"
        exit 1
    fi
done

print_step "Pre-flight: Postgres and docker..."
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 \
    || { print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker is required"; exit 1; }

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do
    if (echo > "/dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}") 2>/dev/null; then break; fi
    sleep 0.5
done

print_step "Creating test databases..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null
SERVER_DB_URL="postgresql://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${TEST_DB_SERVER}"

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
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
VALKEY_HOST=127.0.0.1 \
VALKEY_PORT="${TEST_VALKEY_PORT}" \
OTEL_SDK_DISABLED=true \
RUNTARA_SDK_BACKEND=http \
SQLX_OFFLINE="${SQLX_OFFLINE}" \
"${RUNTARA_SERVER_BIN}" >"${TEST_LOG}" 2>&1 &
SERVER_PID=$!

for _ in {1..60}; do
    if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
        break
    fi
    sleep 1
    kill -0 "${SERVER_PID}" 2>/dev/null || { print_error "Server exited during boot."; tail -30 "${TEST_LOG}"; exit 1; }
done
echo "  Server up (PID ${SERVER_PID})"

#-------------------------------------------------------------------------
print_step "1. Slug lifecycle: auto-derivation, conflict, edit..."
RESP=$(api_post /workflows/create '{"name":"Shout Echo Child","description":"parity e2e"}')
CHILD_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
CHILD_SLUG=$(echo "${RESP}" | jq -r '.data.slug // empty')
[ "${CHILD_SLUG}" = "shout-echo-child" ] \
    || { print_error "expected auto-derived slug 'shout-echo-child', got '${CHILD_SLUG}': ${RESP}"; exit 1; }
echo "  auto-derived slug: ${CHILD_SLUG} ✓"

# Explicit duplicate slug → 409.
CODE=$(curl -sS -o /dev/null -w "%{http_code}" -X POST -H "Content-Type: application/json" \
    -d '{"name":"Copycat","description":"", "slug":"shout-echo-child"}' \
    "${API}/workflows/create")
[ "${CODE}" = "409" ] || { print_error "duplicate slug should 409, got ${CODE}"; exit 1; }
echo "  duplicate explicit slug → 409 ✓"

# Reserved native agent id → 409.
CODE=$(curl -sS -o /dev/null -w "%{http_code}" -X POST -H "Content-Type: application/json" \
    -d '{"name":"Native Clash","description":"", "slug":"http"}' \
    "${API}/workflows/create")
[ "${CODE}" = "409" ] || { print_error "reserved native slug should 409, got ${CODE}"; exit 1; }
echo "  reserved native agent slug → 409 ✓"

# Slug edit through the dedicated endpoint.
RESP=$(api_put "/workflows/${CHILD_ID}/slug" '{"slug":"shout-echo"}')
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "slug edit failed: ${RESP}"; exit 1; }
CHILD_SLUG="shout-echo"
echo "  slug edited to '${CHILD_SLUG}' ✓"

#-------------------------------------------------------------------------
print_step "2. Publish the child workflow as an agent..."
CHILD_SOURCE=$(cat <<'LISP'
(ns workflow.shout-echo-child
  (:require [runtara.core :as wf]))

(def config
  {:name "Shout Echo Child"
   :durable false
   :inputs {:text {:type :string :required true}}})

(defn run [data]
  {:echoed (:text data) :marker "from-child"})
LISP
)
RESP=$(api_post "/workflows/${CHILD_ID}/update" "$(lisp_body "${CHILD_SOURCE}")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "child update failed: ${RESP}"; exit 1; }
RESP=$(api_post "/workflows/${CHILD_ID}/publish-agent" "" 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "publish-agent failed: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
AGENT_ID=$(echo "${RESP}" | jq -r '.data.agentId')
CAP_ID=$(echo "${RESP}" | jq -r '.data.capabilityId')
[ "${AGENT_ID}" = "shout-echo" ] && [ "${CAP_ID}" = "run" ] \
    || { print_error "unexpected publish result: ${RESP}"; exit 1; }
STAGED_META="${TEST_DATA_DIR}/workflow-agents/${TENANT}/runtara_agent_shout_echo.meta.json"
[ -f "${STAGED_META}" ] || { print_error "staged meta missing at ${STAGED_META}"; exit 1; }
jq -e '.capabilities[0].inputs[] | select(.name=="text" and .type=="string")' "${STAGED_META}" >/dev/null \
    || { print_error "synthesized meta lacks the 'text' input: $(cat "${STAGED_META}")"; exit 1; }
echo "  published as agentId=${AGENT_ID}, capabilityId=${CAP_ID}; meta synthesized ✓"

#-------------------------------------------------------------------------
print_step "3. Parent workflow invokes the published agent..."
PARENT_SOURCE=$(cat <<'LISP'
(ns workflow.parent-of-shout-echo
  (:require [runtara.core :as wf]
            [shout-echo :as shout-echo]))

(def config
  {:name "Parent Of Shout Echo"
   :inputs {:msg {:type :string :required true}}})

(defn run [data]
  (let [call (shout-echo/run {:text (:msg data)})]
    {:childEcho (:echoed call) :childMarker (:marker call)}))
LISP
)
PARENT_ID=$(create_and_compile "Parent Of Shout Echo" "${PARENT_SOURCE}")
execute_and_assert "${PARENT_ID}" '{"data":{"msg":"hello-live"}}' \
    '{"childEcho":"hello-live","childMarker":"from-child"}' "parent→child"

#-------------------------------------------------------------------------
print_step "4. A sleeping workflow publishes as a parking agent and completes through a parent..."
# A Delay returns the `suspended` outcome with its deadline, the parent parks
# in the child's place, and the wake scheduler relaunches it. The sidecar
# carries only the workflow-agent tag, and the parent completes after the
# sleep.
RESP=$(api_post /workflows/create '{"name":"Durable Delay Echo","description":"parity e2e","slug":"durable-delay-echo"}')
DURABLE_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${DURABLE_ID}" ] || { print_error "durable child create failed: ${RESP}"; exit 1; }
DURABLE_SOURCE=$(cat <<'LISP'
(ns workflow.durable-delay-echo
  (:require [runtara.core :as wf]))

(def config
  {:name "Durable Delay Echo"
   :inputs {:value {:type :string :required true}}})

(defn run [data]
  (let [delay (wf/delay 50)]
    {:echo (:value data)}))
LISP
)
RESP=$(api_post "/workflows/${DURABLE_ID}/update" "$(lisp_body "${DURABLE_SOURCE}")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "durable child update failed: ${RESP}"; exit 1; }
RESP=$(api_post "/workflows/${DURABLE_ID}/publish-agent" "" 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "a sleeping workflow must publish as a parking agent: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
META="${TEST_DATA_DIR}/workflow-agents/${TENANT}/runtara_agent_durable_delay_echo.meta.json"
[ -f "${META}" ] || META=$(find "${TEST_DATA_DIR}" -name 'runtara_agent_durable_delay_echo.meta.json' | head -1)
[ -n "${META}" ] && [ -f "${META}" ] || { print_error "published sidecar not staged"; exit 1; }
jq -e '[.capabilities[].tags[]] == ["workflow-agent"] and ([.capabilities[].suspends] | all(. != true))' "${META}" >/dev/null \
    || { print_error "a workflow-agent sidecar carries only its tag: $(cat "${META}")"; exit 1; }
echo "  sleeping workflow published as a workflow-agent ✓"

SLEEP_PARENT_SOURCE=$(cat <<'LISP'
(ns workflow.parent-of-delay-echo
  (:require [runtara.core :as wf]
            [durable-delay-echo :as delay-echo]))

(def config
  {:name "Parent Of Delay Echo"
   :inputs {:msg {:type :string :required true}}})

(defn run [data]
  (let [call (delay-echo/run {:value (:msg data)})]
    {:childEcho (:echo call)}))
LISP
)
SLEEP_PARENT_ID=$(create_and_compile "Parent Of Delay Echo" "${SLEEP_PARENT_SOURCE}")
execute_and_assert "${SLEEP_PARENT_ID}" '{"data":{"msg":"slept-through"}}' \
    '{"childEcho":"slept-through"}' "parent→parking sleep agent"

#-------------------------------------------------------------------------
print_step "5. A waiting workflow publishes as a parking agent and resumes on its signal..."
# A workflow-agent that parks runs as a child run of its own: the child parks
# on its signal, the caller parks on a wait for the child, and a signal to the
# child finishes it and wakes the caller.
RESP=$(api_post /workflows/create '{"name":"Waiting Approval","description":"parity e2e","slug":"waiting-approval"}')
WAITING_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${WAITING_ID}" ] || { print_error "waiting workflow create failed: ${RESP}"; exit 1; }
WAITING_SOURCE=$(cat <<'LISP'
(ns workflow.waiting-approval
  (:require [runtara.core :as wf]))

(def config
  {:name "Waiting Approval"})

(defn run [data]
  (let [approve (wf/wait-for-signal)]
    {:decision (:decision approve)}))
LISP
)
RESP=$(api_post "/workflows/${WAITING_ID}/update" "$(lisp_body "${WAITING_SOURCE}")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "waiting workflow update failed: ${RESP}"; exit 1; }
RESP=$(api_post "/workflows/${WAITING_ID}/publish-agent" "" 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "a waiting workflow must publish as a parking agent: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  waiting workflow published ✓"

WAIT_PARENT_SOURCE=$(cat <<'LISP'
(ns workflow.parent-of-waiting-approval
  (:require [runtara.core :as wf]
            [waiting-approval :as approval]))

(def config
  {:name "Parent Of Waiting Approval"})

(defn run [data]
  (let [call (approval/run {})]
    {:decision (:decision call)}))
LISP
)
WAIT_PARENT_ID=$(create_and_compile "Parent Of Waiting Approval" "${WAIT_PARENT_SOURCE}")
RESP=$(api_post "/workflows/${WAIT_PARENT_ID}/execute" '{"inputs": {"data":{}}}')
WAIT_INSTANCE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${WAIT_INSTANCE}" ] || { print_error "waiting parent execute failed: ${RESP}"; exit 1; }

# The chain must park rather than hold a runner while it waits.
PARKED=""
for _ in {1..60}; do
    RESP=$(curl -sS "${API}/workflows/instances/${WAIT_INSTANCE}")
    PARKED=$(echo "${RESP}" | jq -r '.data.status // empty')
    case "${PARKED}" in waiting|suspended|paused) break ;; completed|cancelled|finished|failed|crashed|stopped) break ;; esac
    sleep 1
done
[ "${PARKED}" = "suspended" ] || [ "${PARKED}" = "suspended" ] || [ "${PARKED}" = "paused" ] \
    || { print_error "a waiting agent must park its caller, instance is '${PARKED}'"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  caller parked while the nested agent waits (${PARKED}) ✓"

# The child is a run of the caller's own, and its wait advertises itself
# through the child's pending-input.
CHILD_INSTANCE=""
for _ in {1..30}; do
    RESP=$(curl -sS "${API}/executions?parentInstanceId=${WAIT_INSTANCE}")
    CHILD_INSTANCE=$(echo "${RESP}" | jq -r '.data.content[0].instanceId // .data.content[0].id // empty')
    [ -n "${CHILD_INSTANCE}" ] && break
    sleep 1
done
[ -n "${CHILD_INSTANCE}" ] \
    || { print_error "the waiting agent must run as a child run of the caller: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  the waiting agent runs as child run ${CHILD_INSTANCE} ✓"
WAIT_SIGNAL=""
for _ in {1..30}; do
    RESP=$(curl -sS "${API}/workflows/${WAITING_ID}/instances/${CHILD_INSTANCE}/pending-input")
    WAIT_SIGNAL=$(echo "${RESP}" | jq -r '.data.pendingInputs[]?.requestId // empty' | head -1)
    [ -n "${WAIT_SIGNAL}" ] && break
    sleep 1
done
[ -n "${WAIT_SIGNAL}" ] \
    || { print_error "pending-input never surfaced the child's wait: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  the child's wait is discoverable through its pending-input ✓"

# A request id is a hash, and a signal id a durability key; both are
# escaped into the body by jq, never interpolated into a string.
SIGNAL_BODY=$(jq -nc --arg signal "${WAIT_SIGNAL}" '{requestId: $signal, operationId: ("e2e-" + $signal), payload: {decision: "approved-nested"}}')
RESP=$(api_post "/signals/${CHILD_INSTANCE}" "${SIGNAL_BODY}")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "nested signal submit failed: ${RESP}"; exit 1; }

STATUS=""
for _ in {1..60}; do
    RESP=$(curl -sS "${API}/workflows/instances/${WAIT_INSTANCE}")
    STATUS=$(echo "${RESP}" | jq -r '.data.status // empty')
    case "${STATUS}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
    sleep 1
done
[ "${STATUS}" = "completed" ] \
    || { print_error "a signalled nested wait must complete, instance is '${STATUS}': $(echo "${RESP}" | jq -c '.data.error // empty')"; tail -40 "${TEST_LOG}"; exit 1; }
DECISION=$(echo "${RESP}" | jq -r '.data.outputs.decision // empty')
[ "${DECISION}" = "approved-nested" ] \
    || { print_error "the signal payload must reach the parent: $(echo "${RESP}" | jq -c '.data.outputs')"; exit 1; }
echo "  signal woke the parked chain and its payload reached the parent ✓"
#-------------------------------------------------------------------------
print_step "6. Embedded waits: second wait on the same step id stays discoverable..."
# Two EMBEDS of one wait-child (events ON). After site 1's wait completes, a
# step_debug_end with the bare child step id exists — the pending-input
# listing must still surface site 2's open wait (it matches resolved waits
# by per-site SIGNAL id, not bare step id).
RESP=$(api_post /workflows/create '{"name":"Embed Wait Child","description":"parity e2e"}')
EMB_CHILD_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${EMB_CHILD_ID}" ] || { print_error "embed child create failed: ${RESP}"; exit 1; }
EMB_CHILD_SOURCE=$(cat <<'LISP'
(ns workflow.embed-wait-child
  (:require [runtara.core :as wf]))

(def config
  {:name "Embed Wait Child"})

(defn run [data]
  (let [approve (wf/wait-for-signal {:timeout-ms 120000})]
    {:decision (:decision approve)}))
LISP
)
RESP=$(api_post "/workflows/${EMB_CHILD_ID}/update" "$(lisp_body "${EMB_CHILD_SOURCE}")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "embed child update failed: ${RESP}"; exit 1; }

EMB_PARENT_SOURCE=$(cat <<LISP
(ns workflow.embed-wait-parent
  (:require [runtara.core :as wf]
            [workflow.${EMB_CHILD_ID} :as child]))

(def config
  {:name "Embed Wait Parent"})

(defn run [data]
  (let [embed1 (child/run {} {:version :latest})
        embed2 (child/run {} {:version :latest})]
    {:first (:decision embed1) :second (:decision embed2)}))
LISP
)
EMB_PARENT_ID=$(create_and_compile "Embed Wait Parent" "${EMB_PARENT_SOURCE}")
RESP=$(api_post "/workflows/${EMB_PARENT_ID}/execute" '{"inputs":{"data":{}}}')
EMB_INSTANCE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${EMB_INSTANCE}" ] || { print_error "embed parent execute failed: ${RESP}"; exit 1; }

# Build a signal submit body; jq escapes what it is given.
signal_body() {
    jq -nc --arg signal "$1" --arg decision "$2" '{requestId: $signal, operationId: ("e2e-" + $signal), payload: {decision: $decision}}'
}

# Discover a site's open signal id via pending-input. A signal id is the
# wait's durability key: the frames of the steps around the wait, then `_w`.
# The wait of embed site $2 whose step is `approve`: the child's steps are
# frames under the call that runs it, and their IDs the call's
# (`embed1.embed1-approve_w`), which tells `embed1` from `embed2`. Every
# signal id listed must be a durability key.
discover_signal() {
    local instance="$1" marker="$2" found=""
    for _ in {1..45}; do
        local resp
        resp=$(curl -sS "${API}/workflows/${EMB_PARENT_ID}/instances/${instance}/pending-input")
        local off_grammar
        off_grammar=$(echo "${resp}" | jq -r --arg re "${DURABILITY_KEY_RE}" \
            '[.data.pendingInputs[]? | select(.signalId | test($re) | not)] | length')
        [ "${off_grammar}" = "0" ] || { print_error "a signal id is not a durability key: ${resp}"; return 1; }
        found=$(echo "${resp}" | jq -r --arg m "${marker}" \
            '.data.pendingInputs[]? | select(.signalId == ($m + "." + $m + "-approve_w")) | .requestId' | head -1)
        [ -n "${found}" ] && { echo "${found}"; return 0; }
        sleep 2
    done
    print_error "pending-input never surfaced a signal id for embed site '${marker}'"
    curl -sS "${API}/workflows/${EMB_PARENT_ID}/instances/${instance}/pending-input" \
        | jq -c '[.data.pendingInputs[]?.signalId]' >&2 || true
    return 1
}

SIG1=$(discover_signal "${EMB_INSTANCE}" "embed1") || { tail -40 "${TEST_LOG}"; exit 1; }
RESP=$(api_post "/signals/${EMB_INSTANCE}" "$(signal_body "${SIG1}" "first-ok")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "site-1 signal submit failed: ${RESP}"; exit 1; }
echo "  site 1 discovered + signaled (${SIG1}) ✓"

# THE regression: after site 1 completed (its step_debug_end recorded under
# the bare step id "approve"), site 2's open wait must STILL be listed.
SIG2=$(discover_signal "${EMB_INSTANCE}" "embed2") || { tail -40 "${TEST_LOG}"; exit 1; }
RESP=$(api_post "/signals/${EMB_INSTANCE}" "$(signal_body "${SIG2}" "second-ok")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "site-2 signal submit failed: ${RESP}"; exit 1; }
echo "  site 2 still discoverable after site 1 completed (${SIG2}) ✓"

EMB_STATUS=""
for _ in {1..45}; do
    RESP=$(curl -sS "${API}/workflows/instances/${EMB_INSTANCE}")
    EMB_STATUS=$(echo "${RESP}" | jq -r '.data.status // .status // empty')
    case "${EMB_STATUS}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
    sleep 2
done
[ "${EMB_STATUS}" = "completed" ] \
    || { print_error "embed parent ended '${EMB_STATUS}': $(echo "${RESP}" | jq -c '.data.error // empty')"; tail -40 "${TEST_LOG}"; exit 1; }
OUT=$(echo "${RESP}" | jq -cS '.data.outputs')
[ "${OUT}" = '{"first":"first-ok","second":"second-ok"}' ] \
    || { print_error "per-site payload routing broken, got: ${OUT}"; exit 1; }
echo "  both sites resolved with their own payloads ✓"

#-------------------------------------------------------------------------
print_step "7. Pause during an embedded child's wait: suspend, resume, signal, complete..."
# Durable work remains supported through EmbedWorkflow; pausing the parent
# must suspend the instance rather than consuming a runner slot.
RESP=$(api_post "/workflows/${EMB_PARENT_ID}/execute" '{"inputs":{"data":{}}}')
PAUSE_INSTANCE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${PAUSE_INSTANCE}" ] || { print_error "pause-target execute failed: ${RESP}"; exit 1; }

PAUSE_SIG=$(discover_signal "${PAUSE_INSTANCE}" "embed1") || {
    tail -40 "${TEST_LOG}"
    exit 1
}

RESP=$(api_post "/workflows/instances/${PAUSE_INSTANCE}/pause" "")
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "pause request failed: ${RESP}"
    exit 1
fi
PAUSE_STATUS=""
for _ in {1..45}; do
    RESP=$(curl -sS "${API}/workflows/instances/${PAUSE_INSTANCE}")
    PAUSE_STATUS=$(echo "${RESP}" | jq -r '.data.status // .status // empty')
    case "${PAUSE_STATUS}" in
        paused|waiting|suspended) break ;;
        failed|crashed|stopped|completed|finished)
            print_error "pause mid-embedded-wait must suspend, instance ended '${PAUSE_STATUS}': $(echo "${RESP}" | jq -c '.data.error // empty')"
            tail -40 "${TEST_LOG}"
            exit 1 ;;
    esac
    sleep 2
done
case "${PAUSE_STATUS}" in
    paused|waiting|suspended) echo "  instance ${PAUSE_STATUS} while embedded child waited ✓" ;;
    *) print_error "instance never paused (last status '${PAUSE_STATUS}')"; tail -40 "${TEST_LOG}"; exit 1 ;;
esac

RESP=$(api_post "/workflows/instances/${PAUSE_INSTANCE}/resume" "")
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "resume request failed: ${RESP}"
    exit 1
fi
RESP=$(api_post "/signals/${PAUSE_INSTANCE}" "$(signal_body "${PAUSE_SIG}" "resumed-live")")
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "post-resume first signal submit failed: ${RESP}"
    exit 1
fi
PAUSE_SIG2=$(discover_signal "${PAUSE_INSTANCE}" "embed2") || {
    tail -40 "${TEST_LOG}"
    exit 1
}
RESP=$(api_post "/signals/${PAUSE_INSTANCE}" "$(signal_body "${PAUSE_SIG2}" "second-after-resume")")
if [ "$(echo "${RESP}" | jq -r '.success // false')" != "true" ]; then
    print_error "post-resume second signal submit failed: ${RESP}"
    exit 1
fi

PAUSE_STATUS=""
for _ in {1..60}; do
    RESP=$(curl -sS "${API}/workflows/instances/${PAUSE_INSTANCE}")
    PAUSE_STATUS=$(echo "${RESP}" | jq -r '.data.status // .status // empty')
    case "${PAUSE_STATUS}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
    sleep 2
done
[ "${PAUSE_STATUS}" = "completed" ] || {
    print_error "resumed instance ended '${PAUSE_STATUS}': $(echo "${RESP}" | jq -c '.data.error // empty')"
    tail -40 "${TEST_LOG}"
    exit 1
}
OUT=$(echo "${RESP}" | jq -cS '.data.outputs')
[ "${OUT}" = '{"first":"resumed-live","second":"second-after-resume"}' ] || {
    print_error "post-resume payload routing broken, got: ${OUT}"
    exit 1
}
echo "  resumed, signaled twice, and completed with both embedded outputs ✓"

#-------------------------------------------------------------------------
print_step "8. A run a workflow-agent starts is the workflow-agent's own child..."
# A workflow-agent runs as a child run of its caller, so the run its control
# start admits is that child run's child, not the caller's: the caller's
# children are the workflow-agent's runs, and theirs are what they started.
SLEEPER_SOURCE=$(cat <<'LISP'
(ns workflow.long-sleeper
  (:require [runtara.core :as wf]))

(def config
  {:name "Long Sleeper"
   :durable true})

(defn run [data]
  (let [nap (wf/delay 600000)]
    {}))
LISP
)
SLEEPER_ID=$(create_and_compile "Long Sleeper" "${SLEEPER_SOURCE}")
RESP=$(api_post /workflows/create '{"name":"Run Starter","description":"parity e2e","slug":"run-starter"}')
STARTER_ID=$(echo "${RESP}" | jq -r '.data.id // empty')
[ -n "${STARTER_ID}" ] || { print_error "starter create failed: ${RESP}"; exit 1; }
STARTER_SOURCE=$(cat <<'LISP'
(ns workflow.run-starter
  (:require [runtara.core :as wf]
            [control :as control]))

(def config
  {:name "Run Starter"
   :durable true
   :inputs {:child {:type :string :required true}}})

(defn run [data]
  (let [start (control/start {:workflowId (:child data)
                              :runLabel "from-agent"
                              :parentClosePolicy "leave_running"
                              :inputs {:data {} :variables {}}}
                             {:max-retries 0})]
    {:instanceId (:instanceId start)}))
LISP
)
RESP=$(api_post "/workflows/${STARTER_ID}/update" "$(lisp_body "${STARTER_SOURCE}")")
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "starter update failed: ${RESP}"; exit 1; }
RESP=$(api_post "/workflows/${STARTER_ID}/publish-agent" "" 900)
[ "$(echo "${RESP}" | jq -r '.success // false')" = "true" ] \
    || { print_error "a workflow calling control must publish: ${RESP}"; tail -40 "${TEST_LOG}"; exit 1; }
echo "  control-calling workflow published ✓"

OWNER_SOURCE=$(cat <<'LISP'
(ns workflow.owner-of-started-run
  (:require [runtara.core :as wf]
            [run-starter :as starter]))

(def config
  {:name "Owner Of Started Run"
   :durable true
   :inputs {:child {:type :string :required true}}})

(defn run [data]
  (let [call (starter/run {:child (:child data)})]
    {:started (:instanceId call)}))
LISP
)
OWNER_ID=$(create_and_compile "Owner Of Started Run" "${OWNER_SOURCE}")
RESP=$(api_post "/workflows/${OWNER_ID}/execute" "{\"inputs\": {\"data\": {\"child\": \"${SLEEPER_ID}\"}}}")
OWNER_INSTANCE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
[ -n "${OWNER_INSTANCE}" ] || { print_error "owner execute failed: ${RESP}"; exit 1; }
OWNER_STATUS=""
for _ in {1..90}; do
    RESP=$(curl -sS "${API}/workflows/instances/${OWNER_INSTANCE}")
    OWNER_STATUS=$(echo "${RESP}" | jq -r '.data.status // .status // empty')
    case "${OWNER_STATUS}" in completed|cancelled|finished|failed|crashed|stopped) break ;; esac
    sleep 2
done
[ "${OWNER_STATUS}" = "completed" ] || {
    print_error "owner ended '${OWNER_STATUS}': $(echo "${RESP}" | jq -c '.data.error // empty')"
    tail -40 "${TEST_LOG}"
    exit 1
}
STARTED=$(echo "${RESP}" | jq -r '.data.outputs.started // empty')
[ -n "${STARTED}" ] || { print_error "no started run: $(echo "${RESP}" | jq -c '.data.outputs')"; exit 1; }
runs_of() {
    curl -sS "${API}/executions?parentInstanceId=$1&size=100" \
        | jq -r '.data.content[]? | (.instanceId // .id)'
}
# The caller's one child is the workflow-agent's run, and the started run is
# that run's child.
AGENT_RUNS=$(runs_of "${OWNER_INSTANCE}")
[ "$(echo "${AGENT_RUNS}" | grep -c .)" = "1" ] \
    || { print_error "the caller must have one child, the workflow-agent's run: ${AGENT_RUNS}"; exit 1; }
echo "${AGENT_RUNS}" | grep -qx "${STARTED}" \
    && { print_error "the started run ${STARTED} must not be the caller's own child"; exit 1; }
runs_of "${AGENT_RUNS}" | grep -qx "${STARTED}" \
    || { print_error "the started run ${STARTED} must be a child of the workflow-agent's run ${AGENT_RUNS}"; exit 1; }
echo "  run started by the workflow-agent is the child of the workflow-agent's own run ✓"

print_success "workflow<>agent parity: slug + synchronous publish + parent invoke + parking agents (sleep + wait) + embedded signal discovery + pause/resume + a workflow-agent's own children, all green"
