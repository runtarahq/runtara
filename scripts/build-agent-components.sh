#!/usr/bin/env bash
# Copyright (C) 2025 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Build every runtara-agent-* crate as a WebAssembly Component, then build the
# runtime module the Runtara Lisp compiler links into every workflow and the
# shared components a workflow's artifact is composed with.
# Each agent ships as a pair:
#   target/wasm32-wasip2/release/runtara_agent_<id>.wasm
#   target/wasm32-wasip2/release/runtara_agent_<id>.meta.json
# The runtime module ships as:
#   target/wasm32-wasip2/release/runtara_lisp_component.wasm
#   target/wasm32-wasip2/release/runtara_lisp_component.meta.json
# and the plain runtime module, which expressions are compiled with, as:
#   target/wasm32-wasip2/release/runtara_rt_plain.wasm
#   target/wasm32-wasip2/release/runtara_rt_plain.meta.json
#
# Components are built with plain `cargo build --target wasm32-wasip2`:
# bindings come from each crate's in-source `wit_bindgen::generate!` macro and
# rustc's bundled wasm-component-ld emits the finalized component directly —
# no cargo-component, no committed bindings.rs, no separate `wasm-tools
# component new` step.
#
# Set RUNTARA_AGENT_COMPONENTS_DIR=<workspace>/target/agent-components in
# the server env to load agents at boot and to let composition find the
# runtime module and the shared components.

set -euo pipefail

# Auto-install the host-side tools we need. Set RUNTARA_NO_INSTALL_TOOLS=1 to
# fail fast instead of installing — useful in CI where you want the install
# steps to be explicit.
ensure_tool() {
    local cmd="$1"
    local crate="$2"
    local version="${3:-}"
    if command -v "$cmd" >/dev/null 2>&1; then
        return 0
    fi
    if [ "${RUNTARA_NO_INSTALL_TOOLS:-}" = "1" ]; then
        echo "error: \`$cmd\` is required but not installed (RUNTARA_NO_INSTALL_TOOLS=1)" >&2
        if [ -n "$version" ]; then
            echo "       install with: cargo install $crate --version $version --locked" >&2
        else
            echo "       install with: cargo install $crate --locked" >&2
        fi
        exit 1
    fi
    echo "==> installing $cmd via cargo install $crate${version:+ --version $version}"
    if [ -n "$version" ]; then
        cargo install "$crate" --version "$version" --locked
    else
        cargo install "$crate" --locked
    fi
}

workspace="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$workspace"

# wit-deps resolves the wasi:* dependencies pinned by
# crates/runtara-wit/wit/deps.toml. The resolved deps directory and
# lockfile are committed, so normal CI/release builds do not need the tool.
if [ ! -f "crates/runtara-wit/wit/deps.lock" ] || [ ! -d "crates/runtara-wit/wit/deps" ]; then
    ensure_tool wit-deps wit-deps-cli
    (cd crates/runtara-wit && wit-deps lock)
fi
# The WASI 0.3 pins of the workflow API guest world, kept apart from the 0.2.3
# ones (crates/runtara-wit/wit-p3), committed the same way.
if [ ! -f "crates/runtara-wit/wit-p3/deps.lock" ] || [ ! -d "crates/runtara-wit/wit-p3/deps" ]; then
    ensure_tool wit-deps wit-deps-cli
    (cd crates/runtara-wit && wit-deps -m wit-p3/deps.toml -l wit-p3/deps.lock -d wit-p3/deps lock)
fi

# Discover every crate under crates/agents/, the same set the workspace's
# `crates/agents/*` member glob includes. Component agents live there as a
# self-contained subsystem; runtara-wit, runtara-agent-macro, -bundle-emit stay
# at crates/ root because they're infrastructure shared with the host crates,
# not components themselves.
agents=""
for manifest in crates/agents/*/Cargo.toml; do
    [ -f "$manifest" ] || continue
    agents="$agents $(sed -n -E 's/^name = "([^"]+)".*/\1/p' "$manifest" | head -1)"
done

if [ -z "${agents// /}" ] && [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ]; then
    echo "No agent component crates found under crates/agents/." >&2
    exit 1
fi

# Honor $CARGO_TARGET_DIR so docker-mounted / out-of-tree builds land where
# cargo actually wrote the .wasm files. Without this the meta.json siblings
# end up under $workspace/target/... while cargo dropped the binaries under
# $CARGO_TARGET_DIR/..., and the downstream bundle assembly errors out with
# "expected runtara_agent_*.{wasm,meta.json}, found N wasm and 0 meta files".
target_dir="${CARGO_TARGET_DIR:-$workspace/target}"
out_dir="$target_dir/wasm32-wasip2/release"
mkdir -p "$out_dir"

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

workspace_version="$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')"

emit_workflow_component_meta() {
    local crate="$1"
    local package="$2"
    local world="$3"
    local interface="$4"
    local wasm="$5"
    local meta="$6"

    local checksum
    checksum="$(sha256_file "$wasm")"
    local size
    size="$(wc -c < "$wasm" | tr -d ' ')"

    cat > "$meta" <<METAEOF
{
  "schemaVersion": 1,
  "kind": "workflow-component",
  "package": "${package}",
  "witVersion": "0.1.0",
  "crate": "${crate}",
  "crateVersion": "${workspace_version}",
  "world": "${world}",
  "exports": [
    "${interface}"
  ],
  "wasm": "$(basename "$wasm")",
  "sha256": "${checksum}",
  "sizeBytes": ${size}
}
METAEOF
}

count=0
wasm_count=0
meta_count=0
if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ]; then
    # One cargo invocation with every -p, not one per agent. Cargo already
    # parallelizes across packages; 27 sequential invocations serialized the
    # agents behind each other and re-resolved the graph 27 times.
    agent_pkg_args=()
    for agent in $agents; do
        agent_pkg_args+=(-p "$agent")
        count=$((count + 1))
    done
    echo "==> building $count agent components in one pass"
    cargo build --release --target wasm32-wasip2 "${agent_pkg_args[@]}"
fi

if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ]; then
    # The compiler as a WASI command, which an engine compiles workflows in
    # (RUNTARA_COMPILER_WASM, docs/roles.md). It ships beside the components.
    #
    # Two of it: one for a sandbox in the engine's own process, which shows
    # it the component files, and one that asks its host for them over the
    # workflow API, for a guest placed on an executor
    # (docs/compiler-on-an-executor.md).
    # And the save-time validator, two of it the same way: one for a sandbox
    # in the server's own process (RUNTARA_VALIDATOR_WASM), which reads its
    # request on stdin, and one placed on an executor.
    echo "==> runtara-compile-sandboxed, runtara-compile-guest, runtara-validate-guest, runtara-validate-placed"
    cargo build --release --target wasm32-wasip2 -p runtara-compile-guest \
        --bin runtara-compile-sandboxed --bin runtara-compile-guest \
        --bin runtara-validate-guest --bin runtara-validate-placed
fi

# Runtara's runtime module for a workflow the Runtara Lisp compiler compiles
# to a bare core module (runtara_workflows::lisp_module), which tests run
# against a host that answers its imports. It is a core module itself, built
# for wasm32-unknown-unknown with a profile of its own, and kept beside the
# components.
echo "==> runtara-lisp-module"
cargo build --profile lisp-module --target wasm32-unknown-unknown -p runtara-lisp-module
cp "$target_dir/wasm32-unknown-unknown/lisp-module/runtara_lisp_module.wasm" "$out_dir/runtara_lisp_module.wasm"

# The plain runtime module: the language's runtime and nothing else. An
# expression the engine evaluates outside a run (a dry run's function mock,
# the editor's evaluation) is compiled with it and run with no imports
# (runtara_component_host::expression).
echo "==> runtara-rt-plain"
cargo build --profile lisp-module --target wasm32-unknown-unknown -p runtara-rt-plain
cp "$target_dir/wasm32-unknown-unknown/lisp-module/runtara_rt_plain.wasm" "$out_dir/runtara_rt_plain.wasm"
# With its metadata it is published in the server's component release, which
# is where the engine finds it, as a compile finds the runtime module below.
# A core module, as that one is.
emit_workflow_component_meta \
    "runtara-rt-plain" \
    "runtara:rt-plain" \
    "plain-runtime-module" \
    "evaluate" \
    "$out_dir/runtara_rt_plain.wasm" \
    "$out_dir/runtara_rt_plain.meta.json"

# The runtime module of every workflow that runs: the compiler links it into
# the component of the workflow's world (runtara_workflows::lisp_component).
# The same runtime, with the run's services reached through runtara:api and
# the workflow's entry. Built apart from the one above: one build of both
# would be one module.
echo "==> runtara-lisp-component"
cargo build --profile lisp-module --target wasm32-unknown-unknown -p runtara-lisp-component
cp "$target_dir/wasm32-unknown-unknown/lisp-module/runtara_lisp_component.wasm" "$out_dir/runtara_lisp_component.wasm"
# With its metadata it is published in the server's component release, which
# is what a compile reads it from. It is a core module, not a component:
# nothing composes it, the compiler links it in.
emit_workflow_component_meta \
    "runtara-lisp-component" \
    "runtara:lisp-component" \
    "lisp-runtime-module" \
    "run" \
    "$out_dir/runtara_lisp_component.wasm" \
    "$out_dir/runtara_lisp_component.meta.json"

# Test fixture for the workflow API entry (runtara-component-host's
# workflow_api_entry tests). Built here so CI has it before the component
# tests; never staged as an agent.
echo "==> runtara-workflow-api-probe"
cargo build --release --target wasm32-wasip2 -p runtara-workflow-api-probe

# Test-only agent (integration tests and e2e scripts call it); it lives
# outside crates/agents, so stage-agent-components.py never ships it.
echo "==> runtara-agent-testkit"
cargo build --release --target wasm32-wasip2 -p runtara-agent-testkit

# The components the compiler composes around a workflow's logic:
# runtara:api and the run shim.
echo "==> workflow API adapters"
cargo build --release --target wasm32-wasip2 -p runtara-workflow-api-run -p runtara-api-component
emit_workflow_component_meta \
    "runtara-api-component" \
    "runtara:api-component" \
    "api" \
    "runtara:api/run@1.0.0" \
    "$out_dir/runtara_api_component.wasm" \
    "$out_dir/runtara_api_component.meta.json"
emit_workflow_component_meta \
    "runtara-workflow-api-run" \
    "runtara:workflow-api-run" \
    "run-shim" \
    "wasi:cli/run@0.3.0" \
    "$out_dir/runtara_workflow_api_run.wasm" \
    "$out_dir/runtara_workflow_api_run.meta.json"

# The mock agent a dry run composes in place of every agent it does not keep
# real (runtara_dry_run_mock.wasm; the compiler copies it per agent). It
# imports runtara:dry-run/mocks, which only the dry-run host links.
echo "==> runtara-dry-run-mock"
cargo build --release --target wasm32-wasip2 -p runtara-dry-run-mock
# With its metadata it is published in the server's component release, which
# is what a dry-run compile composes from. The agent catalog reads only
# runtara_agent_* metadata, so the mock is never an agent.
emit_workflow_component_meta \
    "runtara-dry-run-mock" \
    "runtara:dry-run-mock" \
    "dry-run-mock" \
    "runtara:agent/capabilities@1.0.0" \
    "$out_dir/runtara_dry_run_mock.wasm" \
    "$out_dir/runtara_dry_run_mock.meta.json"

if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ]; then
    # Single host-native pass: walks every agent crate's `agent_info()` and writes
    # the JSON siblings into out_dir. Source-of-truth is each agent's Rust code
    # (the macro-emitted statics), not hand-edited JSON.
    echo "==> emit-meta"
    cargo run --quiet -p runtara-agent-bundle-emit --bin emit-meta -- "$out_dir"

    # Stage the exact workspace component set. Old Cargo outputs are left intact
    # but can never reintroduce a removed agent into the runtime/release bundle.
    python3 "$workspace/scripts/stage-agent-components.py" "$out_dir" "$target_dir/agent-components"
    wasm_count=$count
    meta_count=$count
fi
workflow_wasm_count=$(find "$out_dir" -maxdepth 1 -name 'runtara_lisp_component.wasm' 2>/dev/null | wc -l | tr -d ' ')
workflow_meta_count=$(find "$out_dir" -maxdepth 1 -name 'runtara_lisp_component.meta.json' 2>/dev/null | wc -l | tr -d ' ')

echo
if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ]; then
    echo "✓ Built $count agent component crate(s); $wasm_count .wasm + $meta_count .meta.json staged in $out_dir"
fi
echo "✓ Built the workflow runtime module; $workflow_wasm_count .wasm + $workflow_meta_count .meta.json staged in $out_dir"
if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" != "1" ] && [ "$wasm_count" -ne "$meta_count" ]; then
    echo "✗ wasm/meta count mismatch — some agent must be added to runtara-agent-bundle-emit's agent list" >&2
    exit 1
fi
if [ "$workflow_wasm_count" -ne 1 ] || [ "$workflow_meta_count" -ne 1 ]; then
    echo "✗ expected the workflow runtime module's .wasm and .meta.json files" >&2
    exit 1
fi

echo
echo "Add this to your .env to load agents and direct workflow components on server boot:"
if [ "${RUNTARA_ONLY_WORKFLOW_COMPONENTS:-}" = "1" ]; then
    echo "  RUNTARA_AGENT_COMPONENTS_DIR=$out_dir"
else
    echo "  RUNTARA_AGENT_COMPONENTS_DIR=$target_dir/agent-components"
fi
