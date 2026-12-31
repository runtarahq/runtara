#!/usr/bin/env bash
# Build against runtara's rolling dev validator: download runtarahq/runtara's `dev` pre-release
# runtara-validation-wasm-dev.tgz to .dev-inputs/ and install it over the one package-lock.json
# pins (--no-save: the lockfile keeps its pinned release).
# The `dev` asset is replaced in place on every push to runtara's main, which is why it can't be
# pinned in package-lock.json itself: its integrity hash would go stale.
# CI, the dev release and the Dockerfile (VALIDATION_WASM) build this way; run
# `npm run validator:dev` to do the same locally, and `npm ci` to go back to the pin.
set -euo pipefail
cd "$(dirname "$0")/.."
out=.dev-inputs/runtara-validation-wasm-dev.tgz
mkdir -p .dev-inputs
curl -fsSL --retry 3 -o "$out" \
	https://github.com/runtarahq/runtara/releases/download/dev/runtara-validation-wasm-dev.tgz
npm install --no-save --no-audit --no-fund "./$out"
npx svelte-kit sync
echo "runtara-validation-wasm $(node -p "require('runtara-validation-wasm/package.json').version") (sha256 $(shasum -a 256 "$out" | cut -d' ' -f1))"
