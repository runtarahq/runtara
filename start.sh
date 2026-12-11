#!/bin/bash
# Runtara Development Launcher
# Starts runtara-server and its runner, runtara-executor, which runs every
# workflow, compile and validation the server places, each in a process of
# its own (sandboxed on Linux; elsewhere plain processes, for development).

set -e

# Load .env file if it exists
if [ -f .env ]; then
    set -a
    source .env
    set +a
fi

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Default configuration
DATA_DIR="${DATA_DIR:-.data}"
TENANT_ID="${TENANT_ID:-local}"

# Runtara keeps two databases: the server's own, and the durable-runtime one
# shared by core and environment. A tenant's object model database is a
# connection of the tenant's: a sealed `postgres` connection.
SERVER_DATABASE_URL="${RUNTARA_SERVER_DATABASE_URL:-postgres://localhost/runtara_server}"
DATABASE_URL="${RUNTARA_DATABASE_URL:-postgres://localhost/runtara}"

# Valkey backs checkpoint storage; the server refuses to boot without it.
VALKEY_HOST="${VALKEY_HOST:-127.0.0.1}"
VALKEY_PORT="${VALKEY_PORT:-6379}"

# Port configuration
SERVER_PORT="${SERVER_PORT:-7001}"            # API + UI
CORE_PORT="${RUNTARA_CORE_HTTP_PORT:-8003}"   # Core: test-only instance API, served only with RUNTARA_CORE_INSTANCE_API=true
# Passed through unchanged; the server alone parses and validates it.
CORE_INSTANCE_API="${RUNTARA_CORE_INSTANCE_API:-false}"

# The runner: where it listens, and the server's run channel it calls.
EXECUTOR_PORT="${RUNTARA_EXECUTOR_PORT:-7443}"
RUN_CHANNEL_PORT="${RUNTARA_RUN_CHANNEL_PORT:-7444}"
PKI_DIR="${DATA_DIR}/pki"
# The compiler and validator the server places, and the components a
# workflow is composed from (scripts/build-agent-components.sh).
COMPONENTS_DIR="${RUNTARA_AGENT_COMPONENTS_DIR:-$(pwd)/target/agent-components}"
TARGET_DIR="${CARGO_TARGET_DIR:-$(pwd)/target}"

# PID file locations
PID_DIR="${DATA_DIR}/pids"
PID_FILE="${PID_DIR}/runtara.pid"
EXECUTOR_PID_FILE="${PID_DIR}/executor.pid"

# Log file locations
LOG_DIR="${DATA_DIR}/logs"
LOG_FILE="${LOG_DIR}/runtara.log"
EXECUTOR_LOG_FILE="${LOG_DIR}/executor.log"

print_header() {
    echo -e "${BLUE}"
    echo "╔════════════════════════════════════════════════════════════╗"
    echo "║               Runtara Development Launcher                 ║"
    echo "╚════════════════════════════════════════════════════════════╝"
    echo -e "${NC}"
}

print_status() {
    echo -e "${GREEN}[INFO]${NC} $1"
}

print_warning() {
    echo -e "${YELLOW}[WARN]${NC} $1"
}

print_error() {
    echo -e "${RED}[ERROR]${NC} $1"
}

check_dependencies() {
    print_status "Checking dependencies..."

    if ! command -v cargo &> /dev/null; then
        print_error "cargo not found. Please install Rust."
        exit 1
    fi

    if ! command -v psql &> /dev/null; then
        print_warning "psql not found. Database connectivity cannot be verified."
    fi
}

setup_directories() {
    print_status "Setting up directories..."
    mkdir -p "${PID_DIR}"
    mkdir -p "${LOG_DIR}"
}

check_database() {
    print_status "Checking database connections..."
    if ! command -v psql &> /dev/null; then
        return
    fi
    for url in "${SERVER_DATABASE_URL}" "${DATABASE_URL}"; do
        if psql "${url}" -c "SELECT 1" &> /dev/null; then
            print_status "Database connection OK: ${url}"
        else
            print_warning "Cannot connect to database at ${url}"
            print_warning "Make sure PostgreSQL is running and the database exists"
            echo ""
            echo "  To create the databases:"
            echo "    createdb runtara_server && createdb runtara && createdb runtara_objects"
            echo ""
        fi
    done
}

build_services() {
    print_status "Building runtara-server, runtara-executor and runtara-run..."
    cargo build -p runtara-server -p runtara-executor -p runtara-run --release 2>&1 | tail -5
    if [ ! -f "${COMPONENTS_DIR}/runtara-compile-guest.wasm" ]; then
        print_warning "No components at ${COMPONENTS_DIR}: run scripts/build-agent-components.sh"
        print_warning "(or set RUNTARA_AGENT_COMPONENTS_DIR); nothing compiles without them."
    fi
    print_status "Build complete"
}

stop_services() {
    print_status "Stopping existing services..."

    for file in "${PID_FILE}" "${EXECUTOR_PID_FILE}"; do
        if [ -f "${file}" ]; then
            PID=$(cat "${file}")
            if kill -0 "$PID" 2>/dev/null; then
                print_status "Stopping $(basename "${file}" .pid) (PID: $PID)"
                kill "$PID" 2>/dev/null || true
                sleep 1
            fi
            rm -f "${file}"
        fi
    done

    # Also clean up old PID files from previous start.sh version
    rm -f "${PID_DIR}/core.pid" "${PID_DIR}/environment.pid" 2>/dev/null || true
}

# The deployment's CA and the server's and runner's certificates, made once.
ensure_pki() {
    if [ -s "${PKI_DIR}/server/tls.key" ] && [ -s "${PKI_DIR}/executor/tls.key" ]; then
        return
    fi
    print_status "Making the server's and the runner's certificates in ${PKI_DIR}"
    "${TARGET_DIR}/release/runtara-executor" init-pki \
        --server-dir "${PKI_DIR}/server" --executor-dir "${PKI_DIR}/executor" --replace
}

start_executor() {
    print_status "Starting runtara-executor..."
    # Only Linux has the sandbox; elsewhere runs are plain processes.
    local unsandboxed=false
    if [ "$(uname -s)" != "Linux" ]; then
        unsandboxed=true
        print_warning "Not Linux: workflows run in plain processes, without the sandbox"
    fi
    RUNTARA_EXECUTOR_LISTEN="127.0.0.1:${EXECUTOR_PORT}" \
    RUNTARA_EXECUTOR_SERVER_URL="https://127.0.0.1:${RUN_CHANNEL_PORT}" \
    RUNTARA_EXECUTOR_TLS_DIR="${PKI_DIR}/executor" \
    RUNTARA_EXECUTOR_STATE_DIR="${DATA_DIR}/executor" \
    RUNTARA_EXECUTOR_UNSANDBOXED="${unsandboxed}" \
    RUNTARA_EXECUTOR_RUN_BIN="${TARGET_DIR}/release/runtara-run" \
    RUST_LOG="${RUST_LOG:-info}" \
        "${TARGET_DIR}/release/runtara-executor" > "${EXECUTOR_LOG_FILE}" 2>&1 &
    echo $! > "${EXECUTOR_PID_FILE}"
    print_status "  Log file: ${EXECUTOR_LOG_FILE}"
}

start_server() {
    ensure_pki
    print_status "Starting runtara-server..."

    # seal in this process wraps tenants' seal keys with a key of its own.
    # Without one in the environment or .env, keep one under DATA_DIR so
    # restarts can still open what earlier runs sealed.
    # shellcheck source=scripts/seal-wrapping-key.sh
    source "$(dirname "${BASH_SOURCE[0]}")/scripts/seal-wrapping-key.sh"
    ensure_seal_wrapping_key "${DATA_DIR}/seal-wrapping.key"
    print_status "  API + UI port:    ${SERVER_PORT}"
    print_status "  Core instance API: RUNTARA_CORE_INSTANCE_API=${CORE_INSTANCE_API} (test-only; port ${CORE_PORT} when enabled)"

    TENANT_ID="${TENANT_ID}" \
    AUTH_PROVIDER="${AUTH_PROVIDER:-local}" \
    SERVER_PORT="${SERVER_PORT}" \
    RUNTARA_SERVER_DATABASE_URL="${SERVER_DATABASE_URL}" \
    RUNTARA_DATABASE_URL="${DATABASE_URL}" \
    VALKEY_HOST="${VALKEY_HOST}" \
    VALKEY_PORT="${VALKEY_PORT}" \
    RUNTARA_CORE_HTTP_PORT="${CORE_PORT}" \
    RUNTARA_CORE_INSTANCE_API="${CORE_INSTANCE_API}" \
    DATA_DIR="${DATA_DIR}" \
    RUNTARA_AGENT_COMPONENTS_DIR="${COMPONENTS_DIR}" \
    RUNTARA_RUNNER=executor \
    RUNTARA_EXECUTOR_TLS_DIR="${PKI_DIR}/server" \
    RUNTARA_RUN_CHANNEL_LISTEN="127.0.0.1:${RUN_CHANNEL_PORT}" \
    RUNTARA_RUN_CHANNEL_ENDPOINT="https://127.0.0.1:${RUN_CHANNEL_PORT}" \
    RUST_LOG="${RUST_LOG:-runtara_server=info,runtara_environment=info,runtara_core=info}" \
        "${TARGET_DIR}/release/runtara-server" > "${LOG_FILE}" 2>&1 &

    PID=$!
    echo $PID > "${PID_FILE}"
    print_status "Runtara started (PID: $PID)"
    print_status "  Log file: ${LOG_FILE}"

    # Wait a moment for server to initialize
    sleep 2

    if ! kill -0 "$PID" 2>/dev/null; then
        print_error "Runtara failed to start. Check ${LOG_FILE}"
        tail -20 "${LOG_FILE}"
        exit 1
    fi
    start_executor
}

show_status() {
    echo ""
    echo -e "${GREEN}════════════════════════════════════════════════════════════${NC}"
    echo -e "${GREEN}  Runtara started successfully!${NC}"
    echo -e "${GREEN}════════════════════════════════════════════════════════════${NC}"
    echo ""
    echo "  Endpoints:"
    echo "    - API + UI:                     http://127.0.0.1:${SERVER_PORT}"
    echo "    - Core instance API (test-only): 127.0.0.1:${CORE_PORT} when enabled (RUNTARA_CORE_INSTANCE_API=${CORE_INSTANCE_API})"
    echo ""
    echo "  Logs:"
    echo "    tail -f ${LOG_FILE}"
    echo "    tail -f ${EXECUTOR_LOG_FILE}   # the runner"
    echo ""
    echo "  To stop:"
    echo "    ./start.sh stop"
    echo ""
}

show_logs() {
    echo "Showing logs (Ctrl+C to exit)..."
    echo ""
    tail -f "${LOG_FILE}"
}

usage() {
    echo "Usage: $0 [command]"
    echo ""
    echo "Commands:"
    echo "  start     Start runtara server (default)"
    echo "  stop      Stop the server"
    echo "  restart   Restart the server"
    echo "  status    Show server status"
    echo "  logs      Follow log output"
    echo "  build     Build only"
    echo "  help      Show this help message"
    echo ""
    echo "Environment Variables:"
    echo "  TENANT_ID                    Tenant identifier (default: local)"
    echo "  AUTH_PROVIDER                Auth mode (default: local)"
    echo "  SERVER_PORT                  API + UI port (default: 7001)"
    echo "  RUNTARA_SERVER_DATABASE_URL  Server database (default: postgres://localhost/runtara_server)"
    echo "  RUNTARA_DATABASE_URL         Durable-runtime database (default: postgres://localhost/runtara)"
    echo "  VALKEY_HOST / VALKEY_PORT    Valkey for checkpoint storage (default: 127.0.0.1:6379)"
    echo "  DATA_DIR                     Data directory (default: .data)"
    echo "  RUNTARA_AGENT_COMPONENTS_DIR Components (default: target/agent-components)"
    echo "  RUNTARA_EXECUTOR_PORT        The runner's port (default: 7443)"
    echo "  RUNTARA_RUN_CHANNEL_PORT     The server's run channel port (default: 7444)"
    echo "  RUNTARA_SEAL_WRAPPING_KEY    Key that wraps tenants' seal keys, base64 32 bytes"
    echo "                               (default: generated once into DATA_DIR/seal-wrapping.key)"
    echo "  RUNTARA_CORE_INSTANCE_API    Serve Core's test-only HTTP instance API (default: false)"
    echo "  RUNTARA_CORE_HTTP_PORT       Port for that API, when served (default: 8003)"
    echo "  RUST_LOG                     Log level (default: runtara_*=info)"
    echo ""
}

status_command() {
    echo "Service Status:"
    echo ""

    for file in "${PID_FILE}" "${EXECUTOR_PID_FILE}"; do
        name=$(basename "${file}" .pid)
        if [ -f "${file}" ]; then
            PID=$(cat "${file}")
            if kill -0 "$PID" 2>/dev/null; then
                echo -e "  ${name}: ${GREEN}Running${NC} (PID: $PID)"
            else
                echo -e "  ${name}: ${RED}Stopped${NC} (stale PID file)"
            fi
        else
            echo -e "  ${name}: ${YELLOW}Not running${NC}"
        fi
    done
    echo ""
}

# Main script
case "${1:-start}" in
    start)
        print_header
        check_dependencies
        setup_directories
        check_database
        stop_services
        build_services
        start_server
        show_status
        ;;
    stop)
        print_header
        setup_directories
        stop_services
        print_status "Runtara stopped"
        ;;
    restart)
        print_header
        check_dependencies
        setup_directories
        check_database
        stop_services
        build_services
        start_server
        show_status
        ;;
    status)
        print_header
        setup_directories
        status_command
        ;;
    logs)
        setup_directories
        show_logs
        ;;
    build)
        print_header
        check_dependencies
        build_services
        ;;
    help|--help|-h)
        usage
        ;;
    *)
        print_error "Unknown command: $1"
        usage
        exit 1
        ;;
esac
