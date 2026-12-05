#!/usr/bin/env bash
# Isolated E2E HTTP / CORS / SSE contract test runner for runtara-ui compatibility.
#
# Launches ephemeral Docker PostgreSQL and Valkey containers with a non-superuser
# role (NOSUPERUSER NOBYPASSRLS) and RUNTARA_REQUIRE_ROW_SECURITY=true, boots a
# clean runtara-server instance in an isolated temp directory, bootstraps API keys
# for primary and secondary tenants, and runs the Python stdlib suite in
# `e2e/ui_contracts/`.
#
# Auth note (`AUTH_PROVIDER=local`):
#   In local auth mode, every `rt_*` API key is bound to `Role::Owner` while still
#   enforcing `ApiKeyScope` (`read_only` -> 403 API_KEY_SCOPE_DENIED on mutations,
#   `full` -> allowed) and multi-tenant isolation (two tenants, `runtara-server tenants add`).
#   Optional OIDC/RBAC tokens (`RUNTARA_E2E_MEMBER_TOKEN`,
#   `RUNTARA_E2E_VIEWER_TOKEN`, `RUNTARA_E2E_ADMIN_TOKEN`) are passed through
#   unchanged when provided.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

SKIP_SERVER_BUILD=false
DRY_RUN=false
FAST_PATH=false
RUNNER_ARGS=()

usage() {
    cat <<'EOF'
Usage: e2e/test_ui_api_contracts.sh [OPTIONS]

Harness options:
  --skip-server-build     Fail fast if runtara-server, WASM components, or seal-sealer are missing
  --dry-run               Validate prerequisites and print the execution plan without mutating state
  -h, --help              Show this help message and exit

Runner options (forwarded to `python3 -m ui_contracts.runner`):
  --tier <all|1|2|3|4>    Filter tests by tier (default: all)
  --feature <id>          Filter tests by feature id (e.g. F01 or F01,F02)
  --pattern <glob>        Filter tests by glob pattern on id/feature/description
  --list                  List registered tests without starting Docker or server
  --self-test             Run offline Python helper unit tests without starting Docker or server
  --junit-xml <path>      Write JUnit XML results to <path>

Environment overrides:
  RUNTARA_SERVER_BIN              Path to runtara-server binary (default: target/debug/runtara-server)
  RUNTARA_AGENT_COMPONENTS_DIR    Path to wasm32-wasip2/release components
  SEAL_SEALER_BIN                 Path to seal-sealer binary (default: PATH or target/e2e-tools/bin/seal-sealer)
  RUNTARA_E2E_PG_IMAGE            Postgres image (default: pgvector/pgvector:pg16)
  RUNTARA_E2E_VALKEY_IMAGE        Valkey image (default: valkey/valkey:8-alpine)
  UI_CONTRACTS_KEEP=1             Keep temp data directory & logs on exit
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-server-build)
            SKIP_SERVER_BUILD=true
            shift
            ;;
        --dry-run)
            DRY_RUN=true
            shift
            ;;
        --list|--self-test)
            FAST_PATH=true
            RUNNER_ARGS+=("$1")
            shift
            ;;
        --tier|--feature|--pattern|--junit-xml)
            if [[ $# -lt 2 ]]; then
                echo "ERROR: $1 requires a value" >&2
                exit 2
            fi
            RUNNER_ARGS+=("$1" "$2")
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "ERROR: Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

# Fast-path for offline commands (--list / --self-test)
if [[ "${FAST_PATH}" == "true" && "${DRY_RUN}" == "false" ]]; then
    exec env PYTHONPATH="${SCRIPT_DIR}" python3 -m ui_contracts.runner ${RUNNER_ARGS[@]+"${RUNNER_ARGS[@]}"}
fi

RUNTARA_SERVER_BIN="${RUNTARA_SERVER_BIN:-${PROJECT_ROOT}/target/debug/runtara-server}"
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-${PROJECT_ROOT}/target/wasm32-wasip2/release}"
RUNTARA_E2E_PG_IMAGE="${RUNTARA_E2E_PG_IMAGE:-pgvector/pgvector:pg16}"
RUNTARA_E2E_VALKEY_IMAGE="${RUNTARA_E2E_VALKEY_IMAGE:-valkey/valkey:8-alpine}"
SQLX_OFFLINE="${SQLX_OFFLINE:-true}"

TENANT="${RUNTARA_E2E_TENANT:-ui_contracts_primary}"
SECOND_TENANT="${RUNTARA_E2E_OTHER_TENANT:-ui_contracts_secondary}"
RUN_SUFFIX="$$_$(date +%s)_$(python3 -c 'import secrets; print(secrets.token_hex(3))')"
PG_CONTAINER="runtara-ui-e2e-pg-${RUN_SUFFIX}"
VALKEY_CONTAINER="runtara-ui-e2e-valkey-${RUN_SUFFIX}"

print_step() {
    echo "[STEP] $1"
}

print_error() {
    echo "[ERROR] $1" >&2
}

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        print_error "Required command '$1' was not found on PATH."
        exit 1
    fi
}

has_agent_wasm() {
    local dir="$1"
    [[ -f "${dir}/runtara_lisp_component.wasm" ]] || return 1
    compgen -G "${dir}/runtara_agent_*.wasm" >/dev/null 2>&1 || return 1
    return 0
}

seal_rev_from_cargo() {
    python3 - "${PROJECT_ROOT}/crates/runtara-connections/Cargo.toml" <<'PY'
import re, sys
with open(sys.argv[1], "r", encoding="utf-8") as fh:
    text = fh.read()
m = re.search(r'^seal-broker\s*=\s*\{[^}]*\brev\s*=\s*"([^"]+)"', text, re.M)
if not m:
    raise SystemExit("Could not find seal-broker rev in Cargo.toml")
print(m.group(1))
PY
}

resolve_seal_sealer() {
    if [[ -n "${SEAL_SEALER_BIN:-}" ]]; then
        if [[ -f "${SEAL_SEALER_BIN}" && -x "${SEAL_SEALER_BIN}" ]]; then
            echo "${SEAL_SEALER_BIN}"
            return 0
        fi
        return 1
    fi
    local on_path=""
    on_path="$(command -v seal-sealer 2>/dev/null || true)"
    if [[ -n "${on_path}" && -f "${on_path}" && -x "${on_path}" ]]; then
        echo "${on_path}"
        return 0
    fi
    local fallback="${PROJECT_ROOT}/target/e2e-tools/bin/seal-sealer"
    if [[ -f "${fallback}" && -x "${fallback}" ]]; then
        echo "${fallback}"
        return 0
    fi
    return 1
}

require_cmd python3
require_cmd docker

SEAL_REV="$(seal_rev_from_cargo)"

if [[ "${DRY_RUN}" == "true" ]]; then
    server_status="present (${RUNTARA_SERVER_BIN})"
    if [[ ! -f "${RUNTARA_SERVER_BIN}" || ! -x "${RUNTARA_SERVER_BIN}" ]]; then
        if [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
            server_status="MISSING (would fail fast under --skip-server-build)"
        else
            server_status="missing (would run: SQLX_OFFLINE=${SQLX_OFFLINE} cargo build -p runtara-server --bin runtara-server)"
        fi
    fi

    components_status="present (${COMPONENTS_DIR})"
    if ! has_agent_wasm "${COMPONENTS_DIR}"; then
        if [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
            components_status="MISSING (would fail fast; run scripts/build-agent-components.sh)"
        else
            components_status="missing (would run: scripts/build-agent-components.sh)"
        fi
    fi

    sealer_status=""
    if [[ -n "${SEAL_SEALER_BIN:-}" ]] && [[ ! -f "${SEAL_SEALER_BIN}" || ! -x "${SEAL_SEALER_BIN}" ]]; then
        sealer_status="INVALID (SEAL_SEALER_BIN=${SEAL_SEALER_BIN} is not an executable file)"
    elif resolved_sealer="$(resolve_seal_sealer)"; then
        sealer_status="present (${resolved_sealer})"
    elif [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
        sealer_status="MISSING (would fail fast under --skip-server-build; install seal-sealer rev ${SEAL_REV})"
    else
        sealer_status="missing (would run: cargo install --locked --git https://github.com/runtarahq/seal --rev ${SEAL_REV} seal-sealer --root ${PROJECT_ROOT}/target/e2e-tools)"
    fi

    cat <<EOF
=== Dry Run Plan: e2e/test_ui_api_contracts.sh ===
  Project root:         ${PROJECT_ROOT}
  Skip server build:    ${SKIP_SERVER_BUILD}
  Fast-path mode:       ${FAST_PATH}
  runtara-server bin:   ${server_status}
  Agent WASM dir:       ${components_status}
  seal-sealer bin:      ${sealer_status}
  Docker Postgres:      ${PG_CONTAINER} (image=${RUNTARA_E2E_PG_IMAGE}, bind=127.0.0.1::5432)
  Docker Valkey:        ${VALKEY_CONTAINER} (image=${RUNTARA_E2E_VALKEY_IMAGE}, bind=127.0.0.1::6379)
  Databases & role:     NOSUPERUSER NOBYPASSRLS role 'runtara_app' owning 'runtara_server', 'runtara', 'runtara_obm_primary', 'runtara_obm_secondary'
  Extensions:           runtara_server/runtara_obm_*=(uuid-ossp, pg_trgm, vector, fuzzystrmatch), runtara=(uuid-ossp, pg_trgm), enum_eq LEAKPROOF
  Object model setup:   runtara-server object-model set --tenant-id <tenant> --if-unset (primary -> runtara_obm_primary, secondary -> runtara_obm_secondary)
  Server isolation:     empty 0600 .env in mktemp DATA_DIR, env -i, ephemeral loopback ports
  Server settings:      AUTH_PROVIDER=local, RUNTARA_REQUIRE_ROW_SECURITY=true, ENABLE_OPENAPI_DOCS=1
  Tenants:              primary=${TENANT}, secondary=${SECOND_TENANT}
  Auth bootstrap:       POST /api/runtime/api-keys (owner/full, read_only, readwrite/full) + cloned second-tenant row
  Python command:       PYTHONPATH=${SCRIPT_DIR} python3 -m ui_contracts.runner ${RUNNER_ARGS[*]-}
EOF
    exit 0
fi

docker info >/dev/null 2>&1 || {
    print_error "Docker daemon is not reachable."
    exit 1
}

# Pre-flight binary, WASM component, and seal-sealer checks
if [[ ! -f "${RUNTARA_SERVER_BIN}" || ! -x "${RUNTARA_SERVER_BIN}" ]]; then
    if [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
        print_error "Missing executable runtara-server at ${RUNTARA_SERVER_BIN} (--skip-server-build set)."
        exit 1
    fi
    print_step "Building runtara-server..."
    (cd "${PROJECT_ROOT}" && SQLX_OFFLINE="${SQLX_OFFLINE}" cargo build -p runtara-server --bin runtara-server >&2)
fi

if ! has_agent_wasm "${COMPONENTS_DIR}"; then
    if [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
        print_error "Missing WASM components in ${COMPONENTS_DIR}. Run: ${PROJECT_ROOT}/scripts/build-agent-components.sh"
        exit 1
    fi
    print_step "Building agent/stdlib WASM components via scripts/build-agent-components.sh..."
    (cd "${PROJECT_ROOT}" && bash "${PROJECT_ROOT}/scripts/build-agent-components.sh" >&2)
fi

if [[ -n "${SEAL_SEALER_BIN:-}" ]] && [[ ! -f "${SEAL_SEALER_BIN}" || ! -x "${SEAL_SEALER_BIN}" ]]; then
    print_error "SEAL_SEALER_BIN=${SEAL_SEALER_BIN} is not an executable file."
    exit 1
fi
if SEAL_SEALER_RESOLVED="$(resolve_seal_sealer)"; then
    export SEAL_SEALER_BIN="${SEAL_SEALER_RESOLVED}"
else
    if [[ "${SKIP_SERVER_BUILD}" == "true" ]]; then
        print_error "Missing seal-sealer binary (--skip-server-build set). Install with: cargo install --locked --git https://github.com/runtarahq/seal --rev ${SEAL_REV} seal-sealer --root ${PROJECT_ROOT}/target/e2e-tools"
        exit 1
    fi
    print_step "Installing seal-sealer (rev ${SEAL_REV})..."
    cargo install --locked --git https://github.com/runtarahq/seal --rev "${SEAL_REV}" seal-sealer --root "${PROJECT_ROOT}/target/e2e-tools" >&2
    SEAL_SEALER_RESOLVED="${PROJECT_ROOT}/target/e2e-tools/bin/seal-sealer"
    if [[ ! -f "${SEAL_SEALER_RESOLVED}" || ! -x "${SEAL_SEALER_RESOLVED}" ]]; then
        print_error "seal-sealer was not found at ${SEAL_SEALER_RESOLVED} after installation."
        exit 1
    fi
    export SEAL_SEALER_BIN="${SEAL_SEALER_RESOLVED}"
fi

# shellcheck source=../scripts/credential-key.sh
source "${PROJECT_ROOT}/scripts/credential-key.sh"
ensure_credential_key

TEST_DATA_DIR="$(mktemp -d -t runtara_ui_contracts_XXXXXX)"
TEST_LOG="${TEST_DATA_DIR}/server.log"
SERVER_PID=""
PG_STARTED=false
VALKEY_STARTED=false

cleanup() {
    local code=$?
    if [[ -n "${SERVER_PID}" ]] && kill -0 "${SERVER_PID}" 2>/dev/null; then
        kill "${SERVER_PID}" 2>/dev/null || true
        wait "${SERVER_PID}" 2>/dev/null || true
    fi
    if [[ "${VALKEY_STARTED}" == "true" ]]; then
        docker rm -f "${VALKEY_CONTAINER}" >/dev/null 2>&1 || true
    fi
    if [[ "${PG_STARTED}" == "true" ]]; then
        docker rm -f "${PG_CONTAINER}" >/dev/null 2>&1 || true
    fi
    if [[ ${code} -ne 0 && -f "${TEST_LOG}" ]]; then
        echo "--- runtara-server log tail (last 60 lines) ---" >&2
        tail -60 "${TEST_LOG}" >&2 || true
    fi
    if [[ -n "${UI_CONTRACTS_KEEP:-}" ]]; then
        echo "Kept test data directory: ${TEST_DATA_DIR}" >&2
    else
        rm -rf "${TEST_DATA_DIR}" 2>/dev/null || true
    fi
    exit ${code}
}
trap 'exit 130' INT
trap 'exit 143' TERM
trap cleanup EXIT

free_ports() {
    python3 -c '
import socket, sys
count = int(sys.argv[1])
socks = []
ports = []
for _ in range(count):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    ports.append(str(s.getsockname()[1]))
    socks.append(s)
for s in socks:
    s.close()
print(" ".join(ports))
' "$1"
}

print_step "Starting isolated Docker PostgreSQL (${RUNTARA_E2E_PG_IMAGE})..."
PG_SUPER_PASSWORD="$(python3 -c 'import secrets; print(secrets.token_hex(16))')"
docker run -d \
    --name "${PG_CONTAINER}" \
    -e POSTGRES_PASSWORD="${PG_SUPER_PASSWORD}" \
    -e POSTGRES_HOST_AUTH_METHOD=scram-sha-256 \
    -e POSTGRES_USER=postgres \
    -p 127.0.0.1::5432 \
    "${RUNTARA_E2E_PG_IMAGE}" >/dev/null
PG_STARTED=true

PG_PORT="$(docker port "${PG_CONTAINER}" 5432/tcp | head -1 | awk -F: '{print $NF}')"
for _ in $(seq 1 60); do
    if docker exec "${PG_CONTAINER}" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1; then
        break
    fi
    sleep 0.5
done
docker exec "${PG_CONTAINER}" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 || {
    print_error "Docker PostgreSQL did not become ready."
    exit 1
}

print_step "Starting isolated Docker Valkey (${RUNTARA_E2E_VALKEY_IMAGE})..."
docker run -d \
    --name "${VALKEY_CONTAINER}" \
    -p 127.0.0.1::6379 \
    "${RUNTARA_E2E_VALKEY_IMAGE}" >/dev/null
VALKEY_STARTED=true

VALKEY_PORT="$(docker port "${VALKEY_CONTAINER}" 6379/tcp | head -1 | awk -F: '{print $NF}')"
for _ in $(seq 1 40); do
    if docker exec "${VALKEY_CONTAINER}" valkey-cli PING 2>/dev/null | grep -q "PONG"; then
        break
    fi
    sleep 0.25
done
docker exec "${VALKEY_CONTAINER}" valkey-cli PING 2>/dev/null | grep -q "PONG" || {
    print_error "Docker Valkey did not become ready."
    exit 1
}

print_step "Initializing non-superuser role, databases, and extensions..."
DB_PASSWORD="$(python3 -c 'import secrets; print(secrets.token_hex(16))')"
docker exec -e PGPASSWORD="${PG_SUPER_PASSWORD}" -i "${PG_CONTAINER}" psql -U postgres -v ON_ERROR_STOP=1 >/dev/null <<SQL
CREATE ROLE runtara_app LOGIN NOSUPERUSER NOBYPASSRLS PASSWORD '${DB_PASSWORD}';
CREATE DATABASE runtara_server OWNER runtara_app;
CREATE DATABASE runtara OWNER runtara_app;
CREATE DATABASE runtara_obm_primary OWNER runtara_app;
CREATE DATABASE runtara_obm_secondary OWNER runtara_app;
\c runtara_server
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
CREATE EXTENSION IF NOT EXISTS "vector";
CREATE EXTENSION IF NOT EXISTS "fuzzystrmatch";
ALTER FUNCTION pg_catalog.enum_eq(anyenum, anyenum) LEAKPROOF;
\c runtara
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
ALTER FUNCTION pg_catalog.enum_eq(anyenum, anyenum) LEAKPROOF;
\c runtara_obm_primary
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
CREATE EXTENSION IF NOT EXISTS "vector";
CREATE EXTENSION IF NOT EXISTS "fuzzystrmatch";
ALTER FUNCTION pg_catalog.enum_eq(anyenum, anyenum) LEAKPROOF;
\c runtara_obm_secondary
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
CREATE EXTENSION IF NOT EXISTS "vector";
CREATE EXTENSION IF NOT EXISTS "fuzzystrmatch";
ALTER FUNCTION pg_catalog.enum_eq(anyenum, anyenum) LEAKPROOF;
SQL

read -r SERVER_PORT CORE_PORT ENV_PORT CORE_HTTP_PORT ENV_HTTP_PORT < <(free_ports 5)

# Empty 0600 .env prevents dotenvy from walking up into developer repo .env files.
(umask 077 && : > "${TEST_DATA_DIR}/.env")
mkdir -p "${TEST_DATA_DIR}/data"

SERVER_DB_URL="postgresql://runtara_app:${DB_PASSWORD}@127.0.0.1:${PG_PORT}/runtara_server"
RUNTIME_DB_URL="postgresql://runtara_app:${DB_PASSWORD}@127.0.0.1:${PG_PORT}/runtara"
OBM_PRIMARY_DB_URL="postgresql://runtara_app:${DB_PASSWORD}@127.0.0.1:${PG_PORT}/runtara_obm_primary?sslmode=disable"
OBM_SECONDARY_DB_URL="postgresql://runtara_app:${DB_PASSWORD}@127.0.0.1:${PG_PORT}/runtara_obm_secondary?sslmode=disable"

set_object_model_db() {
    local tenant_id="$1"
    local obm_db_url="$2"
    local skip_migrations="$3"
    (
        cd "${TEST_DATA_DIR}"
        exec env -i \
            PATH="${PATH}" \
            HOME="${HOME}" \
            TENANT_ID="${TENANT}" \
            RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
            RUNTARA_REQUIRE_ROW_SECURITY="true" \
            RUNTARA_CONNECTIONS_ENCRYPTION_KEY="${RUNTARA_CONNECTIONS_ENCRYPTION_KEY}" \
            RUNTARA_MCP_SESSION_STORE="local" \
            RUNTARA_DATABASE_CONNECTION_GUARD="off" \
            RUNTARA_PROXY_ALLOW_HTTP_HOSTS="127.0.0.1" \
            RUNTARA_PROXY_ALLOWED_HOSTS="127.0.0.1" \
            RUNTARA_CONNECTION_ALLOW_HTTP_HOSTS="127.0.0.1" \
            RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8,::1/128" \
            SQLX_OFFLINE="true" \
            SKIP_MIGRATIONS="${skip_migrations}" \
            "${RUNTARA_SERVER_BIN}" object-model set --tenant-id "${tenant_id}" --if-unset
    ) <<<"${obm_db_url}" >>"${TEST_LOG}" 2>&1
}

print_step "Adding tenants ${TENANT} and ${SECOND_TENANT} to the server's..."
for tenant in "${TENANT}" "${SECOND_TENANT}"; do
    (
        cd "${TEST_DATA_DIR}"
        exec env -i PATH="${PATH}" HOME="${HOME}" \
            RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
            "${RUNTARA_SERVER_BIN}" tenants add "${tenant}"
    ) >>"${TEST_LOG}" 2>&1
done

print_step "Provisioning per-tenant object-model databases for ${TENANT} and ${SECOND_TENANT}..."
set_object_model_db "${TENANT}" "${OBM_PRIMARY_DB_URL}" "false"
set_object_model_db "${SECOND_TENANT}" "${OBM_SECONDARY_DB_URL}" "true"

print_step "Starting isolated runtara-server on 127.0.0.1:${SERVER_PORT}..."
(
    cd "${TEST_DATA_DIR}"
    exec env -i \
        PATH="${PATH}" \
        HOME="${HOME}" \
        AUTH_PROVIDER="local" \
        SERVER_HOST="127.0.0.1" \
        SERVER_PORT="${SERVER_PORT}" \
        RUNTARA_CORE_PORT="${CORE_PORT}" \
        RUNTARA_ENVIRONMENT_PORT="${ENV_PORT}" \
        RUNTARA_CORE_HTTP_PORT="${CORE_HTTP_PORT}" \
        RUNTARA_ENV_HTTP_PORT="${ENV_HTTP_PORT}" \
        TENANT_ID="${TENANT}" \
        RUNTARA_SERVER_DATABASE_URL="${SERVER_DB_URL}" \
        RUNTARA_DATABASE_URL="${RUNTIME_DB_URL}" \
        RUNTARA_REQUIRE_ROW_SECURITY="true" \
        VALKEY_HOST="127.0.0.1" \
        VALKEY_PORT="${VALKEY_PORT}" \
        RUNTARA_CONNECTIONS_ENCRYPTION_KEY="${RUNTARA_CONNECTIONS_ENCRYPTION_KEY}" \
        ENABLE_OPENAPI_DOCS="1" \
        CORS_ALLOWED_ORIGINS="http://localhost:3000,http://127.0.0.1:3000,http://localhost:8081,http://127.0.0.1:8081" \
        RUNTARA_AGENT_COMPONENTS_DIR="${COMPONENTS_DIR}" \
        DATA_DIR="${TEST_DATA_DIR}/data" \
        OTEL_SDK_DISABLED="true" \
        SQLX_OFFLINE="true" \
        RUNTARA_DATABASE_CONNECTION_GUARD="off" \
        RUNTARA_PROXY_ALLOW_HTTP_HOSTS="127.0.0.1" \
        RUNTARA_PROXY_ALLOWED_HOSTS="127.0.0.1" \
        RUNTARA_CONNECTION_ALLOW_HTTP_HOSTS="127.0.0.1" \
        RUNTARA_SEAL_PRIVATE_CIDRS="127.0.0.0/8,::1/128" \
        RUNTARA_OAUTH_TENANTLESS_CALLBACK="false" \
        RUNTARA_SDK_BACKEND="http" \
        RUST_LOG="warn,runtara_server=info" \
        "${RUNTARA_SERVER_BIN}"
) >>"${TEST_LOG}" 2>&1 &
SERVER_PID=$!

BASE_URL="http://127.0.0.1:${SERVER_PORT}"
SERVER_READY=false
for _ in $(seq 1 90); do
    if curl -sS -o /dev/null -w "%{http_code}" "${BASE_URL}/health" 2>/dev/null | grep -q "^2"; then
        SERVER_READY=true
        break
    fi
    if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
        print_error "runtara-server exited during startup."
        exit 1
    fi
    sleep 1
done

if [[ "${SERVER_READY}" != "true" ]]; then
    print_error "runtara-server did not become healthy within 90s at ${BASE_URL}/health."
    exit 1
fi

print_step "Bootstrapping API keys for primary (${TENANT}) and secondary (${SECOND_TENANT}) tenants..."
create_api_key() {
    local name="$1"
    local scope="$2"
    curl -fsS -X POST \
        -H "Content-Type: application/json" \
        -d "{\"name\":\"${name}\",\"scope\":\"${scope}\"}" \
        "${BASE_URL}/api/runtime/api-keys"
}

OWNER_KEY_JSON="$(create_api_key "e2e-owner" "full")"
OWNER_TOKEN="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["key"])' <<<"${OWNER_KEY_JSON}")"
OWNER_KEY_ID="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["id"])' <<<"${OWNER_KEY_JSON}")"

RO_KEY_JSON="$(create_api_key "e2e-readonly" "read_only")"
READONLY_KEY="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["key"])' <<<"${RO_KEY_JSON}")"

RW_KEY_JSON="$(create_api_key "e2e-readwrite" "full")"
READWRITE_KEY="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["key"])' <<<"${RW_KEY_JSON}")"

SECOND_TOKEN="rt_${SECOND_TENANT}_$(python3 -c 'import secrets; print(secrets.token_hex(24))')"
SECOND_KEY_HASH="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(sys.argv[1].encode()).hexdigest())' "${SECOND_TOKEN}")"

docker exec -i "${PG_CONTAINER}" psql -U postgres -d runtara_server -v ON_ERROR_STOP=1 >/dev/null <<SQL
CREATE TEMP TABLE k AS SELECT * FROM public.api_keys WHERE id = '${OWNER_KEY_ID}';
UPDATE k
SET id = gen_random_uuid(),
    org_id = '${SECOND_TENANT}',
    name = 'e2e-second-tenant',
    key_hash = '${SECOND_KEY_HASH}',
    jti = gen_random_uuid()::text;
INSERT INTO public.api_keys SELECT * FROM k;
SQL

print_step "Executing ui_contracts test suite..."
export RUNTARA_E2E_BASE_URL="${BASE_URL}"
export RUNTARA_E2E_TENANT="${TENANT}"
export RUNTARA_E2E_OTHER_TENANT="${SECOND_TENANT}"
export RUNTARA_E2E_OWNER_TOKEN="${OWNER_TOKEN}"
export RUNTARA_E2E_ADMIN_TOKEN="${RUNTARA_E2E_ADMIN_TOKEN:-${OWNER_TOKEN}}"
export RUNTARA_E2E_READONLY_KEY="${READONLY_KEY}"
export RUNTARA_E2E_READWRITE_KEY="${READWRITE_KEY}"
export RUNTARA_E2E_OTHER_TENANT_TOKEN="${SECOND_TOKEN}"
export RUNTARA_E2E_PG_HOST="127.0.0.1"
export RUNTARA_E2E_PG_PORT="${PG_PORT}"
export RUNTARA_E2E_VALKEY_HOST="127.0.0.1"
export RUNTARA_E2E_VALKEY_PORT="${VALKEY_PORT}"

PYTHONPATH="${SCRIPT_DIR}" python3 -m ui_contracts.runner ${RUNNER_ARGS[@]+"${RUNNER_ARGS[@]}"}
