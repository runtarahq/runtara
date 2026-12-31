#!/usr/bin/env bash
# Makes .runtara-dev/components for runtara-dev (tools/dev): runtara's
# components (built in ../runtara by its scripts/build-agent-components.sh)
# and this repository's archive (scripts/build.sh), staged together by
# runtara's own scripts/stage-agent-components.py, as a release stages them.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
runtara=${RUNTARA_DIR:-$here/../runtara}
core=$runtara/target/wasm32-wasip2/release
if [ ! -f "$core/runtara_lisp_component.wasm" ]; then
    echo "runtara's components are not built: run $runtara/scripts/build-agent-components.sh" >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
VERSION=dev "$here/scripts/build.sh" "$work/dist"
mkdir "$work/integrations"
tar -xzf "$work/dist/runtara-integrations-dev.tar.gz" -C "$work/integrations"

out=$here/.runtara-dev/components
rm -rf "$out"
mkdir -p "$(dirname "$out")"
python3 "$runtara/scripts/stage-agent-components.py" --integrations "$work/integrations" "$core" "$out"
echo "✓ components in $out"
