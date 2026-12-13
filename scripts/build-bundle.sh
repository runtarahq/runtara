#!/usr/bin/env bash
# Build a hermetic Runtara bundle for the current host platform.
#
# The bundle contains:
#   - runtara-server binary
#   - runtara-executor and runtara-run binaries (workflows on an executor,
#     docs/executor.md)
#   - 25 pre-built agent components (.wasm + .meta.json each) plus the 2 shared
#     workflow stdlib/runtime components used by direct composition
#   - License files
#   - VERSION and MANIFEST.json
#
# Beside it, runtara-run on its own (runtara-run-<version>-<os>-<arch>.tar.gz:
# the binary, its license and VERSION), for runners built elsewhere that start
# it per run (docs/runner-split.md, R51). Its name puts the OS first so that no
# lookup of the bundle (`runtara-*-<arch>-<os>.tar.gz`) can match it.
#
# Workflow compilation is fully in-process (the direct WASM emitter byte-emits
# the workflow-logic module and composes the final workflow.wasm via wac-graph),
# so the bundle ships NO Rust toolchain, wac CLI, or source
# mirror — only the prebuilt components the server reads at runtime.
#
# Usage:
#   ./scripts/build-bundle.sh                   # build for the current host
#   ./scripts/build-bundle.sh --skip-build      # assemble from existing target/release
#   ./scripts/build-bundle.sh --skip-components # wasm32-wasip2 components built elsewhere
#   ./scripts/build-bundle.sh --output-dir /tmp # write bundle to custom dir
#
# Prerequisites (BUILD-time only — used to build the agent/shared components):
#   - Python 3.9+ for staging the declared component set
#   - rustup with the version from rust-toolchain.toml installed
#   - wasm32-wasip1 + wasm32-wasip2 targets installed (rust-toolchain.toml handles this)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(dirname "$SCRIPT_DIR")"

cd "$ROOT_DIR"

# ─── Defaults ────────────────────────────────────────────────────────────────

SKIP_BUILD=0
# Granular skip, so CI can build the (architecture-independent) WASM components
# in a job that runs alongside the server build instead of after it. It still
# runs the same existence check --skip-build does, so a missing input fails
# loudly here rather than producing a bundle with a hole in it.
SKIP_COMPONENTS=0
OUTPUT_DIR="${ROOT_DIR}/target/bundle"
DOWNLOAD_CACHE="${HOME}/.cache/runtara-bundle-build"

# ─── Parse arguments ─────────────────────────────────────────────────────────

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-build)      SKIP_BUILD=1; shift ;;
        --skip-components) SKIP_COMPONENTS=1; shift ;;
        --output-dir)      OUTPUT_DIR="$2"; shift 2 ;;
        --output-dir=*)    OUTPUT_DIR="${1#*=}"; shift ;;
        --version)         RUNTARA_VERSION_OVERRIDE="$2"; shift 2 ;;
        --version=*)       RUNTARA_VERSION_OVERRIDE="${1#*=}"; shift ;;
        *)                 echo "Unknown option: $1" >&2; exit 1 ;;
    esac
done

# ─── Colour helpers ──────────────────────────────────────────────────────────

if [ -t 1 ]; then
    GREEN='\033[0;32m'; YELLOW='\033[1;33m'; BLUE='\033[0;34m'; BOLD='\033[1m'; NC='\033[0m'
else
    GREEN='' YELLOW='' BLUE='' BOLD='' NC=''
fi

info()  { printf "${GREEN}[+]${NC} %s\n" "$*"; }
warn()  { printf "${YELLOW}[!]${NC} %s\n" "$*"; }
step()  { printf "\n${BOLD}${BLUE}==> %s${NC}\n" "$*"; }

# ─── Detect platform ────────────────────────────────────────────────────────

detect_platform() {
    OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
    ARCH="$(uname -m)"

    case "$ARCH" in
        x86_64|amd64)  ARCH="x86_64" ;;
        aarch64|arm64) ARCH="aarch64" ;;
        *) echo "Unsupported arch: $ARCH" >&2; exit 1 ;;
    esac

    case "$OS" in
        linux)  HOST_TARGET="${ARCH}-unknown-linux-gnu" ;;
        darwin) HOST_TARGET="${ARCH}-apple-darwin" ;;
        *) echo "Unsupported OS: $OS" >&2; exit 1 ;;
    esac

    info "Platform: ${OS} ${ARCH} (${HOST_TARGET})"
}

# ─── Resolve versions ───────────────────────────────────────────────────────

resolve_versions() {
    # Runtara version: override or from workspace Cargo.toml
    RUNTARA_VERSION="${RUNTARA_VERSION_OVERRIDE:-$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')}"
    RUNTARA_COMMIT="${BUILD_COMMIT:-$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)}"
    RUNTARA_BUILD_NUMBER="${BUILD_NUMBER:-${GITHUB_RUN_NUMBER:-}}"

    if [ "$RUNTARA_VERSION" = "dev" ]; then
        _CARGO_WS_VERSION="$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')"
        # build-COMMIT: a build from main, named by its commit (12 characters),
        # as every runtara repository names its builds. A release is such a
        # build promoted unchanged; the version it reports is given when it
        # starts (RUNTARA_VERSION, src/release_version.rs).
        RUNTARA_STAMP_VERSION="build-${RUNTARA_COMMIT:0:12}"
    else
        RUNTARA_STAMP_VERSION="$RUNTARA_VERSION"
    fi

    # Rust version from the active toolchain (pinned by rust-toolchain.toml)
    RUSTC_VERSION="$(rustc --version | cut -d' ' -f2)"

    # Respect CARGO_TARGET_DIR if set
    TARGET_DIR="${CARGO_TARGET_DIR:-target}"

    info "Runtara version: ${RUNTARA_VERSION} (artifact channel)"
    info "Stamped version: ${RUNTARA_STAMP_VERSION} (reported by the binary)"
    info "Runtara commit:  ${RUNTARA_COMMIT}"
    info "Rustc version:   ${RUSTC_VERSION}"
    info "Target dir:      ${TARGET_DIR}"
}

# ─── Build runtara-server ────────────────────────────────────────────────────

# What the bundle's bin/ holds.
BUNDLE_BINARIES=(runtara-server runtara-executor runtara-run)

build_server() {
    if [ "$SKIP_BUILD" = "1" ]; then
        local binary
        for binary in "${BUNDLE_BINARIES[@]}"; do
            if [ ! -f "${TARGET_DIR}/release/${binary}" ]; then
                echo "Error: --skip-build but target/release/${binary} not found" >&2
                exit 1
            fi
        done
        info "Skipping build (--skip-build), using existing target/release binaries"
        return
    fi

    # The server, and the executor with the per-run process it starts
    # (docs/executor.md): one bundle serves either role.
    step "Building runtara-server, runtara-executor and runtara-run (release)"
    BUILD_VERSION="$RUNTARA_STAMP_VERSION" BUILD_COMMIT="$RUNTARA_COMMIT" BUILD_NUMBER="$RUNTARA_BUILD_NUMBER" \
        cargo build --release -p runtara-server -p runtara-executor -p runtara-run
}

# ─── Build agent components ─────────────────────────────────────────────────
#
# Produces target/wasm32-wasip2/release/runtara_agent_<x>.wasm plus the
# sibling .meta.json for each agent crate. Components build with plain
# `cargo build --target wasm32-wasip2` (bindings via each crate's
# wit_bindgen::generate! macro) — no cargo-component needed.

build_agent_components() {
    if [ "$SKIP_BUILD" = "1" ] || [ "$SKIP_COMPONENTS" = "1" ]; then
        if ! find "${TARGET_DIR}/wasm32-wasip2/release" -maxdepth 1 \
                -name 'runtara_agent_*.wasm' 2>/dev/null | grep -q .; then
            echo "Error: --skip-build but no built agent components found at \
${TARGET_DIR}/wasm32-wasip2/release/runtara_agent_*.wasm" >&2
            exit 1
        fi
        # The shared component every workflow artifact composes: the
        # `runtara:api` component (the workflow-api-run one was folded into it).
        if [ ! -f "${TARGET_DIR}/wasm32-wasip2/release/runtara_api_component.wasm" ]; then
            echo "Error: --skip-build but no built workflow API component at \
${TARGET_DIR}/wasm32-wasip2/release/runtara_api_component.wasm" >&2
            exit 1
        fi
        info "Skipping agent component build, using existing components"
        return
    fi

    step "Building agent and direct workflow WASM components"
    "$SCRIPT_DIR/build-agent-components.sh"
}

# ─── Assemble bundle ────────────────────────────────────────────────────────

assemble_bundle() {
    step "Assembling bundle"

    local bundle="${OUTPUT_DIR}/runtara-${RUNTARA_VERSION}-${ARCH}-${OS}"
    rm -rf "$bundle"
    mkdir -p "$bundle"/{bin,agents,licenses}

    # ── Binaries ──
    local binary
    for binary in "${BUNDLE_BINARIES[@]}"; do
        info "Copying ${binary} binary"
        cp "${TARGET_DIR}/release/${binary}" "$bundle/bin/"
        strip "$bundle/bin/${binary}" 2>/dev/null || warn "strip failed (non-critical)"
    done

    # ── Agent components ──
    # Stage the declared component set, excluding stale artifacts from removed agents.
    info "Copying agent and direct workflow WASM components"
    # With runtara's integrations (the vendor agents and connection types),
    # from the archive INTEGRATIONS pins or RUNTARA_INTEGRATIONS_DIR:
    # RUNTARA_SKIP_INTEGRATIONS=1 bundles runtara's own components only.
    local integrations_args=()
    if [ -n "${RUNTARA_INTEGRATIONS_DIR:-}" ]; then
        integrations_args=(--integrations "$RUNTARA_INTEGRATIONS_DIR")
    elif [ "${RUNTARA_SKIP_INTEGRATIONS:-}" != "1" ]; then
        "$ROOT_DIR/scripts/fetch-integrations.sh" "${TARGET_DIR}/integrations"
        integrations_args=(--integrations "${TARGET_DIR}/integrations")
    else
        warn "Bundling without runtara-integrations (RUNTARA_SKIP_INTEGRATIONS=1)"
    fi
    python3 "$ROOT_DIR/scripts/stage-agent-components.py" \
        "${TARGET_DIR}/wasm32-wasip2/release" "$bundle/agents" \
        ${integrations_args[@]+"${integrations_args[@]}"}
    local wasm_count workflow_component_count
    wasm_count=$(find "$bundle/agents" -maxdepth 1 -name 'runtara_agent_*.wasm' | wc -l | tr -d ' ')
    workflow_component_count=$(find "$bundle/agents" -maxdepth 1 -name 'runtara_api_component.wasm' | wc -l | tr -d ' ')

    # ── Licenses ──
    info "Copying licenses"
    cp "$ROOT_DIR/LICENSE" "$bundle/licenses/LICENSE-runtara-AGPL-3.0"
    cp "$ROOT_DIR/docs/licenses/"* "$bundle/licenses/"

    # ── VERSION ──
    echo "$RUNTARA_STAMP_VERSION" > "$bundle/VERSION"

    # ── MANIFEST.json ──
    cat > "$bundle/MANIFEST.json" <<MANIFEST
{
  "runtara_version": "${RUNTARA_STAMP_VERSION}",
  "runtara_commit": "${RUNTARA_COMMIT}",
  "rustc_version": "${RUSTC_VERSION}",
  "agent_component_count": ${wasm_count},
  "workflow_shared_component_count": ${workflow_component_count},
  "host_target": "${HOST_TARGET}",
  "os": "${OS}",
  "arch": "${ARCH}",
  "build_date": "$(date -u +"%Y-%m-%dT%H:%M:%SZ")"
}
MANIFEST

    BUNDLE_DIR="$bundle"
    info "Bundle assembled at: ${BUNDLE_DIR}"
}

# ─── Create tarball ──────────────────────────────────────────────────────────

create_tarball() {
    step "Creating tarball"

    local basename="runtara-${RUNTARA_VERSION}-${ARCH}-${OS}"
    local tarball="${OUTPUT_DIR}/${basename}.tar.gz"

    (cd "$OUTPUT_DIR" && tar czf "${basename}.tar.gz" "${basename}/")

    # Checksum
    local sha_cmd="sha256sum"
    if ! command -v sha256sum > /dev/null 2>&1; then
        sha_cmd="shasum -a 256"
    fi
    (cd "$OUTPUT_DIR" && $sha_cmd "${basename}.tar.gz" > "${basename}.tar.gz.sha256")

    local size
    size=$(du -sh "$tarball" | cut -f1)
    info "Tarball: ${tarball} (${size})"
    info "SHA256:  ${tarball}.sha256"

    echo ""
    printf '%s  Bundle build complete!%s\n' "${GREEN}${BOLD}" "$NC"
    echo ""
    echo "  Bundle dir: ${BUNDLE_DIR}"
    echo "  Tarball:    ${tarball}"
    echo "  Size:       ${size}"
    echo ""
}

# ─── runtara-run on its own ──────────────────────────────────────────────────

create_runner_tarball() {
    step "Creating the runtara-run tarball"

    local basename="runtara-run-${RUNTARA_VERSION}-${OS}-${ARCH}"
    local dir="${OUTPUT_DIR}/${basename}"
    rm -rf "$dir"
    mkdir -p "$dir"/{bin,licenses}
    cp "${BUNDLE_DIR}/bin/runtara-run" "$dir/bin/"
    cp "$ROOT_DIR/LICENSE" "$dir/licenses/LICENSE-runtara-AGPL-3.0"
    echo "$RUNTARA_STAMP_VERSION" > "$dir/VERSION"
    (cd "$OUTPUT_DIR" && tar czf "${basename}.tar.gz" "${basename}/")

    local sha_cmd="sha256sum"
    if ! command -v sha256sum > /dev/null 2>&1; then
        sha_cmd="shasum -a 256"
    fi
    (cd "$OUTPUT_DIR" && $sha_cmd "${basename}.tar.gz" > "${basename}.tar.gz.sha256")
    info "runtara-run: ${OUTPUT_DIR}/${basename}.tar.gz"
}

# ─── Main ────────────────────────────────────────────────────────────────────

main() {
    printf '\n%s  Runtara Bundle Builder%s\n\n' "${BOLD}" "$NC"

    detect_platform
    resolve_versions
    build_server
    build_agent_components
    assemble_bundle
    create_tarball
    create_runner_tarball
}

main "$@"
