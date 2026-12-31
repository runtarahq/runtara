#!/usr/bin/env node
// Rebuild runtara-validation-wasm from a local runtara checkout (the DSL validator the Studio
// runs in the browser) and install it into node_modules, leaving package.json and the
// lockfile on the release they pin. It writes
// ../runtara/target/frontend-inputs/runtara-validation-wasm-<version>.tgz — the same
// steps as runtara's .github/workflows/frontend-inputs.yml. Needs wasm-pack.
// `npm ci` (or `npm install`) goes back to the pinned release.
// RUNTARA_DIR=<path> picks the repository root (default ..).

import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, readFileSync, rmSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const runtara = path.resolve(root, process.env.RUNTARA_DIR ?? '..');
if (!existsSync(path.join(runtara, 'crates/runtara-validation-wasm'))) {
	console.error(`${runtara}: no runtara checkout (set RUNTARA_DIR)`);
	process.exit(1);
}
const out = path.join(runtara, 'target/frontend-inputs');

function run(cmd, args, cwd, env = {}) {
	const r = spawnSync(cmd, args, { cwd, stdio: 'inherit', env: { ...process.env, ...env } });
	if (r.status !== 0) process.exit(r.status ?? 1);
}

run(
	'wasm-pack',
	[
		'build',
		'crates/runtara-validation-wasm',
		'--target',
		'web',
		'--release',
		'--out-dir',
		path.join(out, 'pkg'),
		'--out-name',
		'runtara_validation'
	],
	runtara,
	{ CARGO_TARGET_DIR: path.join(runtara, 'target/validation-wasm-pack') }
);
// wasm-pack writes a `*` .gitignore into the package; npm pack would read it as a rule.
rmSync(path.join(out, 'pkg/.gitignore'), { force: true });
// The plain runtime module the console compiles expressions with (compileExpression), as
// runtara's frontend-inputs.yml packs it beside the validator.
run(
	'cargo',
	[
		'build',
		'--profile',
		'lisp-module',
		'--target',
		'wasm32-unknown-unknown',
		'-p',
		'runtara-rt-plain'
	],
	runtara,
	{ CARGO_TARGET_DIR: path.join(runtara, 'target/validation-wasm-pack') }
);
copyFileSync(
	path.join(
		runtara,
		'target/validation-wasm-pack/wasm32-unknown-unknown/lisp-module/runtara_rt_plain.wasm'
	),
	path.join(out, 'pkg/runtara_rt_plain.wasm')
);
run('npm', ['pkg', 'set', 'files[]=runtara_rt_plain.wasm'], path.join(out, 'pkg'));
run('npm', ['pack', '--pack-destination', out], path.join(out, 'pkg'));
// The tarball just packed: older versions may sit beside it.
const { version } = JSON.parse(readFileSync(path.join(out, 'pkg/package.json'), 'utf8'));
run(
	'npm',
	['install', '--no-save', path.join(out, `runtara-validation-wasm-${version}.tgz`)],
	root
);
