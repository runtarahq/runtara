#!/bin/bash
# E2E regression: stale compiled artifact repair + idempotent trigger replay.
#
# Prerequisites:
#   - A local runtara-server, Postgres, and Valkey (normally `./start.sh`).
#   - psql, redis-cli, curl, and jq.
#   - RUNTARA_SERVER_DATABASE_URL, RUNTARA_DATABASE_URL, and TENANT_ID in the
#     environment or the repository .env file, and the server's DATA_DIR when it
#     is not the default `.data` (the test removes the image's artifact file from
#     its filesystem artifact store).
#
# The test creates an isolated workflow/image, backs up and removes that image's
# binary, then executes the workflow. The first delivery must stay pending while
# a forced recompilation restores the artifact. Replaying the same event must be
# deduplicated and ACKed without a second instance row.
#
# This test earned its keep: it caught artifact loss being unrecoverable by
# recompilation. The repair fired and the compile reported success, but the
# post-compile reuse branch matched the existing image row on checksums and
# skipped registration, so the deleted file was never rewritten and the event
# retried into the same failure until its budget ran out (13 repair attempts,
# 14 compiles reported successful, one register_image_stream call). Reuse now
# requires the artifact to be on disk as well as the row to match.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DOTENV="${PROJECT_ROOT}/.env"

load_dotenv_value() {
    local name="$1"
    if [ -z "${!name:-}" ] && [ -f "${DOTENV}" ]; then
        local value
        value=$(sed -n "s/^${name}=//p" "${DOTENV}" | tail -1)
        if [ -n "${value}" ]; then
            printf -v "${name}" '%s' "${value}"
            export "${name?}"
        fi
    fi
}

for name in RUNTARA_SERVER_DATABASE_URL RUNTARA_DATABASE_URL TENANT_ID SERVER_PORT \
    VALKEY_HOST VALKEY_PORT VALKEY_TRIGGER_STREAM_PREFIX \
    VALKEY_TRIGGER_CONSUMER_GROUP DATA_DIR; do
    load_dotenv_value "${name}"
done

: "${RUNTARA_SERVER_DATABASE_URL:?set RUNTARA_SERVER_DATABASE_URL or add it to .env}"
: "${RUNTARA_DATABASE_URL:?set RUNTARA_DATABASE_URL or add it to .env}"
: "${TENANT_ID:?set TENANT_ID or add it to .env}"

API_BASE="${API_BASE:-http://127.0.0.1:${SERVER_PORT:-7001}}"
API="${API_BASE}/api/runtime"
VALKEY_HOST="${VALKEY_HOST:-127.0.0.1}"
VALKEY_PORT="${VALKEY_PORT:-6379}"
STREAM="${VALKEY_TRIGGER_STREAM_PREFIX:-runtara:triggers}:${TENANT_ID}"
GROUP="${VALKEY_TRIGGER_CONSUMER_GROUP:-runtara-trigger-workers}"

WORKFLOW_ID=""
IMAGE_ID=""
INSTANCE_ID=""
FIRST_ENTRY_ID=""
REPLAY_ENTRY_ID=""
ARTIFACT=""
ARTIFACT_BACKUP=""

db_scalar() {
    psql "$1" -v ON_ERROR_STOP=1 -tA -c "$2" | tr -d '[:space:]'
}

redis() {
    redis-cli --raw -h "${VALKEY_HOST}" -p "${VALKEY_PORT}" "$@"
}

group_entries_read() {
    redis-cli --json -h "${VALKEY_HOST}" -p "${VALKEY_PORT}" \
        XINFO GROUPS "${STREAM}" \
        | jq -r --arg group "${GROUP}" '.[] | select(.name == $group) | ."entries-read" // 0'
}

wait_for_group_read() {
    local baseline="$1"
    for _ in {1..60}; do
        local current
        current=$(group_entries_read)
        if [ "${current}" -gt "${baseline}" ]; then
            return 0
        fi
        sleep 1
    done
    return 1
}

# Delivery and acknowledgement are two separate Valkey calls, so an entry is
# briefly pending between the read that increments `entries-read` and the XACK
# that clears it. Asserting on a single XPENDING right after the read is a race
# the assertion loses whenever it samples inside that window: the worker
# acknowledged a deduplicated replay six milliseconds after delivery and the
# check ran two milliseconds in. Poll instead — the assertion is still "this
# entry gets acknowledged", it just no longer requires that to be instantaneous.
wait_for_ack() {
    local entry_id="$1"
    for _ in {1..30}; do
        if [ -z "$(redis XPENDING "${STREAM}" "${GROUP}" "${entry_id}" "${entry_id}" 1)" ]; then
            return 0
        fi
        sleep 1
    done
    return 1
}

cleanup() {
    set +e

    if [ -n "${ARTIFACT_BACKUP}" ] && [ -f "${ARTIFACT_BACKUP}" ] \
        && [ -n "${ARTIFACT}" ] && [ ! -f "${ARTIFACT}" ]; then
        mkdir -p "$(dirname "${ARTIFACT}")"
        cp "${ARTIFACT_BACKUP}" "${ARTIFACT}"
        chmod +x "${ARTIFACT}"
    fi

    if [ -n "${INSTANCE_ID}" ]; then
        psql "${RUNTARA_DATABASE_URL}" -v ON_ERROR_STOP=0 >/dev/null <<SQL
DELETE FROM container_registry WHERE instance_id = '${INSTANCE_ID}';
DELETE FROM instances WHERE instance_id = '${INSTANCE_ID}';
SQL
    fi

    if [ -n "${IMAGE_ID}" ]; then
        psql "${RUNTARA_DATABASE_URL}" -v ON_ERROR_STOP=1 -q >/dev/null <<SQL || true
DELETE FROM images WHERE image_id = '${IMAGE_ID}';
SQL
    fi
    if [ -n "${WORKFLOW_ID}" ]; then
        curl -sS -X POST "${API}/workflows/${WORKFLOW_ID}/delete" \
            -H 'Content-Type: application/json' -d '{}' >/dev/null
    fi
    if [ -n "${FIRST_ENTRY_ID}" ]; then
        redis XDEL "${STREAM}" "${FIRST_ENTRY_ID}" >/dev/null
    fi
    if [ -n "${REPLAY_ENTRY_ID}" ]; then
        redis XDEL "${STREAM}" "${REPLAY_ENTRY_ID}" >/dev/null
    fi
    if [ -n "${ARTIFACT_BACKUP}" ]; then
        rm -f "${ARTIFACT_BACKUP}"
    fi
}
trap cleanup EXIT

for command in curl jq psql redis-cli git uuidgen; do
    command -v "${command}" >/dev/null || { echo "missing required command: ${command}"; exit 1; }
done

echo "1. Verifying local build metadata"
HEALTH=$(curl -fsS "${API_BASE}/health")
EXPECTED_COMMIT=$(git -C "${PROJECT_ROOT}" rev-parse --short=12 HEAD)
ACTUAL_COMMIT=$(jq -r '.commit' <<<"${HEALTH}")
# The server must be a build of this checkout. A build of an earlier commit of the
# same branch (HEAD moved on while it ran) still is one; an unrelated build is not.
if [ "${ACTUAL_COMMIT}" != "${EXPECTED_COMMIT}" ]; then
    if git -C "${PROJECT_ROOT}" merge-base --is-ancestor "${ACTUAL_COMMIT}" HEAD 2>/dev/null; then
        echo "  health commit ${ACTUAL_COMMIT} is an ancestor of HEAD ${EXPECTED_COMMIT}; continuing"
    else
        echo "health commit ${ACTUAL_COMMIT} is not HEAD ${EXPECTED_COMMIT} nor an ancestor of it"
        exit 1
    fi
fi

echo "2. Creating and compiling an isolated passthrough workflow"
CREATE_RESPONSE=$(curl -fsS -X POST "${API}/workflows/create" \
    -H 'Content-Type: application/json' \
    -d '{"name":"trigger-replay-idempotency-e2e","description":"temporary stale-artifact and replay regression"}')
WORKFLOW_ID=$(jq -r '.data.id // empty' <<<"${CREATE_RESPONSE}")
[ -n "${WORKFLOW_ID}" ] || { echo "workflow creation failed: ${CREATE_RESPONSE}"; exit 1; }

UPDATE_BODY=$(jq -n --rawfile src "${PROJECT_ROOT}/e2e/workflows/simple_passthrough.rt" \
    '{lispSource: $src}')
UPDATE_RESPONSE=$(curl -fsS -X POST "${API}/workflows/${WORKFLOW_ID}/update" \
    -H 'Content-Type: application/json' -d "${UPDATE_BODY}")
[ "$(jq -r '.success // false' <<<"${UPDATE_RESPONSE}")" = "true" ] || {
    echo "workflow update failed: ${UPDATE_RESPONSE}"
    exit 1
}

VERSION=$(curl -fsS "${API}/workflows/${WORKFLOW_ID}/versions" \
    | jq -r '[.data[]?.version // .data[]?.versionNumber // empty] | max // 1')
COMPILE_RESPONSE=$(curl -fsS --max-time 900 -X POST \
    "${API}/workflows/${WORKFLOW_ID}/versions/${VERSION}/compile" \
    -H 'Content-Type: application/json' -d '{}')
[ "$(jq -r '.success // false' <<<"${COMPILE_RESPONSE}")" = "true" ] || {
    echo "workflow compilation failed: ${COMPILE_RESPONSE}"
    exit 1
}

IMAGE_ID=$(db_scalar "${RUNTARA_SERVER_DATABASE_URL}" \
    "SELECT registered_image_id FROM workflow_compilations WHERE tenant_id = '${TENANT_ID}' AND workflow_id = '${WORKFLOW_ID}' AND version = ${VERSION}")
[ -n "${IMAGE_ID}" ] || { echo "compiled image id was not recorded"; exit 1; }
# An image names its binary by digest in the artifact store; with the server's
# filesystem store (no RUNTARA_ARTIFACT_STORE_URL) that is a file under
# DATA_DIR. An older image row may still carry the file's path instead.
ARTIFACT=$(db_scalar "${RUNTARA_DATABASE_URL}" \
    "SELECT coalesce(binary_path, '') FROM images WHERE tenant_id = '${TENANT_ID}' AND image_id = '${IMAGE_ID}'")
if [ -z "${ARTIFACT}" ]; then
    DIGEST=$(db_scalar "${RUNTARA_DATABASE_URL}" \
        "SELECT binary_digest FROM images WHERE tenant_id = '${TENANT_ID}' AND image_id = '${IMAGE_ID}'")
    [ -n "${DIGEST}" ] || { echo "image ${IMAGE_ID} names neither a binary path nor a digest"; exit 1; }
    ARTIFACT="${DATA_DIR:-${PROJECT_ROOT}/.data}/artifacts/blobs/sha256/${DIGEST#sha256:}"
fi
[ -f "${ARTIFACT}" ] || { echo "compiled artifact is missing before the test: ${ARTIFACT} (set DATA_DIR to the server's)"; exit 1; }

ARTIFACT_BACKUP=$(mktemp -t runtara-trigger-replay-artifact.XXXXXX)
cp "${ARTIFACT}" "${ARTIFACT_BACKUP}"
rm "${ARTIFACT}"

echo "3. Executing against the stale image and waiting for forced repair"
# The first delivery is produced by the server, not hand-crafted here.
#
# This used to XADD a synthetic event built from scratch. The trigger worker now
# refuses any event without a durable source request id — `missing_durable_request_id`,
# a permanent failure — because admission is durable and a producer that bypasses
# it can double-launch. A shell script cannot mint that id without duplicating
# the outbox's invariants, and it should not: driving the real endpoint gets a
# real request row, and the event the worker sees is the one production writes.
#
# The replay in step 4 then re-publishes THAT event verbatim, which is a truer
# test of idempotency than replaying something only this script knows how to build.
READS_BEFORE=$(group_entries_read)
EXECUTE_RESPONSE=$(curl -fsS --max-time 120 -X POST \
    "${API}/workflows/${WORKFLOW_ID}/execute" \
    -H 'Content-Type: application/json' \
    -d '{"inputs":{"data":{"input":{"e2e":true}},"variables":{}}}')
INSTANCE_ID=$(jq -r '.data.instanceId // .data.instance_id // empty' <<<"${EXECUTE_RESPONSE}")
[ -n "${INSTANCE_ID}" ] || { echo "execute did not return an instance id: ${EXECUTE_RESPONSE}"; exit 1; }

# Find the entry the server just published for this instance, and keep its
# payload so the replay can repeat it exactly.
FIRST_ENTRY_ID=""
EVENT=""
for _ in {1..30}; do
    ENTRY=$(redis XREVRANGE "${STREAM}" + - COUNT 50 2>/dev/null || true)
    FIRST_ENTRY_ID=$(awk -v id="${INSTANCE_ID}" '
        /^[0-9]+-[0-9]+$/ { entry = $0 }
        $0 == id { print entry; exit }
    ' <<<"${ENTRY}")
    [ -n "${FIRST_ENTRY_ID}" ] && break
    sleep 1
done
[ -n "${FIRST_ENTRY_ID}" ] || { echo "server published no trigger entry for ${INSTANCE_ID}"; exit 1; }
EVENT=$(redis XRANGE "${STREAM}" "${FIRST_ENTRY_ID}" "${FIRST_ENTRY_ID}" COUNT 1 \
    | awk 'prev == "data" { print; exit } { prev = $0 }')
[ -n "${EVENT}" ] || { echo "could not read the published event payload"; exit 1; }

for _ in {1..120}; do
    INSTANCE_COUNT=$(db_scalar "${RUNTARA_DATABASE_URL}" \
        "SELECT count(*) FROM instances WHERE instance_id = '${INSTANCE_ID}'")
    if [ "${INSTANCE_COUNT}" = "1" ] && [ -f "${ARTIFACT}" ]; then
        break
    fi
    sleep 1
done
[ "${INSTANCE_COUNT:-0}" = "1" ] || { echo "repaired execution never registered"; exit 1; }
[ -f "${ARTIFACT}" ] || { echo "forced recompilation did not restore ${ARTIFACT}"; exit 1; }
wait_for_group_read "${READS_BEFORE}" || { echo "trigger group did not consume first event"; exit 1; }
wait_for_ack "${FIRST_ENTRY_ID}" || {
    echo "first event was not acknowledged after repair"
    exit 1
}
[ -n "$(redis XRANGE "${STREAM}" "${FIRST_ENTRY_ID}" "${FIRST_ENTRY_ID}" COUNT 1)" ] || {
    echo "acknowledged stream entry unexpectedly disappeared"
    exit 1
}

# The direct "post the same instance id twice" probe used to go to the
# environment management API. That API is gone — runtara-environment is a
# library the server calls in-process — and the assertion it made lives in
# runtara-environment's `test_start_instance_replay_is_deduplicated_without_second_launch`,
# which additionally proves no second process was launched. What is left here is
# the part only an end-to-end run can show: a replayed trigger event is consumed,
# acknowledged, and adds no second instance row.
echo "4. Verifying trigger-worker replay deduplication"
READS_BEFORE=$(group_entries_read)
REPLAY_ENTRY_ID=$(redis XADD "${STREAM}" '*' \
    event_type trigger trigger_type http_api instance_id "${INSTANCE_ID}" \
    workflow_id "${WORKFLOW_ID}" data "${EVENT}")
wait_for_group_read "${READS_BEFORE}" || { echo "trigger group did not consume replay"; exit 1; }
wait_for_ack "${REPLAY_ENTRY_ID}" || {
    echo "deduplicated replay was not acknowledged"
    exit 1
}

INSTANCE_COUNT=$(db_scalar "${RUNTARA_DATABASE_URL}" \
    "SELECT count(*) FROM instances WHERE instance_id = '${INSTANCE_ID}'")
[ "${INSTANCE_COUNT}" = "1" ] || {
    echo "expected one instance row after replay, found ${INSTANCE_COUNT}"
    exit 1
}

# Let the real process and its monitor finish before the cleanup trap removes
# runtime rows and image files.
for _ in {1..60}; do
    INSTANCE_STATUS=$(db_scalar "${RUNTARA_DATABASE_URL}" \
        "SELECT status::text FROM instances WHERE instance_id = '${INSTANCE_ID}'")
    case "${INSTANCE_STATUS}" in
        completed|failed|cancelled) break ;;
    esac
    sleep 1
done
case "${INSTANCE_STATUS:-}" in
    completed|failed|cancelled) ;;
    *) echo "instance did not reach a terminal state before cleanup"; exit 1 ;;
esac
# The execution-engine outcome watcher polls independently; give it one cycle
# to observe the terminal row before the cleanup trap removes test data.
sleep 3

echo "PASS: health=${ACTUAL_COMMIT}, stale artifact repaired, replay ACKed, instance rows=1"
