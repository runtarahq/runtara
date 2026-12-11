#!/usr/bin/env bash
# Runtara Bootstrap Installer
#
# Hosted at install.runtara.com — downloads the real install.sh from the
# matching GitHub release and executes it.
#
# Usage:
#   curl -fsSL https://install.runtara.com | sh
#   curl -fsSL https://install.runtara.com | sh -s -- --version 1.6.10
#   curl -fsSL https://install.runtara.com | sh -s -- --user
#   curl -fsSL https://install.runtara.com | sh -s -- --docker
#   curl -fsSL https://install.runtara.com | sh -s -- --docker-persist

set -eu

GITHUB_REPO="runtarahq/runtara"

# ─── Colour helpers ─────────────────────────────────────────────────────────

if [ -t 1 ]; then
    GREEN='\033[0;32m'; YELLOW='\033[1;33m'; RED='\033[0;31m'
    BOLD='\033[1m'; NC='\033[0m'
else
    GREEN='' YELLOW='' RED='' BOLD='' NC=''
fi

info() { printf "${GREEN}[+]${NC} %s\n" "$*"; }
warn() { printf "${YELLOW}[!]${NC} %s\n" "$*"; }
err()  { printf "${RED}[x]${NC} %s\n" "$*" >&2; }
step() { printf "\n${BOLD}%s${NC}\n" "==> $*"; }

# ─── Parse args ────────────────────────────────────────────────────────────

VERSION=""
DO_DOCKER=0
DOCKER_PERSIST=0
DOCKER_DIR=""
PASSTHROUGH_ARGS=()

while [ $# -gt 0 ]; do
    case "$1" in
        --version)        VERSION="$2"; PASSTHROUGH_ARGS+=("$1" "$2"); shift 2 ;;
        --version=*)      VERSION="${1#*=}"; PASSTHROUGH_ARGS+=("$1"); shift ;;
        --docker)         DO_DOCKER=1; shift ;;
        --docker-persist) DO_DOCKER=1; DOCKER_PERSIST=1; shift ;;
        --docker-dir)     DOCKER_DIR="$2"; shift 2 ;;
        --docker-dir=*)   DOCKER_DIR="${1#*=}"; shift ;;
        *)                PASSTHROUGH_ARGS+=("$1"); shift ;;
    esac
done

# ─── Resolve version ───────────────────────────────────────────────────────

# Map version to git tag: "dev" -> "dev", anything else -> "v1.2.3"
version_to_tag() {
    if [ "$1" = "dev" ]; then echo "dev"; else echo "v$1"; fi
}

if [ -z "$VERSION" ]; then
    info "Resolving latest Runtara version..."
    VERSION="$(curl -fsSL "https://api.github.com/repos/${GITHUB_REPO}/releases/latest" \
        | sed -n 's/.*"tag_name":[[:space:]]*"v\([^"]*\)".*/\1/p')"
    if [ -z "$VERSION" ]; then
        err "Failed to resolve latest version from GitHub."
        exit 1
    fi
    # Inject resolved version so install.sh doesn't re-resolve
    PASSTHROUGH_ARGS+=("--version" "$VERSION")
fi

TAG="$(version_to_tag "$VERSION")"
info "Runtara v${VERSION} (tag: ${TAG})"

# ─── Docker simple mode ───────────────────────────────────────────────────

if [ "$DO_DOCKER" = "1" ]; then
    # Check for docker
    if ! command -v docker > /dev/null 2>&1; then
        err "docker not found. Install Docker first: https://docs.docker.com/get-docker/"
        exit 1
    fi
    if ! docker compose version > /dev/null 2>&1; then
        err "docker compose plugin not found. Install Docker Compose: https://docs.docker.com/compose/install/"
        exit 1
    fi

    dir="${DOCKER_DIR:-${HOME}/.runtara-docker}"
    mkdir -p "$dir"
    info "Docker directory: ${dir}"

    server_port="${SERVER_PORT:-7001}"
    tenant_id="${TENANT_ID:-default}"

    pg_volume="runtara-pgdata:/var/lib/postgresql/data"
    vk_volume="runtara-valkey:/data"
    # The certificates of the server and its runner are always kept.
    volume_block="
volumes:
    executor_pki_server:
    executor_pki_executor:"
    if [ "$DOCKER_PERSIST" = "1" ]; then
        info "Persistent volumes enabled"
        volume_block="${volume_block}
    runtara-pgdata:
    runtara-valkey:"
    else
        info "Ephemeral mode (data lost on 'docker compose down')"
        pg_volume=""
        vk_volume=""
    fi

    # Connection secrets are sealed by seal, in the server's process, whose
    # keys are wrapped by this key. It lives beside the compose file and is
    # reused on every run, so re-running this installer doesn't lock the
    # sealed secrets away.
    if [ ! -s "${dir}/runtara.env" ]; then
        (umask 077 && printf 'RUNTARA_SEAL_WRAPPING_KEY=%s\n' \
            "${RUNTARA_SEAL_WRAPPING_KEY:-$(head -c 32 /dev/urandom | base64)}" \
            > "${dir}/runtara.env")
        info "Wrote the key that wraps seal's keys to ${dir}/runtara.env (back it up)"
    fi

    # init SQL
    cat > "${dir}/init-db.sql" <<'SQLEOF'
-- Raw SQL (sql/execute, MCP execute_sql) runs as the object-model role, so it
-- is a non-superuser that owns only runtara_objects and cannot connect to the
-- server or runtime databases.
CREATE ROLE runtara_objects LOGIN PASSWORD 'runtara_objects'
  NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
CREATE DATABASE runtara_server OWNER runtara;
CREATE DATABASE runtara_objects OWNER runtara_objects;
REVOKE CONNECT, TEMPORARY ON DATABASE runtara_server, runtara FROM PUBLIC;

-- The server and object-model stores use pg_trgm / pgvector / fuzzystrmatch
-- for trigram, vector, and fuzzy-match schemas. The pgvector image ships these
-- extensions but does not install them per-database, and the runtime no longer
-- auto-creates them, so provision them up front on each application database.
\c runtara_server
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
CREATE EXTENSION IF NOT EXISTS "vector";
CREATE EXTENSION IF NOT EXISTS "fuzzystrmatch";

\c runtara_objects
CREATE EXTENSION IF NOT EXISTS "pg_trgm";
CREATE EXTENSION IF NOT EXISTS "vector";
CREATE EXTENSION IF NOT EXISTS "fuzzystrmatch";
ALTER SCHEMA public OWNER TO runtara_objects;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
SQLEOF

    # Dockerfile — uses the released install.sh to install the bundle
    cat > "${dir}/Dockerfile" <<DKEOF
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y curl ca-certificates && rm -rf /var/lib/apt/lists/*

RUN curl -fsSL https://github.com/${GITHUB_REPO}/releases/download/${TAG}/install.sh | \\
    bash -s -- --user --skip-service --version ${VERSION}

ENV PATH="/root/.runtara/toolchain/bin:/root/.runtara/bin:\${PATH}"
ENV LD_LIBRARY_PATH="/root/.runtara/toolchain/lib"

EXPOSE 7001

CMD ["runtara-server"]
DKEOF

    # docker-compose.yml
    cat > "${dir}/docker-compose.yml" <<COMPOSEEOF
# Runtara simple mode — generated by install.runtara.com --docker
# Manage with: docker compose -f ${dir}/docker-compose.yml [up -d|down|logs]

services:
    postgres:
        image: pgvector/pgvector:pg16
        restart: unless-stopped
        environment:
            POSTGRES_USER: runtara
            POSTGRES_PASSWORD: runtara
            POSTGRES_DB: runtara
        healthcheck:
            test: ["CMD-SHELL", "pg_isready -U runtara"]
            interval: 2s
            timeout: 5s
            retries: 10
        volumes:
            - ./init-db.sql:/docker-entrypoint-initdb.d/init-db.sql:ro
$([ -n "$pg_volume" ] && printf '            - %s\n' "$pg_volume" || true)

    valkey:
        image: valkey/valkey:7.2
        restart: unless-stopped
        healthcheck:
            test: ["CMD", "valkey-cli", "ping"]
            interval: 2s
            timeout: 5s
            retries: 10
$([ -n "$vk_volume" ] && printf '        volumes:\n            - %s\n' "$vk_volume")

    # The deployment's certificates for the server and its runner, made once.
    executor-pki:
        build: .
        restart: "no"
        command:
            - sh
            - -c
            - |
                [ -s /pki/server/tls.key ] && [ -s /pki/executor/tls.key ] && exit 0
                runtara-executor init-pki --server-dir /pki/server --executor-dir /pki/executor --replace
        volumes:
            - executor_pki_server:/pki/server
            - executor_pki_executor:/pki/executor

    # The runner: every run, compile and validation the server places, each
    # in a sandboxed process of its own. Workflows never run in the server.
    executor:
        build: .
        restart: unless-stopped
        depends_on:
            executor-pki:
                condition: service_completed_successfully
        command: ["runtara-executor"]
        environment:
            RUNTARA_EXECUTOR_LISTEN: "0.0.0.0:7443"
            RUNTARA_EXECUTOR_SERVER_URL: "https://runtara:7444"
            RUNTARA_EXECUTOR_TLS_DIR: /pki
            RUNTARA_EXECUTOR_STATE_DIR: /tmp/runtara-executor
        volumes:
            - executor_pki_executor:/pki:ro

    runtara:
        build: .
        restart: unless-stopped
        depends_on:
            postgres:
                condition: service_healthy
            valkey:
                condition: service_healthy
            executor-pki:
                condition: service_completed_successfully
        env_file:
            - ./runtara.env
        environment:
            RUNTARA_SERVER_DATABASE_URL: postgres://runtara:runtara@postgres/runtara_server
            RUNTARA_DATABASE_URL: postgres://runtara:runtara@postgres/runtara
            DATA_DIR: /tmp/runtara-data
            VALKEY_HOST: valkey
            VALKEY_PORT: "6379"
            TENANT_ID: "${tenant_id}"
            SERVER_PORT: "7001"
            RUST_LOG: "runtara_server=info,runtara_core=info,runtara_environment=info"
            RUNTARA_RUNNER: executor
            RUNTARA_EXECUTOR_TLS_DIR: /pki
            RUNTARA_RUN_CHANNEL_LISTEN: "0.0.0.0:7444"
            RUNTARA_RUN_CHANNEL_ENDPOINT: "https://runtara:7444"
        ports:
            - "${server_port}:7001"
        volumes:
            - executor_pki_server:/pki:ro
${volume_block}
COMPOSEEOF

    info "Wrote ${dir}/docker-compose.yml"

    step "Starting Runtara stack"
    docker compose -f "${dir}/docker-compose.yml" up -d --wait || {
        err "Failed to start. Check logs with:"
        err "  docker compose -f ${dir}/docker-compose.yml logs"
        exit 1
    }

    echo ""
    printf '%s  Runtara v%s is running!%s\n' "${GREEN}${BOLD}" "$VERSION" "$NC"
    echo ""
    echo "  API:        http://localhost:${server_port}"
    echo "  Compose:    ${dir}/docker-compose.yml"
    echo ""
    echo "  Commands:"
    echo "    docker compose -f ${dir}/docker-compose.yml logs -f    # follow logs"
    echo "    docker compose -f ${dir}/docker-compose.yml down       # stop"
    if [ "$DOCKER_PERSIST" = "1" ]; then
        echo "    docker compose -f ${dir}/docker-compose.yml down -v   # stop & delete data"
    fi
    echo "    docker compose -f ${dir}/docker-compose.yml up -d     # start again"
    echo ""
    echo "  The tenant has no object model database yet. To give it one (the URL is"
    echo "  read from standard input and stored sealed):"
    echo "    docker compose -f ${dir}/docker-compose.yml exec -T runtara \\"
    echo ""
    exit 0
fi

# ─── Download and execute the real installer ────────────────────────────────

INSTALL_URL="https://github.com/${GITHUB_REPO}/releases/download/${TAG}/install.sh"

info "Fetching installer from release ${TAG}..."

INSTALLER="$(curl -fsSL "$INSTALL_URL")" || {
    err "Failed to download install.sh from ${INSTALL_URL}"
    err "Check that release ${TAG} exists: https://github.com/${GITHUB_REPO}/releases/tag/${TAG}"
    exit 1
}

exec sh -c "$INSTALLER" -- "${PASSTHROUGH_ARGS[@]}"
