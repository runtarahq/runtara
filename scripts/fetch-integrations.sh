#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Fetches the runtara-integrations archive INTEGRATIONS pins, checks it is
# the one pinned (its SHA-256), and extracts it into <dir>, for
# stage-agent-components.py --integrations to stage beside runtara's own
# components (which checks every file against the archive's manifest).
#
#   scripts/fetch-integrations.sh <dir>
#
# RUNTARA_INTEGRATIONS_ARCHIVE names a local archive to use instead of
# downloading (it is still held to the pinned SHA-256 unless
# RUNTARA_INTEGRATIONS_SHA256 overrides the pin, for an unreleased pair).
set -euo pipefail

workspace="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest=${1:?usage: fetch-integrations.sh <dir>}
pinned_sha=${RUNTARA_INTEGRATIONS_SHA256:-}
# shellcheck disable=SC1091
. "$workspace/INTEGRATIONS"
version=$RUNTARA_INTEGRATIONS_VERSION
sha=${pinned_sha:-$RUNTARA_INTEGRATIONS_SHA256}

work=$(mktemp -d "${TMPDIR:-/tmp}/integrations-XXXXXX")
trap 'rm -rf "$work"' EXIT
archive="$work/runtara-integrations.tar.gz"
if [ -n "${RUNTARA_INTEGRATIONS_ARCHIVE:-}" ]; then
    cp "$RUNTARA_INTEGRATIONS_ARCHIVE" "$archive"
else
    if [ "$version" = unpublished ]; then
        echo "INTEGRATIONS pins no published runtara-integrations build: set RUNTARA_INTEGRATIONS_ARCHIVE" >&2
        exit 1
    fi
    curl -fsSL -o "$archive" \
        "https://github.com/runtarahq/runtara-integrations/releases/download/dev/runtara-integrations-${version}.tar.gz"
fi
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$archive" | awk '{print $1}')
else
    actual=$(shasum -a 256 "$archive" | awk '{print $1}')
fi
if [ "$actual" != "$sha" ]; then
    echo "runtara-integrations archive is $actual, not the pinned $sha" >&2
    exit 1
fi
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$archive" -C "$dest"
echo "✓ runtara-integrations ${version} in $dest"
