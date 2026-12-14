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
#
# RUNTARA_INTEGRATIONS_VERSION=latest takes the newest archive on the `dev`
# pre-release instead of the pinned one, for local development only: it is
# checked against the .sha256 published beside it, which catches a broken
# download but not a substituted archive, and it may have been built against
# a newer runtara than this checkout.
set -euo pipefail

workspace="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest=${1:?usage: fetch-integrations.sh <dir>}
pinned_sha=${RUNTARA_INTEGRATIONS_SHA256:-}
wanted_version=${RUNTARA_INTEGRATIONS_VERSION:-}
# shellcheck disable=SC1091
. "$workspace/INTEGRATIONS"
version=$RUNTARA_INTEGRATIONS_VERSION
sha=${pinned_sha:-$RUNTARA_INTEGRATIONS_SHA256}
release_url=https://github.com/runtarahq/runtara-integrations/releases/download/dev

if [ "$wanted_version" = latest ] && [ -z "${RUNTARA_INTEGRATIONS_ARCHIVE:-}" ]; then
    version=$(curl -fsSL https://api.github.com/repos/runtarahq/runtara-integrations/releases/tags/dev |
        python3 -I -c '
import json, sys
assets = [a for a in json.load(sys.stdin)["assets"]
          if a["name"].startswith("runtara-integrations-") and a["name"].endswith(".tar.gz")]
if not assets:
    sys.exit("no runtara-integrations archive on the dev pre-release")
name = max(assets, key=lambda a: a["updated_at"])["name"]
print(name[len("runtara-integrations-"):-len(".tar.gz")])
')
    if [ -z "$pinned_sha" ]; then
        sha=$(curl -fsSL "${release_url}/runtara-integrations-${version}.tar.gz.sha256" | awk '{print $1}')
    fi
    echo "==> latest runtara-integrations is ${version} (pinned: ${RUNTARA_INTEGRATIONS_VERSION})"
fi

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
        "${release_url}/runtara-integrations-${version}.tar.gz"
fi
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$archive" | awk '{print $1}')
else
    actual=$(shasum -a 256 "$archive" | awk '{print $1}')
fi
if [ "$actual" != "$sha" ]; then
    echo "runtara-integrations archive is $actual, not the expected $sha" >&2
    exit 1
fi
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$archive" -C "$dest"
echo "✓ runtara-integrations ${version} in $dest"
