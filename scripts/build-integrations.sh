#!/usr/bin/env bash
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Builds the in-repo integrations workspace (./integrations/) and unpacks its
# archive into <dest>, for stage-agent-components.py --integrations to stage
# beside runtara's own components.
#
#   scripts/build-integrations.sh <dest>
#
# RUNTARA_INTEGRATIONS_ARCHIVE names a pre-built archive to unpack instead of
# compiling ./integrations/ again (used by release.yml's bundle job after the
# parallel integrations job builds it).
set -euo pipefail

workspace="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest=${1:?usage: build-integrations.sh <dest>}

work=$(mktemp -d "${TMPDIR:-/tmp}/integrations-XXXXXX")
trap 'rm -rf "$work"' EXIT

if [ -n "${RUNTARA_INTEGRATIONS_ARCHIVE:-}" ]; then
    archive="$RUNTARA_INTEGRATIONS_ARCHIVE"
else
    version="$(git -C "$workspace" rev-parse --short=12 HEAD 2>/dev/null || echo dev)"
    VERSION="$version" "$workspace/integrations/scripts/build.sh" "$work"
    archive="$work/runtara-integrations-${version}.tar.gz"
fi

rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$archive" -C "$dest"
echo "✓ integrations staged in $dest"
