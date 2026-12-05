#!/bin/bash
# E2E Test: the control agent on an isolated live server.
#
# Stages (select with STAGES, a comma-separated list; default: every stage
# this build implements):
#
#   1  READS    a workflow calls control:get, control:query and
#              control:list-pending-signals on other runs of the tenant and
#              gets their state, output and open requests; failures carry
#              CONTROL_* codes. The compiled workflow pins no control version
#              and boot approves none: control is an ordinary composed agent.
#
#   2  MUTATIONS a workflow's send-signal step answers another run's open
#              wf/wait-for-signal request that opted in with :action :key;
#              the server is SIGKILLed while the sender sits in a wf/delay,
#              and the replay answers from its receipt instead of answering
#              twice. Pausing a waiting run through the public API pauses it
#              immediately; resuming a failed run is NotResumable; cancel and
#              pause of a run that is not a child are CONTROL_NOT_CHILD; the
#              public signal path refuses control's reserved `control:`
#              operation ids.
#
#   3  START   a parent's control:start steps admit two children (labels
#              `a` and `b`); the server is SIGKILLed while the parent sits
#              in a wf/delay, and the replayed non-durable start returns
#              the same child (replayed: true, one admission row). The parent
#              then queries its children (query with callerChildren, get),
#              pauses, resumes and cancels one and answers the other's
#              wf/wait-for-signal; the executions API filters by
#              parentInstanceId. A reused label is CONTROL_LABEL_CONFLICT,
#              and with MAX_CONCURRENT_EXECUTIONS=5 a fifth running child is
#              CONTROL_CAPACITY_RATE_LIMITED (control's share is 4) while an
#              outside trigger is still admitted.
#
#   4  OWNERSHIP children with parentClosePolicy `cancel` are cancelled when
#              their parent fails, completes, or ends while the server is
#              down (SIGKILL, parent failed out of band, restart); a
#              `leave_running` sibling survives; a child held in admission
#              (its workflow cannot compile while compilations are off) is
#              cancelled there and never runs, and reads `cancelled`; no
#              child reads `not-started` while it runs, and no id has both
#              a run and a never-launched outcome.
#
#   5  WAITS   parallel approvals: a parent starts Finance and Legal approval
#              children (each a wf/wait-for-signal) and waits on both with a
#              wf/wait-for-instances step (`:all`); it parks without a runner slot
#              (an outside trigger still runs), one answer does not wake it,
#              the second does, in either order, and it finishes with both
#              results in answer order; while parked its wait step reads
#              `suspended` (the run's suspensionReason `waiting_instances`),
#              and after the resume every step reports one row. Pausing a
#              parked parent holds it while its children finish (D4); `any`
#              with leave_running returns on the first answer and the sibling
#              survives (D3); a :deadline-ms deadline settles with what finished
#              and leaves the rest running; a SIGKILL restart while parked
#              resumes; an empty target list settles `empty`, an unknown
#              target is INSTANCE_WAIT_NOT_FOUND and a run that is not a
#              child INSTANCE_WAIT_NOT_CHILD; a non-durable workflow, a
#              try handler or :on-wait placement and a non-positive
#              literal :deadline-ms are E028, E131 and E147.
#
#   6  UPGRADE while a parent is parked on wf/wait-for-instances, its compiled
#              package is aged past RUNTARA_IMAGE_CLEANUP_MAX_AGE_DAYS=1 and
#              the control agent bundle is swapped for a version-bumped one
#              (its digest differs; asserted); the restart's cleanup pass
#              removes a stale unused image but keeps the parent's package,
#              and after the wake the parent's control:get runs on the control
#              bytes composed into its own artifact. The original bundle is
#              restored afterwards.
#
# Usage:  STAGES=1,2,3,4,5,6 ./e2e/test_control_agent.sh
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

STAGES="${STAGES:-1,2,3,4,5,6}"
IMPLEMENTED_STAGES="1,2,3,4,5,6"
for stage in ${STAGES//,/ }; do
    case ",${IMPLEMENTED_STAGES}," in
        *",${stage},"*) ;;
        *) print_error "Stage ${stage} is not implemented yet (implemented: ${IMPLEMENTED_STAGES})"; exit 2 ;;
    esac
done
stage_enabled() { case ",${STAGES}," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }

POSTGRES_HOST="${POSTGRES_HOST:-localhost}"
POSTGRES_PORT="${POSTGRES_PORT:-5432}"
POSTGRES_USER="${POSTGRES_USER:-smo_worker}"
POSTGRES_PASSWORD="${POSTGRES_PASSWORD-GueUkDKea0CjKP4Rn5Bk0FDV}"

TEST_DB_SERVER="${TEST_DB_SERVER:-control_e2e_server_$$}"
TEST_DB_RUNTIME="${TEST_DB_RUNTIME:-control_e2e_runtime_$$}"
TEST_PORT_PUBLIC="${TEST_PORT_PUBLIC:-17750}"
TEST_CORE_PORT="${TEST_CORE_PORT:-18751}"
TEST_ENV_PORT="${TEST_ENV_PORT:-18752}"
TEST_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT:-18753}"
TEST_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT:-18754}"
TEST_VALKEY_PORT="${TEST_VALKEY_PORT:-16395}"
TEST_DATA_DIR="$(mktemp -d -t runtara_control_e2e_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
BUNDLE_DIR="${TEST_DATA_DIR}/components"
SERVER_PID=""
VALKEY_CONTAINER=""
TENANT="control_e2e_$$"

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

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

stop_server() {
    if [ -n "${SERVER_PID}" ]; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
        SERVER_PID=""
    fi
}

crash_server() {
    if [ -n "${SERVER_PID}" ]; then
        kill -9 "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
        SERVER_PID=""
        # A killed engine cannot leave the engine membership: its row stays
        # live for its lease (30 s, docs/multiple-engines-plan.md), and an
        # engine whose artifacts are on its own disk does not start beside a
        # live peer. Restart once the lease has lapsed, as a supervisor
        # restarting a crashed engine would.
        local live
        for _ in $(seq 1 45); do
            live=$(psql_quiet -d "${TEST_DB_RUNTIME}" -c \
                "SELECT count(*) FROM engine_members WHERE last_seen > now() - interval '30 seconds'" \
                2>/dev/null | tr -d '[:space:]')
            [ "${live:-0}" = "0" ] && break
            sleep 1
        done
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
        MAX_CONCURRENT_EXECUTIONS=5 \
        SERVER_HOST=127.0.0.1 \
        SERVER_PORT="${TEST_PORT_PUBLIC}" \
        RUNTARA_CORE_PORT="${TEST_CORE_PORT}" \
        RUNTARA_ENVIRONMENT_PORT="${TEST_ENV_PORT}" \
        RUNTARA_CORE_HTTP_PORT="${TEST_CORE_HTTP_PORT}" \
        RUNTARA_ENV_HTTP_PORT="${TEST_ENV_HTTP_PORT}" \
        RUNTARA_AGENT_COMPONENTS_DIR="${BUNDLE_DIR}" \
        DATA_DIR="${TEST_DATA_DIR}" \
        RUNTARA_DEV_MODE=false \
        RUST_LOG="${RUST_LOG_OVERRIDE:-warn,runtara_server=info,runtara_environment=info,runtara_component_host=info}" \
        AUTH_PROVIDER=local \
        VALKEY_HOST=127.0.0.1 \
        VALKEY_PORT="${TEST_VALKEY_PORT}" \
        OTEL_SDK_DISABLED=true \
        SQLX_OFFLINE="${SQLX_OFFLINE}" \
        exec env ${SERVER_EXTRA_ENV:-} "${RUNTARA_SERVER_BIN}"
    ) >>"${TEST_LOG}" 2>&1 &
    SERVER_PID=$!

    for _ in {1..90}; do
        if curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:${TEST_PORT_PUBLIC}/health" 2>/dev/null | grep -q "^2"; then
            return 0
        fi
        sleep 1
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            print_error "Server exited during boot."; exit 1
        fi
    done
    print_error "Server did not become healthy."; exit 1
}

instance_status() { curl -sS "${API}/workflows/instances/$1" | jq -r '.data.status // .status // empty'; }
instance_suspension_reason() { curl -sS "${API}/workflows/instances/$1" | jq -r '.data.suspensionReason // .suspensionReason // empty'; }
# Step summaries of run $2 of workflow $1 (extra query in $3), oldest first.
step_rows() { curl -sS "${API}/workflows/$1/instances/$2/steps?sortOrder=asc${3:-}" | jq -c '.data.steps'; }
instance_row() {
    psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "SELECT COALESCE(status::text,''), COALESCE(convert_from(output, 'UTF8'),''), COALESCE(error,'') FROM instances WHERE instance_id = '$1'"
}
instance_output() {
    psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "SELECT COALESCE(convert_from(output, 'UTF8'),'null') FROM instances WHERE instance_id = '$1'"
}
compiled_pins() {
    psql_quiet -d "${TEST_DB_SERVER}" -c \
        "SELECT COALESCE(array_to_string(trusted_pins, ','),'') FROM workflow_compilations
         WHERE tenant_id = '${TENANT}' AND workflow_id = '$1' AND version = $2"
}
request_state() {
    psql_quiet -d "${TEST_DB_SERVER}" -c \
        "SELECT state || '|' || COALESCE(terminal_reason, '') FROM execution_requests WHERE tenant_id = '${TENANT}' AND instance_id = '$1'"
}

wait_status() {
    local id="$1" want="$2" limit="$3" st deadline
    deadline=$(( $(date +%s) + limit ))
    while [ "$(date +%s)" -lt "${deadline}" ]; do
        st=$(instance_status "${id}")
        case "${st}" in "${want}") echo "${st}"; return 0 ;; completed|cancelled|finished|failed|stopped) echo "${st}"; return 0 ;; esac
        sleep 1
    done
    echo "timeout"
}

# Create a workflow, save its Lisp `source`, compile it, and echo "id version".
make_workflow() {
    local name="$1" source="$2" resp wf_id version
    resp=$(api_post /workflows/create "{\"name\": \"${name}\", \"description\": \"control e2e\"}")
    wf_id=$(echo "${resp}" | jq -r '.data.id // empty')
    [ -n "${wf_id}" ] || { print_error "Workflow create failed: ${resp}"; exit 1; }
    resp=$(api_post "/workflows/${wf_id}/update" "$(jq -nc --arg src "${source}" '{lispSource: $src}')")
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Update failed: ${resp}"; exit 1; }
    version=$(curl -sS "${API}/workflows/${wf_id}/versions" | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
    resp=$(api_post "/workflows/${wf_id}/versions/${version}/compile" '{}' 900)
    [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Compile of ${name} failed: ${resp}"; exit 1; }
    echo "${wf_id} ${version}"
}

# Launch with `data`, retrying while the version is (re)compiling.
launch() {
    local wf_id="$1" data="${2:-}" resp id
    [ -n "${data}" ] || data='{}'
    for _ in {1..90}; do
        resp=$(api_post "/workflows/${wf_id}/execute" "{\"inputs\": {\"data\": ${data}, \"variables\": {}}}")
        id=$(echo "${resp}" | jq -r '.data.instanceId // empty')
        if [ -n "${id}" ]; then echo "${id}"; return 0; fi
        sleep 2
    done
    print_error "Execute never launched: ${resp}"; exit 1
}

# test_capability of the control agent; echoes the response.
test_control() {
    api_post "/agents/control/capabilities/$1/test" "{\"input\": $2}"
}
# The test endpoint reports errors as "CODE: message".
error_code() { jq -r '(.error // "") | split(":") | first'; }

# A workflow's Lisp source: name, :inputs map, `let` bindings, result map,
# durable (default true). It may call runtara.core (wf), control and testkit.
lisp_workflow() {
    local name="$1" inputs="${2:-}" bindings="$3" result="${4:-}" durable="${5:-true}"
    [ -n "${inputs}" ] || inputs='{}'
    [ -n "${result}" ] || result='{}'
    cat <<LISP
(ns workflow.${name}
  (:require [runtara.core :as wf]
            [control :as control]
            [testkit :as testkit]))

(def config
  {:name "${name}"
   :durable ${durable}
   :inputs ${inputs}})

(defn run [data]
  (let [${bindings}]
    ${result}))
LISP
}

echo "==============================================================="
echo "E2E: control agent (stages: ${STAGES})"
echo "==============================================================="

[ -x "${RUNTARA_SERVER_BIN}" ] || { print_error "Missing server bin ${RUNTARA_SERVER_BIN} (cargo build -p runtara-server --bin runtara-server)"; exit 1; }
[ -f "${COMPONENTS_DIR}/runtara_agent_control.wasm" ] || { print_error "Missing control component — run scripts/build-agent-components.sh"; exit 1; }
psql_quiet -d postgres -c "SELECT 1" >/dev/null 2>&1 || { print_error "Cannot reach Postgres at ${POSTGRES_HOST}:${POSTGRES_PORT}"; exit 1; }
docker info >/dev/null 2>&1 || { print_error "docker required (isolated Valkey)"; exit 1; }

print_step "Staging a private component bundle..."
mkdir -p "${BUNDLE_DIR}"
cp "${COMPONENTS_DIR}"/*.wasm "${COMPONENTS_DIR}"/*.meta.json "${BUNDLE_DIR}/"

print_step "Starting isolated Valkey on :${TEST_VALKEY_PORT}..."
VALKEY_CONTAINER=$(docker run -d --rm -p "${TEST_VALKEY_PORT}:6379" valkey/valkey:8-alpine)
for _ in {1..20}; do (echo > /dev/tcp/127.0.0.1/${TEST_VALKEY_PORT}) 2>/dev/null && break; sleep 0.5; done

print_step "Creating databases..."
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_SERVER}" >/dev/null
psql_quiet -d postgres -c "CREATE DATABASE ${TEST_DB_RUNTIME}" >/dev/null

print_step "Starting runtara-server on :${TEST_PORT_PUBLIC}..."
start_server

if stage_enabled 1; then
    # -----------------------------------------------------------------------
    # Stage 1: reads.
    # -----------------------------------------------------------------------
    print_step "Stage 1: boot approved no control version..."
    APPROVED=$(psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "SELECT count(*) FROM approved_builtin_artifacts WHERE agent_id = 'control'")
    [ "${APPROVED}" = "0" ] || { print_error "Boot approved a control version: ${APPROVED} rows"; exit 1; }

    print_step "Creating the workflows control will read..."
    DONE_SOURCE=$(lisp_workflow control-done "" "" '{:total 42}')
    read -r DONE_WF _ <<< "$(make_workflow control-done "${DONE_SOURCE}")"
    WAIT_SOURCE=$(lisp_workflow control-waiting "" '
        approve (wf/wait-for-signal {:name "Approve"
                                     :response-schema {:approved {:type :boolean :required true}}
                                     :action {:key "finance"}})')
    read -r WAIT_WF _ <<< "$(make_workflow control-waiting "${WAIT_SOURCE}")"

    # A run reads itself and its child runs only (SYN-906): the reader starts
    # the runs it reads.
    print_step "A workflow reads its child runs through control..."
    READER_SOURCE=$(lisp_workflow control-reader \
        '{:doneWorkflow {:type :string :required true}
            :waitWorkflow {:type :string :required true}}' '
        startDone (control/start {:workflowId (:doneWorkflow data) :runLabel "startDone"
                                  :parentClosePolicy "cancel" :inputs {:data {} :variables {}}}
                                 {:max-retries 0})
        startWaiting (control/start {:workflowId (:waitWorkflow data) :runLabel "startWaiting"
                                     :parentClosePolicy "cancel" :inputs {:data {} :variables {}}}
                                    {:max-retries 0})
        settle (wf/delay 6000)
        get (control/get {:instanceId (:instanceId startDone)} {:max-retries 0})
        query (control/query {:workflowId (:doneWorkflow data) :statuses ["completed"] :pageSize 10}
                             {:max-retries 0})
        signals (control/list-pending-signals {:instanceId (:instanceId startWaiting)} {:max-retries 0})' \
        '{:done (:instanceId startDone) :waiting (:instanceId startWaiting)
     :get get :query query :signals signals}')
    read -r READER_WF READER_V <<< "$(make_workflow control-reader "${READER_SOURCE}")"
    PINS=$(compiled_pins "${READER_WF}" "${READER_V}")
    case "${PINS}" in *builtin-artifacts*) print_error "The reader records a control pin: ${PINS}"; exit 1 ;; esac
    DATA=$(jq -nc --arg done "${DONE_WF}" --arg waiting "${WAIT_WF}" '{doneWorkflow: $done, waitWorkflow: $waiting}')
    READER=$(launch "${READER_WF}" "${DATA}")
    [ "$(wait_status "${READER}" completed 180)" = "completed" ] || { print_error "Reader failed: $(instance_row "${READER}")"; exit 1; }
    OUT=$(instance_output "${READER}")
    echo "  output: $(echo "${OUT}" | head -c 600)"
    DONE=$(echo "${OUT}" | jq -r '.done')
    WAITING=$(echo "${OUT}" | jq -r '.waiting')
    [ "$(echo "${OUT}" | jq -r '.get.instance.status')" = "completed" ] || { print_error "get status wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.get.instance.instanceId')" = "${DONE}" ] || { print_error "get read another run"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.get.instance.workflowId')" = "${DONE_WF}" ] || { print_error "get workflowId wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -c '.get.output')" = '{"total":42}' ] || { print_error "get output wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.query.total')" = "1" ] || { print_error "query total wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.query.items[0].instanceId')" = "${DONE}" ] || { print_error "query item wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.signals.items | length')" = "1" ] || { print_error "expected one pending signal"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.signals.items[0].signalId')" = "approve" ] || { print_error "signalId wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.signals.items[0].actionKey')" = "finance" ] || { print_error "actionKey wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.signals.items[0].instanceId')" = "${WAITING}" ] || { print_error "signal instance wrong"; exit 1; }
    print_success "get, query and list-pending-signals read the run's child runs ✓"

    print_step "Failures carry CONTROL_* codes..."
    OTHER=$(launch "${DONE_WF}")
    [ "$(wait_status "${OTHER}" completed 120)" = "completed" ] || { print_error "Top-level run did not complete: $(instance_row "${OTHER}")"; exit 1; }
    PROBE_SOURCE=$(lisp_workflow control-probe '{:target {:type :string :required true}}' '
        get (control/get {:instanceId (:target data)} {:max-retries 0})')
    read -r PROBE_WF _ <<< "$(make_workflow control-probe "${PROBE_SOURCE}")"
    # Another run of the tenant, and a run that does not exist, read alike.
    for target in "${OTHER}" "no-such-run"; do
        PROBE=$(launch "${PROBE_WF}" "$(jq -nc --arg t "${target}" '{target: $t}')")
        [ "$(wait_status "${PROBE}" failed 120)" = "failed" ] || { print_error "Reading ${target} should fail: $(instance_row "${PROBE}")"; exit 1; }
        instance_row "${PROBE}" | grep -q "CONTROL_NOT_CHILD" || { print_error "Expected CONTROL_NOT_CHILD for ${target}: $(instance_row "${PROBE}")"; exit 1; }
    done
    QUERY_SOURCE=$(lisp_workflow control-query-probe \
        '{:pageSize {:type :integer :required true}
            :callerChildren {:type :boolean :required true}}' '
        query (control/query {:pageSize (:pageSize data) :callerChildren (:callerChildren data)}
                             {:max-retries 0})')
    read -r QUERY_WF _ <<< "$(make_workflow control-query-probe "${QUERY_SOURCE}")"
    RUN=$(launch "${QUERY_WF}" '{"pageSize": 101, "callerChildren": false}')
    [ "$(wait_status "${RUN}" failed 120)" = "failed" ] || { print_error "pageSize 101 should fail: $(instance_row "${RUN}")"; exit 1; }
    instance_row "${RUN}" | grep -q "CONTROL_INVALID" || { print_error "Expected CONTROL_INVALID: $(instance_row "${RUN}")"; exit 1; }
    # A run without children reads an empty page of them, asked for or not.
    for children in true false; do
        RUN=$(launch "${QUERY_WF}" "{\"pageSize\": 10, \"callerChildren\": ${children}}")
        [ "$(wait_status "${RUN}" completed 120)" = "completed" ] || { print_error "A query should read an empty page of children: $(instance_row "${RUN}")"; exit 1; }
    done
    # A test invocation has no run: it has no children, and it reads the
    # tenant, as a tenant user does through the executions API.
    CODE=$(test_control query '{"callerChildren": true}' | error_code)
    [ "${CODE}" = "CONTROL_REQUIRES_INSTANCE" ] || { print_error "Test invocation without a run: expected CONTROL_REQUIRES_INSTANCE, got '${CODE}'"; exit 1; }
    RESP=$(test_control get "{\"instanceId\": \"${OTHER}\"}")
    echo "${RESP}" | grep -q '"total":42' || { print_error "Tenant-scoped test read failed: ${RESP}"; exit 1; }
    print_success "NOT_CHILD for another run, INVALID, children-only queries; a test invocation reads the tenant ✓"
fi

if stage_enabled 2; then
    # -----------------------------------------------------------------------
    # Stage 2: mutations.
    # -----------------------------------------------------------------------
    input_request() {
        psql_quiet -d "${TEST_DB_RUNTIME}" -c \
            "SELECT state || '|' || request_id || '|' || COALESCE(operation_id, '') FROM instance_input_requests WHERE instance_id = '$1'"
    }
    APPROVAL_SOURCE=$(lisp_workflow control-approval "" '
        approve (wf/wait-for-signal {:name "Approve"
                                     :response-schema {:approved {:type :boolean :required true}}
                                     :action {:key "finance"}})' '{:decision approve}')
    read -r APPROVAL_WF _ <<< "$(make_workflow control-approval "${APPROVAL_SOURCE}")"
    APPROVER=$(launch "${APPROVAL_WF}")
    [ "$(wait_status "${APPROVER}" suspended 120)" = "suspended" ] || { print_error "Approver did not park: $(instance_row "${APPROVER}")"; exit 1; }

    print_step "Stage 2: a send-signal step answers the approver, then the server is SIGKILLed..."
    # The answer step is not durable, so every replay re-invokes it and only
    # the operation receipt keeps it from answering twice.
    SENDER_SOURCE=$(lisp_workflow control-sender '{:target {:type :string :required true}}' '
        answer (control/send-signal {:instanceId (:target data) :signalId "approve" :actionKey "finance"
                                     :payload {:approved true}}
                                    {:max-retries 0 :durable false})
        hold (wf/delay 8000)' '{:answer answer}')
    read -r SENDER_WF _ <<< "$(make_workflow control-sender "${SENDER_SOURCE}")"
    SENDER=$(launch "${SENDER_WF}" "$(jq -nc --arg t "${APPROVER}" '{target: $t}')")
    ACCEPTED=""
    for _ in {1..60}; do
        ACCEPTED=$(input_request "${APPROVER}")
        case "${ACCEPTED}" in accepted*) break ;; esac
        sleep 1
    done
    case "${ACCEPTED}" in accepted*"|control:"*) ;; *) print_error "The approver was not answered under a control: operation: '${ACCEPTED}' $(instance_row "${SENDER}")"; exit 1 ;; esac
    REQUEST_ID=$(echo "${ACCEPTED}" | cut -d'|' -f2)
    OPERATION_ID=$(echo "${ACCEPTED}" | cut -d'|' -f3)
    echo "  answered ${REQUEST_ID} as ${OPERATION_ID}"
    crash_server
    start_server
    [ "$(wait_status "${SENDER}" completed 180)" = "completed" ] || { print_error "Sender did not finish after the crash: $(instance_row "${SENDER}")"; exit 1; }
    OUT=$(instance_output "${SENDER}")
    echo "  sender output: ${OUT}"
    [ "$(echo "${OUT}" | jq -r '.answer.requestId')" = "${REQUEST_ID}" ] || { print_error "The replay answered another request"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.answer.replayed')" = "true" ] || { print_error "The replayed answer step should report replayed: ${OUT}"; exit 1; }
    [ "$(input_request "${APPROVER}")" = "${ACCEPTED}" ] || { print_error "The request changed after the replay: $(input_request "${APPROVER}")"; exit 1; }
    RECEIPTS=$(psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "SELECT count(*) || '|' || string_agg(state, ',') FROM instance_control_receipts WHERE caller_instance_id = '${SENDER}'")
    [ "${RECEIPTS}" = "1|completed" ] || { print_error "Expected one completed receipt, got '${RECEIPTS}'"; exit 1; }
    [ "$(wait_status "${APPROVER}" completed 120)" = "completed" ] || { print_error "Approver did not finish: $(instance_row "${APPROVER}")"; exit 1; }
    instance_output "${APPROVER}" | grep -q '"approved":true' || { print_error "Approver saw another answer: $(instance_output "${APPROVER}")"; exit 1; }
    AUDIT=$(psql_quiet -d "${TEST_DB_SERVER}" -c \
        "SELECT count(*) FROM audit_events WHERE tenant_id = '${TENANT}' AND event_type = 'control.send_signal' AND resource_id = '${APPROVER}' AND payload::text NOT LIKE '%approved%'")
    [ "${AUDIT}" -ge 1 ] || { print_error "send-signal was not audited without its payload"; exit 1; }
    print_success "send-signal answered once across a SIGKILL replay (replayed: true, one receipt) ✓"

    print_step "Stage 2: pausing a waiting run is immediate; resume relaunches it..."
    PAUSED=$(launch "${APPROVAL_WF}")
    [ "$(wait_status "${PAUSED}" suspended 120)" = "suspended" ] || { print_error "Run did not park: $(instance_row "${PAUSED}")"; exit 1; }
    RESP=$(api_post "/workflows/instances/${PAUSED}/pause" '{}')
    [ "$(echo "${RESP}" | jq -r '.data.outcome')" = "applied" ] || { print_error "Pause of a waiting run should apply at once: ${RESP}"; exit 1; }
    REASON=$(test_control get "{\"instanceId\": \"${PAUSED}\"}" | jq -r '.output.instance.suspensionReason // .result.instance.suspensionReason // empty')
    [ "${REASON}" = "paused" ] || { print_error "Expected suspensionReason paused, got '${REASON}'"; exit 1; }
    RESP=$(api_post "/workflows/instances/${PAUSED}/pause" '{}')
    [ "$(echo "${RESP}" | jq -r '.data.outcome')" = "unchanged" ] || { print_error "A second pause should be unchanged: ${RESP}"; exit 1; }
    RESP=$(api_post "/workflows/instances/${PAUSED}/resume" '{}')
    [ "$(echo "${RESP}" | jq -r '.data.outcome')" = "applied" ] || { print_error "Resume failed: ${RESP}"; exit 1; }
    print_success "A waiting run paused at once (applied, suspensionReason paused) and resumed ✓"

    print_step "Stage 2: lifecycle commands reach children only; the reserved prefix is refused..."
    for cap in cancel pause; do
        CMD_SOURCE=$(lisp_workflow "control-${cap}-probe" '{:target {:type :string :required true}}' "
        command (control/${cap} {:instanceId (:target data)} {:max-retries 0})")
        read -r CMD_WF _ <<< "$(make_workflow "control-${cap}-probe" "${CMD_SOURCE}")"
        RUN=$(launch "${CMD_WF}" "$(jq -nc --arg t "${PAUSED}" '{target: $t}')")
        [ "$(wait_status "${RUN}" failed 120)" = "failed" ] || { print_error "${cap} of a non-child should fail: $(instance_row "${RUN}")"; exit 1; }
        instance_row "${RUN}" | grep -q "CONTROL_NOT_CHILD" || { print_error "Expected CONTROL_NOT_CHILD from ${cap}: $(instance_row "${RUN}")"; exit 1; }
        FAILED_RUN="${RUN}"
    done
    [ "$(instance_status "${PAUSED}")" != "cancelled" ] || { print_error "A refused cancel still cancelled the run"; exit 1; }
    CODE=$(test_control pause "{\"instanceId\": \"${PAUSED}\"}" | error_code)
    [ "${CODE}" = "CONTROL_REQUIRES_INSTANCE" ] || { print_error "A test invocation of pause should need a run, got '${CODE}'"; exit 1; }
    RESP=$(curl -sS -o /dev/null -w "%{http_code}" -X POST -H "Content-Type: application/json" \
        -d '{}' "${API}/workflows/instances/${FAILED_RUN}/resume")
    [ "${RESP}" = "409" ] || { print_error "Resuming a failed run should be 409 not_paused, got ${RESP}"; exit 1; }
    OPEN=$(launch "${APPROVAL_WF}")
    [ "$(wait_status "${OPEN}" suspended 120)" = "suspended" ] || { print_error "Run did not park: $(instance_row "${OPEN}")"; exit 1; }
    OPEN_REQUEST=$(input_request "${OPEN}" | cut -d'|' -f2)
    RESP=$(curl -sS -o /dev/null -w "%{http_code}" -X POST -H "Content-Type: application/json" \
        -d "{\"requestId\": \"${OPEN_REQUEST}\", \"operationId\": \"control:forged\", \"payload\": {\"approved\": true}}" \
        "${API}/signals/${OPEN}")
    [ "${RESP}" = "400" ] || { print_error "A public control: operation id should be refused, got ${RESP}"; exit 1; }
    case "$(input_request "${OPEN}")" in open*) ;; *) print_error "The forged answer was accepted"; exit 1 ;; esac
    print_success "cancel/pause of a non-child: CONTROL_NOT_CHILD; failed run NotResumable; control: prefix refused ✓"
fi

if stage_enabled 3; then
    # -----------------------------------------------------------------------
    # Stage 3: start.
    # -----------------------------------------------------------------------
    children_of() {
        psql_quiet -d "${TEST_DB_SERVER}" -c \
            "SELECT count(*) FROM execution_requests WHERE tenant_id = '${TENANT}' AND parent_instance_id = '$1'"
    }
    child_labelled() {
        psql_quiet -d "${TEST_DB_SERVER}" -c \
            "SELECT instance_id FROM execution_requests WHERE tenant_id = '${TENANT}' AND parent_instance_id = '$1' AND run_label = '$2'"
    }
    start_step() {
        # id, workflow expression, label, policy, durable: a `let` binding
        cat <<LISP
        $1 (control/start {:workflowId $2 :runLabel "$3" :parentClosePolicy "$4"
                           :inputs {:data {:n 1} :variables {}}}
                          {:max-retries 0 :durable $5})
LISP
    }
    CHILD_SOURCE=$(lisp_workflow control-child '{:n {:type :integer}}' '
        approve (wf/wait-for-signal {:name "Approve"
                                     :response-schema {:approved {:type :boolean :required true}}})' \
        '{:decision approve}')
    read -r CHILD_WF _ <<< "$(make_workflow control-child "${CHILD_SOURCE}")"

    print_step "Stage 3: a parent starts two children, then the server is SIGKILLed..."
    # startA is not durable, so the replay after the crash re-invokes it and
    # only the admission's idempotency keeps it from starting a second child.
    # `settle` runs after the restart, so the children have launched and
    # parked on their wf/wait-for-signal before the parent commands them.
    PARENT_SOURCE=$(lisp_workflow control-parent '{:child {:type :string :required true}}' "
$(start_step startA '(:child data)' a cancel false)
$(start_step startB '(:child data)' b leave_running true)
        hold (wf/delay 8000)
        settle (wf/delay 8000)
        query (control/query {:callerChildren true :pageSize 10} {:max-retries 0})
        getA (control/get {:instanceId (:instanceId startA)} {:max-retries 0})
        pauseA (control/pause {:instanceId (:instanceId startA)} {:max-retries 0})
        resumeA (control/resume {:instanceId (:instanceId startA)} {:max-retries 0})
        signalB (control/send-signal {:instanceId (:instanceId startB) :signalId \"approve\"
                                      :payload {:approved true}}
                                     {:max-retries 0})
        cancelA (control/cancel {:instanceId (:instanceId startA) :graceMs 0} {:max-retries 0})" \
        '{:startA startA :startB startB :query query :getA getA
     :pauseA pauseA :resumeA resumeA :signalB signalB :cancelA cancelA}')
    read -r PARENT_WF _ <<< "$(make_workflow control-parent "${PARENT_SOURCE}")"
    PARENT=$(launch "${PARENT_WF}" "$(jq -nc --arg c "${CHILD_WF}" '{child: $c}')")
    for _ in {1..60}; do
        [ "$(children_of "${PARENT}")" = "2" ] && break
        sleep 0.5
    done
    [ "$(children_of "${PARENT}")" = "2" ] || { print_error "The parent did not admit two children: $(instance_row "${PARENT}")"; exit 1; }
    CHILD_A=$(child_labelled "${PARENT}" a)
    CHILD_B=$(child_labelled "${PARENT}" b)
    echo "  parent=${PARENT} a=${CHILD_A} b=${CHILD_B}"
    # Crash once both children have launched and parked, while the parent is
    # still in its wf/delay.
    for child in "${CHILD_A}" "${CHILD_B}"; do
        [ "$(wait_status "${child}" suspended 60)" = "suspended" ] || { print_error "Child ${child} did not launch and park: $(instance_row "${child}")"; exit 1; }
    done
    [ "$(instance_status "${PARENT}")" != "completed" ] || { print_error "The parent finished before the crash"; exit 1; }
    crash_server
    start_server
    [ "$(wait_status "${PARENT}" completed 240)" = "completed" ] || { print_error "The parent did not finish after the crash: $(instance_row "${PARENT}")"; exit 1; }
    OUT=$(instance_output "${PARENT}")
    echo "  parent output: $(echo "${OUT}" | head -c 800)"
    [ "$(echo "${OUT}" | jq -r '.startA.instanceId')" = "${CHILD_A}" ] || { print_error "The replayed start returned another child"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.startA.replayed')" = "true" ] || { print_error "The replayed start should report replayed: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.startB.instanceId')" = "${CHILD_B}" ] || { print_error "startB returned another child"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.startA.workflowId')" = "${CHILD_WF}" ] || { print_error "startA workflowId wrong"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.startA.runLabel')" = "a" ] || { print_error "startA runLabel wrong"; exit 1; }
    [ "$(children_of "${PARENT}")" = "2" ] || { print_error "The replay admitted another child: $(children_of "${PARENT}")"; exit 1; }
    print_success "start admitted two children; the SIGKILL replay returned the same child (replayed: true) ✓"

    print_step "Stage 3: the parent read, commanded and answered its children..."
    [ "$(echo "${OUT}" | jq -r '.query.total')" = "2" ] || { print_error "query(callerChildren) should see two children"; exit 1; }
    [ "$(echo "${OUT}" | jq -r --arg p "${PARENT}" '[.query.items[] | select(.parentInstanceId == $p)] | length')" = "2" ] \
        || { print_error "query items should name the parent"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.getA.instance.parentInstanceId')" = "${PARENT}" ] || { print_error "get should report parentInstanceId"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.pauseA.outcome')" = "applied" ] || { print_error "Pausing the waiting child should apply at once"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.resumeA.outcome')" = "applied" ] || { print_error "Resuming the paused child failed"; exit 1; }
    case "$(echo "${OUT}" | jq -r '.cancelA.outcome')" in applied|requested) ;; *) print_error "Cancelling the child failed"; exit 1 ;; esac
    [ -n "$(echo "${OUT}" | jq -r '.signalB.requestId // empty')" ] || { print_error "send-signal to the child failed"; exit 1; }
    [ "$(wait_status "${CHILD_B}" completed 120)" = "completed" ] || { print_error "Child b did not finish: $(instance_row "${CHILD_B}")"; exit 1; }
    instance_output "${CHILD_B}" | grep -q '"approved":true' || { print_error "Child b saw another answer"; exit 1; }
    [ "$(wait_status "${CHILD_A}" cancelled 120)" = "cancelled" ] || { print_error "Child a was not cancelled: $(instance_row "${CHILD_A}")"; exit 1; }
    LISTED=$(curl -sS "${API}/executions?parentInstanceId=${PARENT}&size=10")
    [ "$(echo "${LISTED}" | jq -r --arg p "${PARENT}" '[.data.content[] | select(.parentInstanceId == $p)] | length')" = "2" ] \
        || { print_error "The executions API should list two children: $(echo "${LISTED}" | head -c 400)"; exit 1; }
    [ "$(curl -sS "${API}/workflows/instances/${CHILD_B}" | jq -r '.data.parentInstanceId')" = "${PARENT}" ] \
        || { print_error "The instance API should report parentInstanceId"; exit 1; }
    print_success "query/get see the children; pause, resume, cancel and send-signal reached them; the API filters by parent ✓"

    print_step "Stage 3: a reused label conflicts..."
    DUP_SOURCE=$(lisp_workflow control-duplicate-label '{:child {:type :string :required true}}' "
$(start_step one '(:child data)' dup cancel true)
$(start_step two '(:child data)' dup cancel true)")
    read -r DUP_WF _ <<< "$(make_workflow control-duplicate-label "${DUP_SOURCE}")"
    DUP=$(launch "${DUP_WF}" "$(jq -nc --arg c "${CHILD_WF}" '{child: $c}')")
    [ "$(wait_status "${DUP}" failed 120)" = "failed" ] || { print_error "A reused label should fail the run: $(instance_row "${DUP}")"; exit 1; }
    instance_row "${DUP}" | grep -q "CONTROL_LABEL_CONFLICT" || { print_error "Expected CONTROL_LABEL_CONFLICT: $(instance_row "${DUP}")"; exit 1; }
    [ "$(children_of "${DUP}")" = "1" ] || { print_error "The conflicting start admitted a child"; exit 1; }
    print_success "A reused run label is CONTROL_LABEL_CONFLICT and admits nothing ✓"

    print_step "Stage 3: control's children hold at most their share (4 of 5)..."
    # A child that keeps running (an in-process agent sleep, not a parked
    # wf/delay), so it holds its slot while the parent starts the next one.
    BUSY_SOURCE=$(lisp_workflow control-busy '{:n {:type :integer}}' '
        busy (testkit/delay-in-ms {:delay_value 20000} {:max-retries 0})')
    read -r BUSY_WF _ <<< "$(make_workflow control-busy "${BUSY_SOURCE}")"
    FAN_BINDINGS=""
    for i in 1 2 3 4 5; do
        FAN_BINDINGS="${FAN_BINDINGS}
$(start_step "s${i}" '(:child data)' "busy-${i}" leave_running true)"
    done
    FAN_SOURCE=$(lisp_workflow control-fan-out '{:child {:type :string :required true}}' "${FAN_BINDINGS}")
    read -r FAN_WF _ <<< "$(make_workflow control-fan-out "${FAN_SOURCE}")"
    OUTSIDE_SOURCE=$(lisp_workflow control-outside "" "")
    read -r OUTSIDE_WF _ <<< "$(make_workflow control-outside "${OUTSIDE_SOURCE}")"
    FAN=$(launch "${FAN_WF}" "$(jq -nc --arg c "${BUSY_WF}" '{child: $c}')")
    [ "$(wait_status "${FAN}" failed 120)" = "failed" ] || { print_error "The fifth child should not fit: $(instance_row "${FAN}")"; exit 1; }
    instance_row "${FAN}" | grep -q "CONTROL_CAPACITY_RATE_LIMITED" || { print_error "Expected CONTROL_CAPACITY_RATE_LIMITED: $(instance_row "${FAN}")"; exit 1; }
    [ "$(children_of "${FAN}")" = "4" ] || { print_error "Expected four admitted children, got $(children_of "${FAN}")"; exit 1; }
    RESP=$(api_post "/workflows/${OUTSIDE_WF}/execute" '{"inputs": {"data": {}, "variables": {}}}')
    OUTSIDE=$(echo "${RESP}" | jq -r '.data.instanceId // empty')
    [ -n "${OUTSIDE}" ] || { print_error "An outside trigger should be admitted while control holds its share: ${RESP}"; exit 1; }
    [ "$(wait_status "${OUTSIDE}" completed 120)" = "completed" ] || { print_error "The outside run did not finish: $(instance_row "${OUTSIDE}")"; exit 1; }
    print_success "The fifth running child is CONTROL_CAPACITY_RATE_LIMITED; an outside trigger still runs ✓"
fi

if stage_enabled 4; then
    # -----------------------------------------------------------------------
    # Stage 4: ownership.
    # -----------------------------------------------------------------------
    labelled_child() {
        psql_quiet -d "${TEST_DB_SERVER}" -c \
            "SELECT instance_id FROM execution_requests WHERE tenant_id = '${TENANT}' AND parent_instance_id = '$1' AND run_label = '$2'"
    }
    own_start_step() {
        # id, label, policy: a `let` binding
        cat <<LISP
        $1 (control/start {:workflowId (:child data) :runLabel "$2" :parentClosePolicy "$3"
                           :inputs {:data {} :variables {}}}
                          {:max-retries 0 :durable true})
LISP
    }
    own_get_step() {
        # id, instance id expression: a `let` binding
        echo "        $1 (control/get {:instanceId $2} {:max-retries 0})"
    }
    # control:get of a run through the test endpoint; echoes its status.
    # control:get of a run through the (rate-limited) test endpoint; echoes
    # its status.
    control_status() {
        local resp
        for _ in {1..10}; do
            resp=$(test_control get "{\"instanceId\": \"$1\"}")
            case "${resp}" in *"Rate limit exceeded"*) sleep 1 ;; *) break ;; esac
        done
        echo "${resp}" \
            | jq -r '[.. | objects | select(has("instance")) | .instance.status][0] // "unreadable"' 2>/dev/null \
            || echo "unreadable"
    }
    no_running_not_started() {
        local id st
        for id in "$@"; do
            st=$(control_status "${id}")
            [ "${st}" != "not_started" ] || { print_error "Child ${id} reads not-started while it runs"; exit 1; }
        done
    }
    # Wait for a child to be cancelled, checking it never reads not-started.
    wait_cancelled() {
        local id="$1" limit="$2" st deadline
        deadline=$(( $(date +%s) + limit ))
        while [ "$(date +%s)" -lt "${deadline}" ]; do
            st=$(instance_status "${id}")
            [ "${st}" = "cancelled" ] && return 0
            case "${st}" in completed|finished|failed) print_error "Child ${id} ended ${st}, not cancelled"; exit 1 ;; esac
            no_running_not_started "${id}"
            sleep 2
        done
        print_error "Child ${id} was not cancelled: $(instance_row "${id}")"; exit 1
    }
    make_workflow_uncompiled() {
        local name="$1" source="$2" resp wf_id
        resp=$(api_post /workflows/create "{\"name\": \"${name}\", \"description\": \"control e2e\"}")
        wf_id=$(echo "${resp}" | jq -r '.data.id // empty')
        [ -n "${wf_id}" ] || { print_error "Workflow create failed: ${resp}"; exit 1; }
        resp=$(api_post "/workflows/${wf_id}/update" "$(jq -nc --arg src "${source}" '{lispSource: $src}')")
        [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Update failed: ${resp}"; exit 1; }
        echo "${wf_id}"
    }

    # Earlier stages leave busy children holding control's share of the
    # concurrency limit for a while; start once they have finished.
    for _ in {1..120}; do
        [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM instances WHERE tenant_id = '${TENANT}' AND status IN ('pending', 'running')")" = "0" ] && break
        sleep 1
    done

    OWNED_SOURCE=$(lisp_workflow control-owned "" '
        approve (wf/wait-for-signal {:name "Approve"
                                     :response-schema {:approved {:type :boolean :required true}}})')
    read -r OWNED_WF _ <<< "$(make_workflow control-owned "${OWNED_SOURCE}")"
    CHILD_DATA=$(jq -nc --arg c "${OWNED_WF}" '{child: $c, missing: "no-such-run"}')
    PARENT_INPUTS='{:child {:type :string :required true} :missing {:type :string :required true}}'

    print_step "Stage 4: a parent fails; its cancel child follows, its leave_running child stays..."
    FAILING_SOURCE=$(lisp_workflow control-failing-parent "${PARENT_INPUTS}" "
$(own_start_step startC c cancel)
$(own_start_step startL l leave_running)
        hold (wf/delay 4000)
$(own_get_step boom '(:missing data)')")
    read -r FAILING_WF _ <<< "$(make_workflow control-failing-parent "${FAILING_SOURCE}")"
    P_FAIL=$(launch "${FAILING_WF}" "${CHILD_DATA}")
    for _ in {1..60}; do [ -n "$(labelled_child "${P_FAIL}" l)" ] && break; sleep 0.5; done
    C_FAIL=$(labelled_child "${P_FAIL}" c); L_FAIL=$(labelled_child "${P_FAIL}" l)
    [ -n "${C_FAIL}" ] && [ -n "${L_FAIL}" ] || { print_error "The failing parent did not start both children"; exit 1; }
    for child in "${C_FAIL}" "${L_FAIL}"; do
        [ "$(wait_status "${child}" suspended 90)" = "suspended" ] || { print_error "Child ${child} did not park: $(instance_row "${child}")"; exit 1; }
        ST=$(control_status "${child}")
        [ "${ST}" = "suspended" ] || { print_error "control:get should read the parked child as suspended, got '${ST}': $(test_control get "{\"instanceId\": \"${child}\"}" | head -c 400)"; exit 1; }
    done
    [ "$(wait_status "${P_FAIL}" failed 120)" = "failed" ] || { print_error "The parent should fail: $(instance_row "${P_FAIL}")"; exit 1; }
    wait_cancelled "${C_FAIL}" 90
    grep -q "parent ${P_FAIL} terminated (failed)" "${TEST_LOG}" || { print_error "No parent-close reason in the log"; exit 1; }
    grep -q "platform:parent-close" "${TEST_LOG}" || { print_error "The cascade did not act as platform:parent-close"; exit 1; }
    print_success "Parent failed: the cancel child was cancelled (parent ${P_FAIL} terminated (failed)) ✓"

    print_step "Stage 4: a parent completes; its cancel child follows..."
    DONE_PARENT_SOURCE=$(lisp_workflow control-completing-parent "${PARENT_INPUTS}" "
$(own_start_step startC c cancel)
$(own_start_step startL l leave_running)
        hold (wf/delay 4000)
$(own_get_step getC '(:instanceId startC)')
$(own_get_step getL '(:instanceId startL)')" '{:getC getC :getL getL}')
    read -r DONE_PARENT_WF _ <<< "$(make_workflow control-completing-parent "${DONE_PARENT_SOURCE}")"
    P_DONE=$(launch "${DONE_PARENT_WF}" "${CHILD_DATA}")
    [ "$(wait_status "${P_DONE}" completed 120)" = "completed" ] || { print_error "The parent should complete: $(instance_row "${P_DONE}")"; exit 1; }
    OUT=$(instance_output "${P_DONE}")
    C_DONE=$(echo "${OUT}" | jq -r '.getC.instance.instanceId'); L_DONE=$(echo "${OUT}" | jq -r '.getL.instance.instanceId')
    for status in "$(echo "${OUT}" | jq -r '.getC.instance.status')" "$(echo "${OUT}" | jq -r '.getL.instance.status')"; do
        case "${status}" in not_started|null|"") print_error "The parent read a live child as '${status}': ${OUT}"; exit 1 ;; esac
    done
    wait_cancelled "${C_DONE}" 90
    print_success "Parent completed: the cancel child was cancelled; the parent never read a live child as not-started ✓"

    print_step "Stage 4: the parent ends while the server is down (SIGKILL)..."
    CRASH_SOURCE=$(lisp_workflow control-crashing-parent "${PARENT_INPUTS}" "
$(own_start_step startC c cancel)
        hold (wf/delay 120000)")
    read -r CRASH_WF _ <<< "$(make_workflow control-crashing-parent "${CRASH_SOURCE}")"
    P_CRASH=$(launch "${CRASH_WF}" "${CHILD_DATA}")
    for _ in {1..60}; do [ -n "$(labelled_child "${P_CRASH}" c)" ] && break; sleep 0.5; done
    C_CRASH=$(labelled_child "${P_CRASH}" c)
    [ "$(wait_status "${C_CRASH}" suspended 90)" = "suspended" ] || { print_error "Child did not park: $(instance_row "${C_CRASH}")"; exit 1; }
    [ "$(wait_status "${P_CRASH}" suspended 90)" = "suspended" ] || { print_error "Parent did not park in its Delay: $(instance_row "${P_CRASH}")"; exit 1; }
    crash_server
    # No parent code runs: the parent is ended out of band while the platform
    # is down, and only the parent link can carry the policy.
    psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "UPDATE instances SET status = 'failed', finished_at = NOW(), sleep_until = NULL, error = 'e2e: ended while the platform was down' WHERE instance_id = '${P_CRASH}'" >/dev/null
    start_server
    wait_cancelled "${C_CRASH}" 90
    [ "$(instance_status "${L_FAIL}")" = "suspended" ] || { print_error "The leave_running child did not survive: $(instance_row "${L_FAIL}")"; exit 1; }
    [ "$(instance_status "${L_DONE}")" = "suspended" ] || { print_error "The leave_running child did not survive: $(instance_row "${L_DONE}")"; exit 1; }
    no_running_not_started "${L_FAIL}" "${L_DONE}"
    print_success "After a SIGKILL restart the cascade cancelled the child; leave_running children survived ✓"

    print_step "Stage 4: a child held in admission is cancelled there and never runs..."
    HELD_SOURCE=$(lisp_workflow control-held "" "")
    HOLD_SOURCE=$(lisp_workflow control-holding-parent "${PARENT_INPUTS}" "
$(own_start_step startH h cancel)
        hold (wf/delay 3000)
$(own_get_step boom '(:missing data)')")
    read -r HOLD_WF _ <<< "$(make_workflow control-holding-parent "${HOLD_SOURCE}")"
    # With compilations off the held child's workflow, saved only now, can
    # never compile, so it stays in admission (retried as not compiled yet)
    # while its parent runs and fails.
    crash_server
    SERVER_EXTRA_ENV="MAX_CONCURRENT_COMPILATIONS=0" start_server
    HELD_WF=$(make_workflow_uncompiled control-held "${HELD_SOURCE}")
    P_HOLD=$(launch "${HOLD_WF}" "$(jq -nc --arg c "${HELD_WF}" '{child: $c, missing: "no-such-run"}')")
    [ "$(wait_status "${P_HOLD}" failed 120)" = "failed" ] || { print_error "The holding parent should fail: $(instance_row "${P_HOLD}")"; exit 1; }
    H=$(labelled_child "${P_HOLD}" h)
    [ -n "${H}" ] || { print_error "The holding parent did not admit its child"; exit 1; }
    ST=""
    for _ in {1..60}; do
        ST=$(request_state "${H}")
        case "${ST}" in cancelled*) break ;; esac
        sleep 1
    done
    [ "${ST}" = "cancelled|parent ${P_HOLD} terminated (failed)" ] || { print_error "The held child was not cancelled in admission: '${ST}'"; exit 1; }
    [ -z "$(instance_row "${H}")" ] || { print_error "The held child ran: $(instance_row "${H}")"; exit 1; }
    [ "$(control_status "${H}")" = "cancelled" ] || { print_error "The held child should read cancelled: $(test_control get "{\"instanceId\": \"${H}\"}")"; exit 1; }
    OUTCOME=$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT outcome || '|' || reason FROM instance_external_outcomes WHERE instance_id = '${H}'")
    [ "${OUTCOME}" = "cancelled|parent ${P_HOLD} terminated (failed)" ] || { print_error "Unexpected outcome: '${OUTCOME}'"; exit 1; }
    crash_server
    start_server
    sleep 3
    [ -z "$(instance_row "${H}")" ] || { print_error "The held child ran after the restart: $(instance_row "${H}")"; exit 1; }
    BOTH=$(psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "SELECT count(*) FROM instance_external_outcomes AS o JOIN instances AS i ON i.instance_id = o.instance_id")
    [ "${BOTH}" = "0" ] || { print_error "${BOTH} ids have both a run and a never-launched outcome"; exit 1; }
    print_success "The held child was cancelled in admission, never ran, and reads cancelled ✓"
fi

if stage_enabled 5 || stage_enabled 6; then
    # -----------------------------------------------------------------------
    # Stage 5: parallel approvals through wf/wait-for-instances (its workflows and
    # helpers also serve stage 6).
    # -----------------------------------------------------------------------
    labelled() {
        psql_quiet -d "${TEST_DB_SERVER}" -c \
            "SELECT instance_id FROM execution_requests WHERE tenant_id = '${TENANT}' AND parent_instance_id = '$1' AND run_label = '$2'"
    }
    open_request() {
        psql_quiet -d "${TEST_DB_RUNTIME}" -c \
            "SELECT request_id FROM instance_input_requests WHERE instance_id = '$1' AND state = 'open'"
    }
    parked_reason() {
        psql_quiet -d "${TEST_DB_RUNTIME}" -c \
            "SELECT COALESCE(termination_reason::text, '') FROM instances WHERE instance_id = '$1'"
    }
    busy_runs() {
        psql_quiet -d "${TEST_DB_RUNTIME}" -c \
            "SELECT count(*) FROM instances WHERE tenant_id = '${TENANT}' AND status IN ('pending', 'running')"
    }
    # Answer a child's open wf/wait-for-signal request through the public API.
    answer() {
        local child="$1" approved="$2" request resp
        request=""
        for _ in {1..60}; do
            request=$(open_request "${child}")
            [ -n "${request}" ] && break
            sleep 1
        done
        [ -n "${request}" ] || { print_error "Child ${child} has no open request: $(instance_row "${child}")"; exit 1; }
        resp=$(api_post "/signals/${child}" "$(jq -nc --arg r "${request}" --arg o "e2e-answer-${child}" --argjson a "${approved}" \
            '{requestId: $r, operationId: $o, payload: {approved: $a}}')")
        [ "$(echo "${resp}" | jq -r '.success // false')" = "true" ] || { print_error "Answering ${child} failed: ${resp}"; exit 1; }
    }
    approvals_step() {
        # id, label, policy: a `let` binding
        cat <<LISP
        $1 (control/start {:workflowId (:approver data) :runLabel "$2" :parentClosePolicy "$3"
                           :inputs {:data {} :variables {}}}
                          {:max-retries 0 :durable true})
LISP
    }
    # A parent that starts the Finance and Legal approvals, then waits on
    # both with a wf/wait-for-instances step; `timed` adds a 25 s
    # :deadline-ms and `read` a control:get of finance after the wake.
    approvals_source() {
        # name, policy, mode, timed, read
        local deadline="" read_binding="" read_result=""
        [ "$4" = "true" ] && deadline=" :deadline-ms 25000"
        if [ "${5:-false}" = "true" ]; then
            read_binding="
        read (control/get {:instanceId (:instanceId finance)} {:max-retries 0})"
            read_result=" :read read"
        fi
        lisp_workflow "$1" '{:approver {:type :string :required true}}' "
$(approvals_step finance finance "$2")
$(approvals_step legal legal "$2")
        wait (wf/wait-for-instances [(:instanceId finance) (:instanceId legal)]
                                    {:name \"Wait for approvals\" :mode :$3${deadline}})${read_binding}" \
            "{:result wait :finance (:instanceId finance) :legal (:instanceId legal)${read_result}}"
    }
    # Launch a parent; wait until it parks on both approvals; echo "parent finance legal".
    parked_parent() {
        local wf="$1" data="$2" parent finance legal
        parent=$(launch "${wf}" "${data}")
        for _ in {1..60}; do [ -n "$(labelled "${parent}" legal)" ] && break; sleep 0.5; done
        finance=$(labelled "${parent}" finance); legal=$(labelled "${parent}" legal)
        [ -n "${finance}" ] && [ -n "${legal}" ] || { print_error "Parent ${parent} did not start both approvals"; exit 1; }
        for child in "${finance}" "${legal}"; do
            [ "$(wait_status "${child}" suspended 90)" = "suspended" ] || { print_error "Approval ${child} did not park: $(instance_row "${child}")"; exit 1; }
        done
        [ "$(wait_status "${parent}" suspended 90)" = "suspended" ] || { print_error "Parent ${parent} did not park: $(instance_row "${parent}")"; exit 1; }
        for _ in {1..30}; do [ "$(parked_reason "${parent}")" = "waiting_instances" ] && break; sleep 0.5; done
        [ "$(parked_reason "${parent}")" = "waiting_instances" ] || { print_error "Parent ${parent} is not waiting on its children: '$(parked_reason "${parent}")'"; exit 1; }
        echo "${parent} ${finance} ${legal}"
    }
    # `parked_parent` runs in a command substitution, where its `exit` only
    # leaves the subshell: stop here when it did not name all three runs.
    parked_or_exit() { [ -n "${3:-}" ] || { print_error "No parked parent"; exit 1; }; }

    # Earlier stages leave children holding control's share for a while.
    for _ in {1..120}; do [ "$(busy_runs)" = "0" ] && break; sleep 1; done

    APPROVER_SOURCE=$(lisp_workflow control-approver "" '
        approve (wf/wait-for-signal {:name "Approve"
                                     :response-schema {:approved {:type :boolean :required true}}})' \
        '{:decision approve}')
    read -r APPROVER_WF _ <<< "$(make_workflow control-approver "${APPROVER_SOURCE}")"
    read -r ALL_WF _ <<< "$(make_workflow control-approvals-all "$(approvals_source control-approvals-all cancel all false)")"
    read -r ANY_WF _ <<< "$(make_workflow control-approvals-any "$(approvals_source control-approvals-any leave_running any false)")"
    read -r TIMED_WF _ <<< "$(make_workflow control-approvals-timed "$(approvals_source control-approvals-timed leave_running all true)")"
    APPROVER_DATA=$(jq -nc --arg a "${APPROVER_WF}" '{approver: $a}')
fi

if stage_enabled 5; then
    for order in finance-first legal-first; do
        print_step "Stage 5: parallel approvals, answered ${order}..."
        read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${ALL_WF}" "${APPROVER_DATA}")"
        parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
        # Parked with both approvals parked: nothing holds a runner slot, so an
        # outside trigger still runs under MAX_CONCURRENT_EXECUTIONS=5.
        [ "$(busy_runs)" = "0" ] || { print_error "A parked parent or approval holds a slot: $(busy_runs) busy"; exit 1; }
        REASON=$(test_control get "{\"instanceId\": \"${PARENT}\"}" | jq -r '.output.instance.suspensionReason // .result.instance.suspensionReason // empty')
        [ "${REASON}" = "waiting_instances" ] || { print_error "Expected suspensionReason waiting_instances, got '${REASON}'"; exit 1; }
        REASON=$(instance_suspension_reason "${PARENT}")
        [ "${REASON}" = "waiting_instances" ] || { print_error "The executions API should report suspensionReason waiting_instances, got '${REASON}'"; exit 1; }
        # The parked wait step reads waiting (the run-status vocabulary of the
        # steps endpoint), and the legacy status=suspended filter finds it.
        WAIT_ROWS=$(step_rows "${ALL_WF}" "${PARENT}" | jq -c '[.[] | select(.stepId == "wait") | .status]')
        [ "${WAIT_ROWS}" = '["suspended"]' ] || { print_error "The parked wait step should read waiting once: ${WAIT_ROWS}"; exit 1; }
        SUSPENDED=$(step_rows "${ALL_WF}" "${PARENT}" "&status=suspended" | jq -c '[.[].stepId]')
        [ "${SUSPENDED}" = '["wait"]' ] || { print_error "status=suspended should find the wait step: ${SUSPENDED}"; exit 1; }
        [ "$(step_rows "${ALL_WF}" "${PARENT}" "&status=running" | jq 'length')" = "0" ] \
            || { print_error "status=running should find nothing in a suspended run"; exit 1; }
        if [ "${order}" = "finance-first" ]; then FIRST="${FINANCE}"; SECOND="${LEGAL}"; else FIRST="${LEGAL}"; SECOND="${FINANCE}"; fi
        answer "${FIRST}" true
        [ "$(wait_status "${FIRST}" completed 90)" = "completed" ] || { print_error "The first approval did not finish: $(instance_row "${FIRST}")"; exit 1; }
        sleep 3
        [ "$(instance_status "${PARENT}")" = "suspended" ] || { print_error "One answer woke an \`all\` wait: $(instance_row "${PARENT}")"; exit 1; }
        answer "${SECOND}" false
        [ "$(wait_status "${PARENT}" completed 120)" = "completed" ] || { print_error "The parent did not finish: $(instance_row "${PARENT}")"; exit 1; }
        OUT=$(instance_output "${PARENT}")
        [ "$(echo "${OUT}" | jq -r '.result.resolution')" = "satisfied" ] || { print_error "Unexpected resolution: ${OUT}"; exit 1; }
        [ "$(echo "${OUT}" | jq -r '.result.finished | map(.instanceId) | join(",")')" = "${FIRST},${SECOND}" ] \
            || { print_error "Finished should list the approvals in answer order: ${OUT}"; exit 1; }
        [ "$(echo "${OUT}" | jq -r --arg f "${FINANCE}" '.result.finished[] | select(.instanceId == $f) | .output.decision.approved')" \
            = "$([ "${order}" = "finance-first" ] && echo true || echo false)" ] || { print_error "Finance's decision is missing: ${OUT}"; exit 1; }
        [ "$(echo "${OUT}" | jq -r '.result.remaining | length')" = "0" ] || { print_error "Nothing should remain: ${OUT}"; exit 1; }
        [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM instance_waits WHERE waiter_instance_id = '${PARENT}'")" = "0" ] \
            || { print_error "The settled wait was not released"; exit 1; }
        # The replayed steps and the re-entered wait step report one row each.
        ROWS=$(step_rows "${ALL_WF}" "${PARENT}" | jq -c 'group_by(.stepId) | map({key: .[0].stepId, value: (map(.status) | join(","))}) | from_entries')
        [ "${ROWS}" = '{"finance":"completed","legal":"completed","wait":"completed"}' ] \
            || { print_error "Each step should report one finished row after the resume: ${ROWS}"; exit 1; }
        print_success "Both approvals answered (${order}): the parent parked slot-free, its wait step read suspended, and it resumed with both results and one row per step ✓"
    done

    print_step "Stage 5: pausing a parked parent holds it (D4)..."
    read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${ALL_WF}" "${APPROVER_DATA}")"
    parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
    RESP=$(api_post "/workflows/instances/${PARENT}/pause" '{}')
    [ "$(echo "${RESP}" | jq -r '.data.outcome')" = "applied" ] || { print_error "Pausing the parked parent should apply at once: ${RESP}"; exit 1; }
    answer "${FINANCE}" true
    answer "${LEGAL}" true
    [ "$(wait_status "${LEGAL}" completed 90)" = "completed" ] || { print_error "Legal did not finish: $(instance_row "${LEGAL}")"; exit 1; }
    [ "$(wait_status "${FINANCE}" completed 90)" = "completed" ] || { print_error "Finance did not finish: $(instance_row "${FINANCE}")"; exit 1; }
    sleep 5
    [ "$(instance_status "${PARENT}")" = "paused" ] || { print_error "A paused parent was woken by its children: $(instance_row "${PARENT}")"; exit 1; }
    REASON=$(test_control get "{\"instanceId\": \"${PARENT}\"}" | jq -r '.output.instance.suspensionReason // .result.instance.suspensionReason // empty')
    [ "${REASON}" = "paused" ] || { print_error "Expected suspensionReason paused, got '${REASON}'"; exit 1; }
    REASON=$(instance_suspension_reason "${PARENT}")
    [ "${REASON}" = "paused" ] || { print_error "The executions API should report suspensionReason paused, got '${REASON}'"; exit 1; }
    RESP=$(api_post "/workflows/instances/${PARENT}/resume" '{}')
    [ "$(echo "${RESP}" | jq -r '.data.outcome')" = "applied" ] || { print_error "Resume failed: ${RESP}"; exit 1; }
    [ "$(wait_status "${PARENT}" completed 120)" = "completed" ] || { print_error "The resumed parent did not finish: $(instance_row "${PARENT}")"; exit 1; }
    [ "$(instance_output "${PARENT}" | jq -r '.result.resolution')" = "satisfied" ] || { print_error "Unexpected: $(instance_output "${PARENT}")"; exit 1; }
    print_success "A paused parent stayed paused while its children finished, and resumed to their results ✓"

    print_step "Stage 5: \`any\` with leave_running returns on the first answer (D3)..."
    read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${ANY_WF}" "${APPROVER_DATA}")"
    parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
    answer "${LEGAL}" true
    [ "$(wait_status "${PARENT}" completed 120)" = "completed" ] || { print_error "The any-parent did not finish: $(instance_row "${PARENT}")"; exit 1; }
    OUT=$(instance_output "${PARENT}")
    [ "$(echo "${OUT}" | jq -r '.result.mode + "|" + .result.resolution')" = "any|satisfied" ] || { print_error "Unexpected: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.result.finished | map(.instanceId) | join(",")')" = "${LEGAL}" ] || { print_error "Only legal finished: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.result.remaining | join(",")')" = "${FINANCE}" ] || { print_error "Finance remains: ${OUT}"; exit 1; }
    sleep 8
    [ "$(instance_status "${FINANCE}")" = "suspended" ] || { print_error "The leave_running approval did not survive its parent: $(instance_row "${FINANCE}")"; exit 1; }
    answer "${FINANCE}" true
    [ "$(wait_status "${FINANCE}" completed 90)" = "completed" ] || { print_error "The surviving approval did not finish: $(instance_row "${FINANCE}")"; exit 1; }
    print_success "\`any\` returned on the first answer; the leave_running sibling kept running ✓"

    print_step "Stage 5: a :deadline-ms deadline returns what finished so far..."
    STARTED_MS=$(( $(date +%s) * 1000 ))
    read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${TIMED_WF}" "${APPROVER_DATA}")"
    parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
    answer "${FINANCE}" true
    [ "$(wait_status "${FINANCE}" completed 90)" = "completed" ] || { print_error "Finance did not finish: $(instance_row "${FINANCE}")"; exit 1; }
    [ "$(wait_status "${PARENT}" completed 120)" = "completed" ] || { print_error "The timed parent did not finish at its deadline: $(instance_row "${PARENT}")"; exit 1; }
    [ "$(( $(date +%s) * 1000 ))" -ge "$(( STARTED_MS + 25000 ))" ] || { print_error "The timed parent finished before its deadline"; exit 1; }
    OUT=$(instance_output "${PARENT}")
    [ "$(echo "${OUT}" | jq -r '.result.resolution')" = "deadline" ] || { print_error "Expected resolution deadline: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r --argjson s "${STARTED_MS}" '.result.deadlineMs >= $s + 25000')" = "true" ] || { print_error "deadlineMs is not 25 s after the step: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.result.finished | map(.instanceId) | join(",")')" = "${FINANCE}" ] || { print_error "Only finance finished: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.result.remaining | join(",")')" = "${LEGAL}" ] || { print_error "Legal remains: ${OUT}"; exit 1; }
    # The deadline never cancels a child.
    sleep 3
    [ "$(instance_status "${LEGAL}")" = "suspended" ] || { print_error "The deadline touched the remaining approval: $(instance_row "${LEGAL}")"; exit 1; }
    answer "${LEGAL}" true
    [ "$(wait_status "${LEGAL}" completed 90)" = "completed" ] || { print_error "Legal did not finish: $(instance_row "${LEGAL}")"; exit 1; }
    print_success "The deadline settled the wait with finance finished and legal remaining and still running ✓"

    print_step "Stage 5: a restart while parked resumes the parent..."
    read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${ALL_WF}" "${APPROVER_DATA}")"
    parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
    crash_server
    start_server
    answer "${FINANCE}" true
    answer "${LEGAL}" true
    [ "$(wait_status "${PARENT}" completed 180)" = "completed" ] || { print_error "The parent did not resume after the restart: $(instance_row "${PARENT}")"; exit 1; }
    [ "$(instance_output "${PARENT}" | jq -r '.result.finished | length')" = "2" ] || { print_error "Unexpected: $(instance_output "${PARENT}")"; exit 1; }
    print_success "A parent parked across a SIGKILL restart resumed to both results ✓"

    print_step "Stage 5: empty, unknown and non-child targets..."
    TARGETS_SOURCE=$(lisp_workflow control-wait-targets '{:children {:type :array :required true}}' '
        wait (wf/wait-for-instances (:children data))' '{:result wait}')
    read -r TARGETS_WF _ <<< "$(make_workflow control-wait-targets "${TARGETS_SOURCE}")"
    RUN=$(launch "${TARGETS_WF}" '{"children": []}')
    [ "$(wait_status "${RUN}" completed 120)" = "completed" ] || { print_error "An empty wait should settle: $(instance_row "${RUN}")"; exit 1; }
    [ "$(instance_output "${RUN}" | jq -r '.result.resolution')" = "empty" ] || { print_error "Expected resolution empty: $(instance_output "${RUN}")"; exit 1; }
    RUN=$(launch "${TARGETS_WF}" '{"children": ["no-such-run"]}')
    [ "$(wait_status "${RUN}" failed 120)" = "failed" ] || { print_error "An unknown target should fail: $(instance_row "${RUN}")"; exit 1; }
    instance_row "${RUN}" | grep -q "INSTANCE_WAIT_NOT_FOUND" || { print_error "Expected INSTANCE_WAIT_NOT_FOUND: $(instance_row "${RUN}")"; exit 1; }
    OUTSIDER=$(launch "${APPROVER_WF}")
    [ "$(wait_status "${OUTSIDER}" suspended 90)" = "suspended" ] || { print_error "The outside approval did not park: $(instance_row "${OUTSIDER}")"; exit 1; }
    RUN=$(launch "${TARGETS_WF}" "$(jq -nc --arg o "${OUTSIDER}" '{children: [$o]}')")
    [ "$(wait_status "${RUN}" failed 120)" = "failed" ] || { print_error "A non-child target should fail: $(instance_row "${RUN}")"; exit 1; }
    instance_row "${RUN}" | grep -q "INSTANCE_WAIT_NOT_CHILD" || { print_error "Expected INSTANCE_WAIT_NOT_CHILD: $(instance_row "${RUN}")"; exit 1; }
    answer "${OUTSIDER}" true
    [ "$(wait_status "${OUTSIDER}" completed 90)" = "completed" ] || { print_error "The outside approval did not finish: $(instance_row "${OUTSIDER}")"; exit 1; }
    print_success "An empty list settles empty; unknown and non-child targets fail with INSTANCE_WAIT_* codes ✓"

    print_step "Stage 5: bad placements are validation errors (E028, E131, E147)..."
    expect_code() {
        local code="$1" source="$2" resp wf_id
        resp=$(api_post /workflows/create "{\"name\": \"control-bad-${code}\", \"description\": \"control e2e\"}")
        wf_id=$(echo "${resp}" | jq -r '.data.id // empty')
        resp=$(api_post "/workflows/${wf_id}/update" "$(jq -nc --arg src "${source}" '{lispSource: $src}')")
        if ! echo "${resp}" | grep -q "${code}"; then
            resp=$(api_post "/workflows/${wf_id}/versions/1/compile" '{}' 300)
        fi
        echo "${resp}" | grep -q "${code}" || { print_error "Expected ${code}: $(echo "${resp}" | head -c 600)"; exit 1; }
    }
    WAIT_X='(wf/wait-for-instances ["x"])'
    expect_code E028 "$(lisp_workflow control-bad "" "
        wait ${WAIT_X}" "" false)"
    # The wait is reached only when control:get fails (the old onError edge).
    expect_code E131 "$(lisp_workflow control-bad "" '
        outcome (try (fn [] (control/get {:instanceId "no-such-run"} {:id "boom" :max-retries 0}))
                        (fn [err] (wf/wait-for-instances ["x"] {:id "wait"})))')"
    expect_code E131 "$(lisp_workflow control-bad "" '
        signal (wf/wait-for-signal {:name "Signal"
                                    :response-schema {:ok {:type :boolean :required true}}}
                                   {:on-wait (fn [sig] (wf/wait-for-instances ["x"] {:id "inner"}))})')"
    # A literal deadline must be positive.
    expect_code E147 "$(lisp_workflow control-bad "" '
        wait (wf/wait-for-instances ["x"] {:deadline-ms 0})')"
    print_success "Non-durable (E028), onError and onWait (E131) and non-positive deadline (E147) waits are refused ✓"
fi

if stage_enabled 6; then
    # -----------------------------------------------------------------------
    # Stage 6: package retention and a control upgrade while parked.
    # -----------------------------------------------------------------------
    control_digest_of() {
        shasum -a 256 < "$1/runtara_agent_control.wasm" | awk '{print $1}'
    }
    # The same control agent with a forced version bump: a `version` custom
    # section on the component and a `version` field in its sidecar. The
    # crate version is not embedded in either, so an unmodified rebuild of the
    # same source would carry the same digest.
    bump_control_bundle() {
        python3 - "$1" "$2" <<'PYEOF'
import json, sys
bundle, version = sys.argv[1], sys.argv[2]
def leb(n):
    out = bytearray()
    while True:
        b = n & 0x7f; n >>= 7
        if n: out.append(b | 0x80)
        else: out.append(b); return bytes(out)
path = f"{bundle}/runtara_agent_control.wasm"
name, payload = b"runtara-version", version.encode()
body = leb(len(name)) + name + payload
with open(path, "ab") as f:
    f.write(b"\x00" + leb(len(body)) + body)
path = f"{bundle}/runtara_agent_control.meta.json"
meta = json.load(open(path))
meta["version"] = version
json.dump(meta, open(path, "w"), indent=2)
PYEOF
    }

    for _ in {1..120}; do [ "$(busy_runs)" = "0" ] && break; sleep 1; done
    print_step "Stage 6: a parent parks on its approvals..."
    # This parent reads finance through control after the wake, so the
    # resumed run makes a control call on the pin it was compiled with.
    read -r UPGRADE_WF UPGRADE_V <<< "$(make_workflow control-approvals-upgrade \
        "$(approvals_source control-approvals-upgrade cancel all false true)")"
    OLD_DIGEST=$(control_digest_of "${BUNDLE_DIR}")
    case "$(compiled_pins "${UPGRADE_WF}" "${UPGRADE_V}")" in
        *builtin-artifacts*) print_error "The upgrade parent records a control pin: $(compiled_pins "${UPGRADE_WF}" "${UPGRADE_V}")"; exit 1 ;;
    esac
    read -r PARENT FINANCE LEGAL <<< "$(parked_parent "${UPGRADE_WF}" "${APPROVER_DATA}")"
    parked_or_exit "${PARENT:-}" "${FINANCE:-}" "${LEGAL:-}"
    # An image's package is its artifact, a blob in the store named by digest.
    BLOBS="${TEST_DATA_DIR}/artifacts/blobs/sha256"
    read -r PARENT_IMAGE PARENT_DIGEST <<< "$(psql_quiet -d "${TEST_DB_RUNTIME}" -F ' ' -c \
        "SELECT ii.image_id, img.binary_digest FROM instance_images ii JOIN images img USING (image_id)
         WHERE ii.instance_id = '${PARENT}'")"
    PARENT_PACKAGE="${BLOBS}/${PARENT_DIGEST:-none}"
    [ -n "${PARENT_DIGEST:-}" ] && [ -f "${PARENT_PACKAGE}" ] || { print_error "No package bound to ${PARENT}"; exit 1; }
    # Age the parent's package and binding past any max age, so only the
    # parked-run guard keeps it; add a stale image nothing runs on.
    psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "UPDATE images SET updated_at = now() - interval '30 days' WHERE image_id = '${PARENT_IMAGE}';
         UPDATE instance_images SET created_at = now() - interval '30 days' WHERE image_id = '${PARENT_IMAGE}'" >/dev/null
    # The stale image has a package of its own (one more byte, so its own
    # digest), which cleanup releases with it.
    STALE_IMAGE="stage6-stale-$$"
    STALE_BLOB="${TEST_DATA_DIR}/stage6-stale-blob"
    { cat "${PARENT_PACKAGE}"; printf '\n'; } > "${STALE_BLOB}"
    STALE_DIGEST=$(sha256sum "${STALE_BLOB}" | cut -d' ' -f1)
    mv "${STALE_BLOB}" "${BLOBS}/${STALE_DIGEST}"
    psql_quiet -d "${TEST_DB_RUNTIME}" -c \
        "INSERT INTO images (image_id, tenant_id, name, binary_digest, created_at, updated_at)
         VALUES ('${STALE_IMAGE}', '${TENANT}', 'stage6-stale', '${STALE_DIGEST}',
                 now() - interval '30 days', now() - interval '30 days')" >/dev/null

    print_step "Stage 6: swapping in a version-bumped control bundle while parked..."
    ORIGINAL_BUNDLE="${TEST_DATA_DIR}/components-original"
    rm -rf "${ORIGINAL_BUNDLE}" && cp -R "${BUNDLE_DIR}" "${ORIGINAL_BUNDLE}"
    stop_server
    bump_control_bundle "${BUNDLE_DIR}" "999.0.0-stage6"
    NEW_DIGEST=$(control_digest_of "${BUNDLE_DIR}")
    [ "${NEW_DIGEST}" != "${OLD_DIGEST}" ] || { print_error "The bumped bundle kept the control digest ${OLD_DIGEST}"; exit 1; }
    echo "  old: ${OLD_DIGEST}"
    echo "  new: ${NEW_DIGEST}"
    SERVER_EXTRA_ENV="RUNTARA_IMAGE_CLEANUP_MAX_AGE_DAYS=1" start_server

    # The boot's eager cleanup pass removes the stale image...
    for _ in {1..60}; do
        [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM images WHERE image_id = '${STALE_IMAGE}'")" = "0" ] && break
        sleep 1
    done
    [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM images WHERE image_id = '${STALE_IMAGE}'")" = "0" ] \
        || { print_error "The cleanup pass did not run: the stale image is still registered"; exit 1; }
    [ ! -e "${BLOBS}/${STALE_DIGEST}" ] || { print_error "Cleanup kept the stale image's package"; exit 1; }
    # ...and keeps the parked parent's package.
    [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM images WHERE image_id = '${PARENT_IMAGE}'")" = "1" ] \
        || { print_error "Image cleanup deleted the parked parent's image ${PARENT_IMAGE}"; exit 1; }
    [ -f "${PARENT_PACKAGE}" ] || { print_error "Image cleanup deleted the parked parent's package"; exit 1; }
    [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT count(*) FROM approved_builtin_artifacts WHERE agent_id = 'control'")" = "0" ] \
        || { print_error "The upgrade approved a control version"; exit 1; }
    [ "$(instance_status "${PARENT}")" = "suspended" ] || { print_error "The parent did not stay parked: $(instance_row "${PARENT}")"; exit 1; }

    answer "${FINANCE}" true
    answer "${LEGAL}" true
    [ "$(wait_status "${PARENT}" completed 180)" = "completed" ] || { print_error "The parent did not resume after the upgrade: $(instance_row "${PARENT}")"; exit 1; }
    OUT=$(instance_output "${PARENT}")
    [ "$(echo "${OUT}" | jq -r '.result.resolution + "|" + (.result.finished | length | tostring)')" = "satisfied|2" ] \
        || { print_error "Unexpected result after the upgrade: ${OUT}"; exit 1; }
    [ "$(echo "${OUT}" | jq -r '.read.instance.instanceId + "|" + .read.instance.status')" = "${FINANCE}|completed" ] \
        || { print_error "The control call after the wake did not read finance: ${OUT}"; exit 1; }
    [ "$(psql_quiet -d "${TEST_DB_RUNTIME}" -c "SELECT image_id FROM instance_images WHERE instance_id = '${PARENT}'")" = "${PARENT_IMAGE}" ] \
        || { print_error "The parent was rebound to another image"; exit 1; }
    print_success "The parked parent's package survived cleanup, and after the wake its control call ran on its own composed control bytes ✓"

    print_step "Stage 6: restoring the original bundle..."
    stop_server
    rm -rf "${BUNDLE_DIR}" && mv "${ORIGINAL_BUNDLE}" "${BUNDLE_DIR}"
    start_server
fi

echo
print_success "Control agent stages ${STAGES} passed."
