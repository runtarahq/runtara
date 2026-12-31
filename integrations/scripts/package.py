#!/usr/bin/env python3
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Pack staged agents and connection types into the release archive.

Reads, for each agent id, <stage>/runtara_agent_<id>.{wasm,meta.json}, and
for each connection type <stage>/runtara_connection_<id>.meta.json and, if
it has hooks, <stage>/runtara_connection_<id>.wasm: the names a runtara
server loads them under. Writes manifest.json beside them and packs
everything, flat, into

    <out>/runtara-integrations-<version>.tar.gz   (and .sha256)

The tarball is reproducible: entries sorted, fixed mtime, owner and mode, and
a gzip header without a timestamp, so the same inputs give the same sha256.
"""

import argparse
import gzip
import hashlib
import io
import json
import re
import sys
import tarfile
from pathlib import Path

ARCHIVE_PREFIX = "runtara-integrations"
MANIFEST_SCHEMA = 1
# The interface every agent exports, and the hook API every connection
# type's hooks speak. A runtime loads the archive only if it serves both.
AGENT_WIT = "runtara:agent@1.0.0"
HOOK_API = 1
AGENT_ID = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")
CONNECTION_ID = re.compile(r"^[a-z][a-z0-9_]{1,62}$")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def agent_entry(stage: Path, agent_id: str) -> tuple[dict, dict[str, bytes]]:
    if not AGENT_ID.match(agent_id):
        raise ValueError(f"agent id {agent_id!r} is not kebab-case")
    stem = "runtara_agent_" + agent_id.replace("-", "_")
    wasm_name, meta_name = f"{stem}.wasm", f"{stem}.meta.json"
    wasm = (stage / wasm_name).read_bytes()
    meta_bytes = (stage / meta_name).read_bytes()
    meta = json.loads(meta_bytes)
    if meta.get("id") != agent_id:
        raise ValueError(f"{meta_name} has id {meta.get('id')!r}")
    if not wasm.startswith(b"\0asm"):
        raise ValueError(f"{wasm_name} is not WebAssembly")
    entry = {
        "id": agent_id,
        "name": meta.get("name", agent_id),
        "integrationIds": meta.get("integrationIds") or [],
        "capabilities": len(meta.get("capabilities", [])),
        "wasm": wasm_name,
        "wasmSha256": sha256(wasm),
        "wasmSizeBytes": len(wasm),
        "meta": meta_name,
        "metaSha256": sha256(meta_bytes),
    }
    return entry, {wasm_name: wasm, meta_name: meta_bytes}


def connection_entry(stage: Path, connection_id: str) -> tuple[dict, dict[str, bytes]]:
    if not CONNECTION_ID.match(connection_id):
        raise ValueError(f"connection type id {connection_id!r} is not snake_case")
    stem = f"runtara_connection_{connection_id}"
    meta_name, wasm_name = f"{stem}.meta.json", f"{stem}.wasm"
    meta_bytes = (stage / meta_name).read_bytes()
    declaration = json.loads(meta_bytes)
    if declaration.get("integrationId") != connection_id:
        raise ValueError(f"{meta_name} declares {declaration.get('integrationId')!r}")
    hooks = declaration.get("hooks")
    files = {meta_name: meta_bytes}
    entry = {
        "id": connection_id,
        "name": declaration.get("displayName", connection_id),
        "meta": meta_name,
        "metaSha256": sha256(meta_bytes),
    }
    wasm_path = stage / wasm_name
    if hooks:
        if hooks.get("api") != HOOK_API:
            raise ValueError(f"{meta_name}: hook API {hooks.get('api')!r} is not {HOOK_API}")
        if not wasm_path.exists():
            raise ValueError(f"{meta_name} declares hooks and {wasm_name} is missing")
        wasm = wasm_path.read_bytes()
        if not wasm.startswith(b"\0asm"):
            raise ValueError(f"{wasm_name} is not WebAssembly")
        files[wasm_name] = wasm
        entry.update({"wasm": wasm_name, "wasmSha256": sha256(wasm), "wasmSizeBytes": len(wasm)})
    elif wasm_path.exists():
        raise ValueError(f"{wasm_name} ships beside a declaration with no hooks")
    return entry, files


def pack(files: dict[str, bytes]) -> bytes:
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for name in sorted(files):
            info = tarfile.TarInfo(name)
            info.size = len(files[name])
            info.mode = 0o644
            info.mtime = 0
            tar.addfile(info, io.BytesIO(files[name]))
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", mtime=0, filename="") as gz:
        gz.write(raw.getvalue())
    return out.getvalue()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--runtara-rev", required=True)
    parser.add_argument("--agents", nargs="*", default=[])
    parser.add_argument("--connections", nargs="*", default=[])
    args = parser.parse_args()

    files: dict[str, bytes] = {}
    agents, connections = [], []
    for agent_id in sorted(set(args.agents)):
        entry, agent_files = agent_entry(args.stage, agent_id)
        agents.append(entry)
        files.update(agent_files)
    for connection_id in sorted(set(args.connections)):
        entry, connection_files = connection_entry(args.stage, connection_id)
        connections.append(entry)
        files.update(connection_files)

    manifest = {
        "schemaVersion": MANIFEST_SCHEMA,
        "version": args.version,
        "commit": args.commit,
        "agentWit": AGENT_WIT,
        "hookApi": HOOK_API,
        "runtara": {"repository": "https://github.com/runtarahq/runtara", "rev": args.runtara_rev},
        "agents": agents,
        "connectionTypes": connections,
    }
    files["manifest.json"] = (json.dumps(manifest, indent=2) + "\n").encode()

    args.out.mkdir(parents=True, exist_ok=True)
    name = f"{ARCHIVE_PREFIX}-{args.version}.tar.gz"
    archive = pack(files)
    (args.out / name).write_bytes(archive)
    (args.out / f"{name}.sha256").write_text(f"{sha256(archive)}  {name}\n")
    print(args.out / name)
    print(f"  {len(agents)} agents, {len(connections)} connection types "
          f"({sum(1 for c in connections if 'wasm' in c)} with hooks)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"package.py: {error}", file=sys.stderr)
        sys.exit(1)
