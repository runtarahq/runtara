#!/usr/bin/env bash
# Check that the proofs are about the code: translate src/codec.rs to Lean again, fail if the
# translation differs from the committed proofs/Codec/{Types,Funs}.lean, then build the
# proofs and fail on any `sorry` or axiom of their own.
#
# Needs what scripts/extract.sh needs (AENEAS_DIR), and elan's `lake` on the PATH.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
cd "$here"
"$here/scripts/extract.sh"
if ! git diff --quiet -- proofs/Codec/Types.lean proofs/Codec/Funs.lean; then
  echo "src/codec.rs changed since its Lean was generated: run scripts/extract.sh, then fix the proofs" >&2
  git diff --stat -- proofs/Codec/Types.lean proofs/Codec/Funs.lean >&2
  exit 1
fi
if grep -nE '\bsorry\b|^axiom|\badmit\b' proofs/Codec/*.lean; then
  echo "the proofs use sorry, admit or an axiom of their own" >&2
  exit 1
fi
cd proofs
lake build
