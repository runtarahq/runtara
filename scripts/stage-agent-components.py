#!/usr/bin/env python3
"""Stage only workspace-declared components, excluding stale Cargo outputs,
and the integrations archive's agents and connection types beside them."""

from __future__ import annotations

import argparse
from pathlib import Path
import json
import shutil
import subprocess
import hashlib


def component_names(workspace: Path) -> list[str]:
    # Cargo resolves workspace membership; this also works with Python 3.9/3.10
    # shipped by the release builders, without requiring a TOML dependency.
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--no-deps", "--format-version", "1",
        "--manifest-path", str(workspace / "Cargo.toml"),
    ], text=True))
    members = set(metadata["workspace_members"])
    agents_dir = (workspace / "crates" / "agents").resolve()
    agents = [
        package["name"].replace("-", "_")
        for package in metadata["packages"]
        if package["id"] in members
        and Path(package["manifest_path"]).resolve().parent.parent == agents_dir
        and package["name"].startswith("runtara-agent-")
    ]
    if not agents:
        raise ValueError("workspace declares no agent components")
    return agents + [
        # Composed around workflow logic for the workflow API ABI.
        "runtara_api_component",
        # The runtime module the Runtara Lisp compiler links into a workflow
        # that becomes a component. It has metadata so that it is published
        # in the server's component release, which a compile reads it from.
        "runtara_lisp_component",
    ]


# What ships beside the components and is not one: the compiler and the
# save-time validator as WASI commands, which the server places on a runner.
TOOLS = [
    "runtara-compile-guest.wasm",
    "runtara-validate-placed.wasm",
]


# What an integrations archive must speak to be staged (its manifest.json).
AGENT_WIT = "runtara:agent@1.0.0"
HOOK_API = 1


def integrations_files(directory: Path, own: set[str]) -> dict[str, Path]:
    """The files of an extracted integrations archive, checked against its
    manifest: every file it names, with its sha256, and nothing else; the
    interfaces runtara serves; no agent runtara builds itself."""
    manifest = json.loads((directory / "manifest.json").read_text())
    if manifest.get("agentWit") != AGENT_WIT:
        raise ValueError(f"integrations speak {manifest.get('agentWit')!r}, not {AGENT_WIT}")
    if manifest.get("hookApi") != HOOK_API:
        raise ValueError(f"integrations' hooks speak API {manifest.get('hookApi')!r}, not {HOOK_API}")
    files: dict[str, Path] = {}
    for entry in manifest.get("agents", []) + manifest.get("connectionTypes", []):
        for name_key, sum_key in (("wasm", "wasmSha256"), ("meta", "metaSha256")):
            name = entry.get(name_key)
            if name is None:
                continue
            path = directory / name
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            if digest != entry[sum_key]:
                raise ValueError(f"integrations: {name} is not what the manifest says")
            files[name] = path
    collisions = sorted(name for name in files if name in own)
    if collisions:
        raise ValueError(f"integrations ship what runtara builds itself: {', '.join(collisions)}")
    unnamed = sorted(
        path.name for path in directory.iterdir()
        if path.name != "manifest.json" and path.name not in files
    )
    if unnamed:
        raise ValueError(f"integrations: files the manifest does not name: {', '.join(unnamed)}")
    return files


def stage(workspace: Path, source: Path, destination: Path, integrations: Path | None = None) -> None:
    expected = {
        f"{name}.{extension}"
        for name in component_names(workspace)
        for extension in ("wasm", "meta.json")
    } | set(TOOLS)
    extra = integrations_files(integrations, expected) if integrations else {}
    expected_own = set(expected)
    expected |= set(extra)
    missing = sorted(name for name in expected_own if not (source / name).is_file())
    if missing:
        raise ValueError(f"Missing component artifacts: {', '.join(missing)}")
    # Refuse to mix releases or remove someone else's files. Callers must use a
    # fresh staging directory when the declared component set changes.
    if destination.exists():
        unexpected = sorted(p.name for p in destination.iterdir() if p.name not in expected)
        if unexpected:
            raise ValueError(f"Use a fresh staging directory; unexpected artifacts: {', '.join(unexpected)}")
    destination.mkdir(parents=True, exist_ok=True)
    for name in sorted(expected_own):
        shutil.copy2(source / name, destination / name)
    for name, path in sorted(extra.items()):
        shutil.copy2(path, destination / name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--integrations", type=Path, help="an extracted integrations archive to stage beside")
    args = parser.parse_args()
    try:
        stage(Path(__file__).resolve().parent.parent, args.source, args.destination, args.integrations)
    except ValueError as error:
        parser.exit(1, f"{error}\n")
