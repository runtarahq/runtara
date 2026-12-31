#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Builds every agent (agents/<id>, crate runtara-agent-<id>) and every
# connection type's hooks (connections/<id>/hook) for wasm32-wasip2, writes
# each agent's metadata, stages each connection type's declaration as
# runtara_connection_<id>.meta.json beside its hooks' .wasm, and packs it all
# into <out>/runtara-integrations-<version>.tar.gz (+ .sha256).
#
#   scripts/build.sh [out]      (default dist/)
#
# VERSION overrides the version (Cargo.toml's by default), COMMIT the
# recorded commit. The runtara crates are the checkout beside this one
# (../runtara), at the commit RUNTARA_REV names.
set -euo pipefail

top=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "${top}"
out=${1:-${top}/dist}
target_dir=${CARGO_TARGET_DIR:-${top}/target}
wasm_dir="${target_dir}/wasm32-wasip2/release"

workspace_version=$(sed -n -E 's/^version = "([^"]+)".*/\1/p' Cargo.toml | head -1)
version=${VERSION:-${workspace_version}}
[[ "${version}" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "VERSION may hold only letters, digits, '.', '_' and '-'" >&2; exit 2; }
commit=${COMMIT:-$(git rev-parse --verify --quiet HEAD || echo unknown)}

# Agents: the directory is the id, the crate runtara-agent-<id>.
agent_ids=()
agent_packages=()
for manifest in agents/*/Cargo.toml; do
    dir=${manifest%/Cargo.toml}
    name=$(sed -n -E 's/^name = "([^"]+)".*/\1/p' "${manifest}" | head -1)
    id=${name#runtara-agent-}
    if [ "agents/${name}" != "${dir}" ]; then
        echo "${manifest}: an agent crate in ${dir} must be named ${dir#agents/}" >&2
        exit 1
    fi
    agent_ids+=("${id}")
    agent_packages+=(-p "${name}")
done

# Connection types: the directory is the integration id.
connection_ids=()
hook_packages=()
for declaration in connections/*/connection.json; do
    dir=${declaration%/connection.json}
    id=${dir#connections/}
    declared=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["integrationId"])' "${declaration}")
    [ "${declared}" = "${id}" ] || { echo "${declaration} declares ${declared}, not ${id}" >&2; exit 1; }
    connection_ids+=("${id}")
    if [ -f "${dir}/hook/Cargo.toml" ]; then
        hook_packages+=(-p "$(sed -n -E 's/^name = "([^"]+)".*/\1/p' "${dir}/hook/Cargo.toml" | head -1)")
    fi
done

echo "==> building ${#agent_ids[@]} agent(s) and ${#hook_packages[@]} connection hook(s) for wasm32-wasip2"
cargo build --locked --release --target wasm32-wasip2 "${agent_packages[@]}" --lib
if [ "${#hook_packages[@]}" -gt 0 ]; then
    cargo build --locked --release --target wasm32-wasip2 "${hook_packages[@]}" --bins
fi

stage=$(mktemp -d "${TMPDIR:-/tmp}/integrations-stage-XXXXXX")
trap 'rm -rf "${stage}"' EXIT

echo "==> emit-meta"
cargo run --locked --quiet -p emit-meta -- "${stage}"
for id in "${agent_ids[@]}"; do
    stem="runtara_agent_${id//-/_}"
    [ -f "${wasm_dir}/${stem}.wasm" ] || { echo "${stem}.wasm was not built" >&2; exit 1; }
    [ -f "${stage}/${stem}.meta.json" ] || { echo "${id} has no metadata: add it to tools/emit-meta" >&2; exit 1; }
    install -m 0644 "${wasm_dir}/${stem}.wasm" "${stage}/${stem}.wasm"
done
extra=$(find "${stage}" -name 'runtara_agent_*.meta.json' | wc -l | tr -d ' ')
[ "${extra}" = "${#agent_ids[@]}" ] || { echo "tools/emit-meta lists an agent that is not under agents/" >&2; exit 1; }

for id in "${connection_ids[@]}"; do
    stem="runtara_connection_${id}"
    install -m 0644 "connections/${id}/connection.json" "${stage}/${stem}.meta.json"
    if [ -f "connections/${id}/hook/Cargo.toml" ]; then
        [ -f "${wasm_dir}/${stem}.wasm" ] || { echo "${stem}.wasm was not built: its hook crate's bin is ${stem}" >&2; exit 1; }
        install -m 0644 "${wasm_dir}/${stem}.wasm" "${stage}/${stem}.wasm"
    fi
done

# The runtara commit this build is from (monorepo HEAD unless overridden).
runtara_rev=${RUNTARA_REV:-$(git rev-parse --verify HEAD)}
[[ "${runtara_rev}" =~ ^[0-9a-f]{40}$ ]] || { echo "RUNTARA_REV must name a runtara commit" >&2; exit 1; }

echo "==> packing"
python3 -I "${top}/scripts/package.py" \
    --stage "${stage}" --out "${out}" --version "${version}" \
    --commit "${commit}" --runtara-rev "${runtara_rev}" \
    --agents "${agent_ids[@]}" --connections "${connection_ids[@]}"
