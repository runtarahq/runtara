#!/usr/bin/env bash
# Runtara Installer
#
# Installs Runtara from a pre-built hermetic bundle.
#
# Usage:
#   # From GitHub releases (latest; Linux x86_64 and aarch64 only):
#   curl -fsSL https://github.com/runtarahq/runtara/releases/latest/download/install.sh | sh
#
#   # From a local bundle tarball (on macOS, one built with scripts/build-bundle.sh):
#   ./scripts/install-bundle.sh --bundle /path/to/runtara-1.6.3-x86_64-linux.tar.gz
#
#   # From a local extracted bundle directory:
#   ./scripts/install-bundle.sh --bundle-dir /path/to/runtara-1.6.3-x86_64-linux
#
#   # User-mode install (no sudo):
#   ./scripts/install-bundle.sh --user --bundle-dir /path/to/bundle
#
#   # Non-interactive:
#   RUNTARA_NONINTERACTIVE=1 RUNTARA_DATABASE_URL=postgres://... ./scripts/install-bundle.sh --bundle-dir ...

set -eu

# ─── Temp directory cleanup ──────────────────────────────────────────────────

_TMP_DIRS=""
_cleanup_tmp_dirs() {
    # shellcheck disable=SC2086  # intentional word splitting: mktemp -d paths are space-free
    [ -n "$_TMP_DIRS" ] && rm -rf $_TMP_DIRS
}
trap _cleanup_tmp_dirs EXIT

# ─── Exit codes ──────────────────────────────────────────────────────────────

EXIT_UNSUPPORTED_OS=10
EXIT_UNSUPPORTED_ARCH=11
EXIT_MISSING_DEPS=12
EXIT_DOWNLOAD=40
EXIT_CHECKSUM=41
EXIT_USER_CREATION=60
EXIT_SERVICE_SETUP=70
EXIT_CONFIG_WRITE=80

# ─── Defaults ────────────────────────────────────────────────────────────────

GITHUB_REPO="runtarahq/runtara"
INSTALL_MODE=""  # "system" or "user", auto-detected if not set
BUNDLE_TARBALL=""
BUNDLE_DIR=""
SKIP_SERVICE=0
DO_UNINSTALL=0
DO_PURGE=0
DO_RUN=0

# ─── Colour helpers ──────────────────────────────────────────────────────────

if [ -t 1 ]; then
    RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
    BLUE='\033[0;34m'; BOLD='\033[1m'; NC='\033[0m'
else
    RED='' GREEN='' YELLOW='' BLUE='' BOLD='' NC=''
fi

info()  { printf "${GREEN}[+]${NC} %s\n" "$*"; }
warn()  { printf "${YELLOW}[!]${NC} %s\n" "$*"; }
err()   { printf "${RED}[x]${NC} %s\n" "$*" >&2; }
step()  { printf "\n${BOLD}${BLUE}==> %s${NC}\n" "$*"; }

die() {
    local code=$1; shift
    err "$@"
    exit "$code"
}

# ─── Parse arguments ────────────────────────────────────────────────────────

while [ $# -gt 0 ]; do
    case "$1" in
        --user)          INSTALL_MODE="user"; shift ;;
        --system)        INSTALL_MODE="system"; shift ;;
        --bundle)        BUNDLE_TARBALL="$2"; shift 2 ;;
        --bundle=*)      BUNDLE_TARBALL="${1#*=}"; shift ;;
        --bundle-dir)    BUNDLE_DIR="$2"; shift 2 ;;
        --bundle-dir=*)  BUNDLE_DIR="${1#*=}"; shift ;;
        --skip-service)  SKIP_SERVICE=1; shift ;;
        --run)           DO_RUN=1; SKIP_SERVICE=1; shift ;;
        --uninstall)     DO_UNINSTALL=1; shift ;;
        --purge)         DO_PURGE=1; shift ;;
        --version)       RUNTARA_VERSION="$2"; shift 2 ;;
        --version=*)     RUNTARA_VERSION="${1#*=}"; shift ;;
        *) echo "Unknown option: $1" >&2; exit 1 ;;
    esac
done

# ─── Detect platform ────────────────────────────────────────────────────────

detect_platform() {
    ARCH="$(uname -m)"
    case "$ARCH" in
        x86_64|amd64)  ARCH="x86_64" ;;
        aarch64|arm64) ARCH="aarch64" ;;
        *) die $EXIT_UNSUPPORTED_ARCH "Unsupported architecture: $ARCH" ;;
    esac

    OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
    case "$OS" in
        linux) ;;
        darwin) die $EXIT_UNSUPPORTED_OS "Runtara runs workflows on a runner, whose sandbox needs Linux. On macOS, run it in Docker: docker compose up (see the README)." ;;
        *) die $EXIT_UNSUPPORTED_OS "Unsupported OS: $OS. Supported: Linux; elsewhere, Docker." ;;
    esac

    info "Detected: ${OS} ${ARCH}"
}

# ─── Resolve install mode and paths ─────────────────────────────────────────

resolve_paths() {
    # Auto-detect mode if not set
    if [ -z "$INSTALL_MODE" ]; then
        if [ "$(id -u)" -eq 0 ]; then
            INSTALL_MODE="system"
        else
            INSTALL_MODE="user"
        fi
    fi

    if [ "$INSTALL_MODE" = "system" ]; then
        RUNTARA_DIR="/opt/runtara"
        CONFIG_DIR="/etc/runtara"
        DATA_DIR="/var/lib/runtara"
        LOG_DIR="/var/log/runtara"
        SYMLINK_DIR="/usr/local/bin"
        SERVICE_USER="runtara"
        SERVICE_GROUP="runtara"
    else
        RUNTARA_DIR="${HOME}/.runtara"
        CONFIG_DIR="${HOME}/.config/runtara"
        DATA_DIR="${HOME}/.local/share/runtara"
        LOG_DIR=""
        SYMLINK_DIR=""
        SERVICE_USER=""
        SERVICE_GROUP=""
    fi


    info "Install mode: ${INSTALL_MODE}"
    info "Bundle dir:   ${RUNTARA_DIR}"
    info "Config dir:   ${CONFIG_DIR}"
    info "Data dir:     ${DATA_DIR}"
}

# ─── Uninstall ───────────────────────────────────────────────────────────────

do_uninstall() {
    step "Uninstalling Runtara"

    # Stop the services
    local unit
    for unit in runtara-server runtara-executor; do
        if [ "$INSTALL_MODE" = "system" ]; then
            systemctl stop "$unit" 2>/dev/null || true
            systemctl disable "$unit" 2>/dev/null || true
            rm -f "/etc/systemd/system/${unit}.service"
        else
            systemctl --user stop "$unit" 2>/dev/null || true
            systemctl --user disable "$unit" 2>/dev/null || true
            rm -f "${HOME}/.config/systemd/user/${unit}.service"
        fi
    done
    if [ "$INSTALL_MODE" = "system" ]; then
        systemctl daemon-reload 2>/dev/null || true
    else
        systemctl --user daemon-reload 2>/dev/null || true
    fi

    # Remove bundle
    if [ -d "$RUNTARA_DIR" ]; then
        rm -rf "$RUNTARA_DIR"
        info "Removed ${RUNTARA_DIR}"
    fi

    # Remove symlinks
    if [ -n "$SYMLINK_DIR" ]; then
        rm -f "${SYMLINK_DIR}/runtara-server"
    fi

    # Purge config + data
    if [ "$DO_PURGE" = "1" ]; then
        if [ -d "$CONFIG_DIR" ]; then
            rm -rf "$CONFIG_DIR"
            info "Purged ${CONFIG_DIR}"
        fi
        if [ -d "$DATA_DIR" ]; then
            rm -rf "$DATA_DIR"
            info "Purged ${DATA_DIR}"
        fi
    else
        info "Config (${CONFIG_DIR}) and data (${DATA_DIR}) preserved. Use --purge to remove."
    fi

    info "Runtara uninstalled."
    exit 0
}

# ─── Download or locate the bundle ──────────────────────────────────────────

resolve_bundle() {
    # If --bundle-dir was given, use it directly
    if [ -n "$BUNDLE_DIR" ]; then
        if [ ! -d "$BUNDLE_DIR" ]; then
            die $EXIT_DOWNLOAD "Bundle directory not found: ${BUNDLE_DIR}"
        fi
        info "Using local bundle: ${BUNDLE_DIR}"
        return
    fi

    # If --bundle tarball was given, extract it
    if [ -n "$BUNDLE_TARBALL" ]; then
        if [ ! -f "$BUNDLE_TARBALL" ]; then
            die $EXIT_DOWNLOAD "Bundle tarball not found: ${BUNDLE_TARBALL}"
        fi
        step "Extracting bundle tarball"
        local tmp_extract
        tmp_extract="$(mktemp -d)"
        _TMP_DIRS="$_TMP_DIRS $tmp_extract"
        tar xzf "$BUNDLE_TARBALL" -C "$tmp_extract"
        # The tarball contains a single directory
        BUNDLE_DIR="$(find "$tmp_extract" -mindepth 1 -maxdepth 1 -type d | head -1)"
        if [ -z "$BUNDLE_DIR" ] || [ ! -f "$BUNDLE_DIR/VERSION" ]; then
            die $EXIT_DOWNLOAD "Invalid bundle tarball: no VERSION file found inside"
        fi
        info "Extracted to: ${BUNDLE_DIR}"
        return
    fi

    # Otherwise, download from GitHub. Releases publish Linux bundles only
    # (x86_64 and aarch64; the dev snapshot x86_64 alone).
    if [ "${RUNTARA_VERSION:-}" = "dev" ] && [ "$ARCH" != "x86_64" ]; then
        die $EXIT_UNSUPPORTED_ARCH "The dev snapshot is built for Linux x86_64 only. Install a tagged release on ${ARCH}."
    fi

    step "Resolving latest Runtara version"
    if [ -z "${RUNTARA_VERSION:-}" ]; then
        RUNTARA_VERSION="$(curl -fsSL "https://api.github.com/repos/${GITHUB_REPO}/releases/latest" \
            | sed -n 's/.*"tag_name":[[:space:]]*"v\([^"]*\)".*/\1/p')"
        if [ -z "$RUNTARA_VERSION" ]; then
            die $EXIT_DOWNLOAD "Failed to resolve latest version from GitHub."
        fi
    fi
    info "Target version: ${RUNTARA_VERSION}"

    # Check if already installed at this version
    if [ -f "${RUNTARA_DIR}/VERSION" ]; then
        local installed
        installed="$(cat "${RUNTARA_DIR}/VERSION")"
        if [ "$installed" = "$RUNTARA_VERSION" ]; then
            info "Runtara v${RUNTARA_VERSION} is already installed. Nothing to do."
            exit 0
        fi
        info "Upgrading from v${installed} to v${RUNTARA_VERSION}"
    fi

    local tag
    if [ "$RUNTARA_VERSION" = "dev" ]; then tag="dev"; else tag="v${RUNTARA_VERSION}"; fi

    local tarball="runtara-${RUNTARA_VERSION}-${ARCH}-${OS}.tar.gz"
    local base_url="https://github.com/${GITHUB_REPO}/releases/download/${tag}"

    step "Downloading ${tarball}"
    local tmp_dl
    tmp_dl="$(mktemp -d)"
    _TMP_DIRS="$_TMP_DIRS $tmp_dl"
    curl -fSL -o "${tmp_dl}/${tarball}" "${base_url}/${tarball}" \
        || die $EXIT_DOWNLOAD "Failed to download ${tarball}. Check https://github.com/${GITHUB_REPO}/releases/tag/${tag}"

    # Verify checksum
    info "Verifying checksum"
    if curl -fSL -o "${tmp_dl}/${tarball}.sha256" "${base_url}/${tarball}.sha256" 2>/dev/null; then
        local sha_cmd="sha256sum"
        if ! command -v sha256sum > /dev/null 2>&1; then
            sha_cmd="shasum -a 256"
        fi
        (cd "$tmp_dl" && $sha_cmd -c "${tarball}.sha256") \
            || die $EXIT_CHECKSUM "Checksum verification failed."
    else
        warn "No checksum file found, skipping verification"
    fi

    # Extract
    step "Extracting"
    tar xzf "${tmp_dl}/${tarball}" -C "$tmp_dl"
    BUNDLE_DIR="$(find "$tmp_dl" -mindepth 1 -maxdepth 1 -type d | head -1)"
    if [ -z "$BUNDLE_DIR" ] || [ ! -f "$BUNDLE_DIR/VERSION" ]; then
        die $EXIT_DOWNLOAD "Invalid bundle: no VERSION file found"
    fi
    info "Extracted to: ${BUNDLE_DIR}"
}

# ─── Install the bundle ─────────────────────────────────────────────────────

install_bundle() {
    step "Installing bundle"

    local new_dir="${RUNTARA_DIR}.new"
    rm -rf "$new_dir"
    cp -R "$BUNDLE_DIR" "$new_dir"

    # Atomic swap
    if [ -d "$RUNTARA_DIR" ]; then
        info "Stopping service for upgrade"
        stop_service 2>/dev/null || true
        mv "$RUNTARA_DIR" "${RUNTARA_DIR}.old"
    fi

    mv "$new_dir" "$RUNTARA_DIR"
    info "Installed to ${RUNTARA_DIR}"

    # Symlinks
    if [ -n "$SYMLINK_DIR" ]; then
        ln -sf "${RUNTARA_DIR}/bin/runtara-server" "${SYMLINK_DIR}/runtara-server"
        info "Symlinked runtara-server → ${SYMLINK_DIR}/runtara-server"
    fi

    # Create data/log/config directories
    mkdir -p "$CONFIG_DIR" "$DATA_DIR"
    if [ -n "$LOG_DIR" ]; then
        mkdir -p "$LOG_DIR"
    fi

    # Ownership (system mode)
    if [ "$INSTALL_MODE" = "system" ] && [ -n "$SERVICE_USER" ]; then
        create_service_user
        chown -R "${SERVICE_USER}:${SERVICE_GROUP}" "$DATA_DIR"
        if [ -n "$LOG_DIR" ]; then
            chown -R "${SERVICE_USER}:${SERVICE_GROUP}" "$LOG_DIR"
        fi
    fi

    # Clean up old bundle on success
    rm -rf "${RUNTARA_DIR}.old" 2>/dev/null || true

    info "Bundle installed"
}

# ─── Service user (system mode) ─────────────────────────────────────────────

create_service_user() {
    if [ "$OS" = "linux" ]; then
        if ! getent group "$SERVICE_GROUP" > /dev/null 2>&1; then
            groupadd --system "$SERVICE_GROUP"
        fi
        if ! getent passwd "$SERVICE_USER" > /dev/null 2>&1; then
            useradd --system --gid "$SERVICE_GROUP" --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
            info "Created system user '${SERVICE_USER}'"
        fi
    fi
}

# ─── Configuration ───────────────────────────────────────────────────────────

write_config() {
    local conf_file="${CONFIG_DIR}/runtara-server.conf"

    if [ -f "$conf_file" ]; then
        info "Keeping existing config: ${conf_file}"
        if ! grep -q '^RUNTARA_SEAL_WRAPPING_KEY=.' "$conf_file"; then
            warn "${conf_file} sets no RUNTARA_SEAL_WRAPPING_KEY."
            warn "With seal in the server's process, runtara-server refuses to start without the key that wraps seal's keys."
            warn "Unless you supply it another way (or run seal as a process of its own), add one:"
            warn "  echo \"RUNTARA_SEAL_WRAPPING_KEY=\$(openssl rand -base64 32)\" >> ${conf_file}"
            warn "Connections stored before seal-only cannot be opened: enter their credentials again."
        fi
        return
    fi

    step "Writing configuration"
    info "Config file: ${conf_file}"

    # Use the same prompt-or-env logic from the old installer
    # but simplified: if RUNTARA_NONINTERACTIVE=1, use defaults/env vars

    local db_url="${RUNTARA_DATABASE_URL:-postgres://runtara:password@localhost/runtara}"
    # Server tables (workflows, connections, API keys) live in their own
    # database, distinct from the environment database.
    local server_db_url="${RUNTARA_SERVER_DATABASE_URL:-postgres://runtara:password@localhost/runtara_server}"
    local valkey_host="${VALKEY_HOST:-127.0.0.1}"
    local valkey_port="${VALKEY_PORT:-6379}"
    local valkey_pass="${VALKEY_PASSWORD:-}"
    local jwks_uri="${OAUTH2_JWKS_URI:-}"
    # Connection secrets are sealed by seal, in the server's process: a
    # fresh install gets its own key to wrap seal's keys with.
    local wrapping_key="${RUNTARA_SEAL_WRAPPING_KEY:-}"
    if [ -z "$wrapping_key" ]; then
        if command -v openssl >/dev/null 2>&1; then
            wrapping_key="$(openssl rand -base64 32)"
        else
            wrapping_key="$(head -c 32 /dev/urandom | base64)"
        fi
    fi
    local issuer="${OAUTH2_ISSUER:-}"
    local audience="${OAUTH2_AUDIENCE:-}"
    local tenant_id="${TENANT_ID:-}"
    local server_port="${SERVER_PORT:-7001}"
    local mcp_allowed_hosts="${RUNTARA_MCP_ALLOWED_HOSTS:-}"
    local mcp_session_store="${RUNTARA_MCP_SESSION_STORE:-valkey}"
    local mcp_session_ttl_seconds="${RUNTARA_MCP_SESSION_TTL_SECONDS:-86400}"
    local auth_provider="${AUTH_PROVIDER:-oidc}"

    # Non-OIDC providers disable in-process auth and MUST bind loopback; the server
    # refuses to start otherwise. Default the host accordingly and skip OAUTH2_* vars.
    local server_host auth_lines
    case "$auth_provider" in
        oidc)
            server_host="${SERVER_HOST:-0.0.0.0}"
            auth_lines=$(cat <<AUTHEOF
AUTH_PROVIDER=oidc
$([ -n "$jwks_uri" ] && echo "OAUTH2_JWKS_URI=${jwks_uri}" || echo "# OAUTH2_JWKS_URI=")
$([ -n "$issuer" ] && echo "OAUTH2_ISSUER=${issuer}" || echo "# OAUTH2_ISSUER=")
$([ -n "$audience" ] && echo "OAUTH2_AUDIENCE=${audience}" || echo "# OAUTH2_AUDIENCE=")
# Optional: read proxy-signed JWTs from a custom header (e.g. GCP IAP / Cloudflare Access).
# OAUTH2_TOKEN_HEADER=x-goog-iap-jwt-assertion
# OAUTH2_TRUST_JWT_EMAIL=true
AUTHEOF
)
            ;;
        local)
            server_host="${SERVER_HOST:-127.0.0.1}"
            auth_lines=$(cat <<AUTHEOF
AUTH_PROVIDER=local
# No OAUTH2_* settings needed in local mode. The server refuses to start unless
# SERVER_HOST is a loopback address (127.0.0.1, ::1, or localhost).
AUTHEOF
)
            ;;
        trust_proxy|trust-proxy)
            auth_provider="trust_proxy"
            server_host="${SERVER_HOST:-127.0.0.1}"
            auth_lines=$(cat <<AUTHEOF
AUTH_PROVIDER=trust_proxy
# Configure a reverse proxy (nginx / Caddy) to terminate auth and forward the
# end-user identity. See docs/deployment/auth-modes.md for the mode reference.
# TRUST_PROXY_USER_HEADER defaults to x-forwarded-user.
# TRUST_PROXY_USER_HEADER=x-forwarded-user
AUTHEOF
)
            ;;
        *)
            die 1 "Unknown AUTH_PROVIDER value: '${auth_provider}'. Must be one of: oidc, local, trust_proxy"
            ;;
    esac

    cat > "$conf_file" <<CONFEOF
# Runtara Server Configuration
# Generated by install-bundle.sh on $(date -u +"%Y-%m-%dT%H:%M:%SZ")

TENANT_ID=${tenant_id}
SERVER_HOST=${server_host}
SERVER_PORT=${server_port}
$([ -n "$mcp_allowed_hosts" ] && echo "RUNTARA_MCP_ALLOWED_HOSTS=${mcp_allowed_hosts}" || echo "# RUNTARA_MCP_ALLOWED_HOSTS=runtara.example.com,runtara.example.com:7001")
RUNTARA_MCP_SESSION_STORE=${mcp_session_store}
RUNTARA_MCP_SESSION_TTL_SECONDS=${mcp_session_ttl_seconds}

RUNTARA_SERVER_DATABASE_URL=${server_db_url}
RUNTARA_DATABASE_URL=${db_url}

# A tenant's object model database is not configured here: enter it once with
# (the URL is read from standard input and stored sealed).

VALKEY_HOST=${valkey_host}
VALKEY_PORT=${valkey_port}
$([ -n "$valkey_pass" ] && echo "VALKEY_PASSWORD=${valkey_pass}" || echo "# VALKEY_PASSWORD=")

# Wraps the keys seal seals connection secrets to. Back it up: secrets sealed
# under a lost key cannot be recovered. See docs/seal.md.
RUNTARA_SEAL_WRAPPING_KEY=${wrapping_key}

${auth_lines}

# Pre-built agent components plus direct workflow stdlib/runtime components
# staged into the bundle by scripts/build-bundle.sh. The server loads each
# agent pair into the runtime AgentCatalog at boot, and direct workflow
# composition uses the shared workflow components from the same directory.
RUNTARA_AGENT_COMPONENTS_DIR=${RUNTARA_DIR}/agents
DATA_DIR=${DATA_DIR}
RUST_LOG=runtara_server=info,runtara_core=info,runtara_environment=info
CONFEOF

    chmod 640 "$conf_file"
    info "Wrote ${conf_file}"
    info "It holds the key that wraps seal's keys: back it up."
    if [ "$auth_provider" != "oidc" ]; then
        info "AUTH_PROVIDER=${auth_provider}: see docs/deployment/auth-modes.md"
    fi
}

# ─── The runner ──────────────────────────────────────────────────────────────
#
# runtara-server runs no workflow itself: runtara-executor, beside it, runs
# every run, compile and validation the server places with it, each in a
# sandboxed process of its own. They authenticate each other with
# certificates of a CA made here once; the CA's key is kept nowhere.

write_runner_config() {
    local server_conf="${CONFIG_DIR}/runtara-server.conf"
    local executor_conf="${CONFIG_DIR}/runtara-executor.conf"
    local pki="${CONFIG_DIR}/pki"

    if [ ! -s "${pki}/server/tls.key" ] || [ ! -s "${pki}/executor/tls.key" ]; then
        step "Making the server's and the runner's certificates"
        "${RUNTARA_DIR}/bin/runtara-executor" init-pki \
            --server-dir "${pki}/server" --executor-dir "${pki}/executor" --replace \
            || die 1 "runtara-executor could not make the certificates"
        if [ "$INSTALL_MODE" = "system" ] && [ -n "$SERVICE_USER" ]; then
            chown -R "${SERVICE_USER}:${SERVICE_GROUP}" "$pki"
        fi
        chmod 700 "${pki}/server" "${pki}/executor"
    fi

    # An existing server config (an upgrade) is given the runner's settings
    # once; nothing else in it changes.
    if ! grep -q '^RUNTARA_EXECUTOR_TLS_DIR=' "$server_conf"; then
        cat >> "$server_conf" <<CONFEOF

# Workflows run on the runner beside this server (runtara-executor.service).
RUNTARA_EXECUTOR_TLS_DIR=${pki}/server
RUNTARA_RUN_CHANNEL_LISTEN=127.0.0.1:7444
RUNTARA_RUN_CHANNEL_ENDPOINT=https://127.0.0.1:7444
CONFEOF
        info "Gave ${server_conf} the runner's settings"
    fi

    if [ ! -f "$executor_conf" ]; then
        cat > "$executor_conf" <<CONFEOF
# runtara-executor: the runner of the server beside it.
RUNTARA_EXECUTOR_LISTEN=127.0.0.1:7443
RUNTARA_EXECUTOR_SERVER_URL=https://127.0.0.1:7444
RUNTARA_EXECUTOR_TLS_DIR=${pki}/executor
RUNTARA_EXECUTOR_STATE_DIR=${DATA_DIR}/executor
RUNTARA_EXECUTOR_MAX_RUNS=16
RUST_LOG=info
CONFEOF
        chmod 640 "$executor_conf"
        info "Wrote ${executor_conf}"
    fi
}

# ─── Service management ─────────────────────────────────────────────────────

stop_service() {
    local unit
    for unit in runtara-server runtara-executor; do
        if [ "$INSTALL_MODE" = "system" ]; then
            systemctl stop "$unit" 2>/dev/null || true
        else
            systemctl --user stop "$unit" 2>/dev/null || true
        fi
    done
}

install_service() {
    if [ "$SKIP_SERVICE" = "1" ]; then
        info "Skipping service install (--skip-service)"
        return
    fi

    step "Installing service"

    # PATH for the service: bundled bin first, then system paths
    local svc_path="${RUNTARA_DIR}/bin:/usr/local/bin:/usr/bin:/bin"

    install_systemd_service "$svc_path" runtara-server "Runtara Server"
    install_systemd_service "$svc_path" runtara-executor "Runtara runner (runtara-executor)"
}

install_systemd_service() {
    local svc_path="$1" unit="$2" description="$3"
    local unit_dir unit_file sctl_args

    if [ "$INSTALL_MODE" = "system" ]; then
        unit_dir="/etc/systemd/system"
        sctl_args=""
    else
        unit_dir="${HOME}/.config/systemd/user"
        mkdir -p "$unit_dir"
        sctl_args="--user"
    fi

    unit_file="${unit_dir}/${unit}.service"

    local user_lines=""
    if [ "$INSTALL_MODE" = "system" ] && [ -n "$SERVICE_USER" ]; then
        user_lines="User=${SERVICE_USER}
Group=${SERVICE_GROUP}"
    fi

    cat > "$unit_file" <<SVCEOF
[Unit]
Description=${description}
After=network-online.target
Wants=network-online.target
Documentation=https://runtara.com/docs

[Service]
Type=simple
${user_lines}
EnvironmentFile=${CONFIG_DIR}/${unit}.conf
Environment="PATH=${svc_path}"
ExecStart=${RUNTARA_DIR}/bin/${unit}
Restart=on-failure
RestartSec=5
NoNewPrivileges=yes

[Install]
WantedBy=multi-user.target
SVCEOF

    chmod 644 "$unit_file"

    # shellcheck disable=SC2086
    systemctl $sctl_args daemon-reload
    # shellcheck disable=SC2086
    systemctl $sctl_args enable "$unit"

    info "Systemd unit installed: ${unit_file}"
}

start_service() {
    if [ "$SKIP_SERVICE" = "1" ]; then
        return
    fi

    step "Starting runtara-executor and runtara-server"
    local unit
    for unit in runtara-executor runtara-server; do
        if [ "$INSTALL_MODE" = "system" ]; then
            systemctl start "$unit"
        else
            systemctl --user start "$unit"
        fi
    done

    info "Services started"
}

# ─── Summary ─────────────────────────────────────────────────────────────────

print_summary() {
    local version
    version="$(cat "${RUNTARA_DIR}/VERSION")"

    echo ""
    printf '%s  Runtara v%s installed successfully!%s\n' "${GREEN}${BOLD}" "$version" "$NC"
    echo ""
    echo "  Binary:        ${RUNTARA_DIR}/bin/runtara-server"
    echo "  Agents:        ${RUNTARA_DIR}/agents/"
    echo "  Runner:        ${RUNTARA_DIR}/bin/runtara-executor"
    echo "  Config:        ${CONFIG_DIR}/runtara-server.conf, ${CONFIG_DIR}/runtara-executor.conf"
    echo "  Data:          ${DATA_DIR}/"
    echo ""

    if [ "$INSTALL_MODE" = "system" ]; then
        echo "  Manage services:"
        echo "    systemctl status  runtara-server runtara-executor"
        echo "    systemctl restart runtara-server runtara-executor"
        echo "    journalctl -fu runtara-server -u runtara-executor"
    else
        echo "  Manage services:"
        echo "    systemctl --user status  runtara-server runtara-executor"
        echo "    systemctl --user restart runtara-server runtara-executor"
        echo "    journalctl --user -fu runtara-server -u runtara-executor"
    fi
    echo ""
}

# ─── Main ────────────────────────────────────────────────────────────────────

main() {
    printf '\n%s  Runtara Installer%s\n' "${BOLD}" "$NC"
    echo "  https://runtara.com"
    echo ""

    detect_platform
    resolve_paths

    if [ "$DO_UNINSTALL" = "1" ]; then
        do_uninstall
    fi

    resolve_bundle
    install_bundle
    write_config
    write_runner_config
    install_service
    start_service
    print_summary

    if [ "$DO_RUN" = "1" ]; then
        step "Running runtara-executor and runtara-server in the foreground"
        (set -a; . "${CONFIG_DIR}/runtara-executor.conf"; set +a
         exec "$RUNTARA_DIR/bin/runtara-executor") &
        local executor=$!
        (set -a; . "${CONFIG_DIR}/runtara-server.conf"; set +a
         exec "$RUNTARA_DIR/bin/runtara-server") || true
        kill "$executor" 2>/dev/null || true
    fi
}

main "$@"
