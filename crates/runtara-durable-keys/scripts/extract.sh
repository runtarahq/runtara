#!/usr/bin/env bash
# Translate src/codec.rs and src/places.rs to Lean: proofs/Codec/{Types,Funs}.lean.
#
# Needs the Aeneas release proofs/aeneas-release names (the one proofs/lakefile.lean
# requires), unpacked with Charon beside it at $AENEAS_DIR, and the nightly toolchain its
# rust-toolchain file names, with rustc-dev. CI (.github/workflows/proofs.yml) checks that
# the files this writes are the ones committed.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
aeneas_dir="${AENEAS_DIR:?set AENEAS_DIR to the unpacked Aeneas release}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cd "$here"
PATH="$aeneas_dir:$PATH" charon cargo --preset=aeneas --start-from 'crate::codec' --start-from 'crate::places' \
  --dest-file "$work/codec.llbc" -- --lib
"$aeneas_dir/aeneas" -backend lean -split-files -loops-to-rec -dest "$work/lean" "$work/codec.llbc"
if [ -e "$work/lean/FunsExternal_Template.lean" ]; then
  echo "the codec calls functions Aeneas has no model of: see FunsExternal_Template.lean" >&2
  exit 1
fi
cp "$work/lean/Types.lean" "$work/lean/Funs.lean" "$here/proofs/Codec/"
