#!/usr/bin/env node
// Regenerate src/lib/api/generated/RuntaraRuntimeApi.ts from a runtara GitHub
// release's openapi.json (RUNTARA_VERSION=<x.y.z>, or the pinned
// runtara-validation-wasm version when installed, or the latest release).

import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const wasmPkg = path.join(root, 'node_modules/runtara-validation-wasm/package.json');
const pinned = existsSync(wasmPkg) ? JSON.parse(readFileSync(wasmPkg, 'utf8')).version : null;
const version = process.env.RUNTARA_VERSION || process.argv[2] || pinned;

const url = version
	? `https://github.com/runtarahq/runtara/releases/download/v${version}/openapi.json`
	: 'https://github.com/runtarahq/runtara/releases/latest/download/openapi.json';

const response = await fetch(url);
if (!response.ok) {
	console.error(`${url}: ${response.status} ${response.statusText}`);
	process.exit(1);
}

const dir = mkdtempSync(path.join(tmpdir(), 'runtara-openapi-'));
const spec = path.join(dir, 'openapi.json');
try {
	writeFileSync(spec, Buffer.from(await response.arrayBuffer()));
	console.log(`openapi.json of runtara ${version ? `v${version}` : 'latest'}`);

	const result = spawnSync(
		'npx',
		[
			'swagger-typescript-api',
			'generate',
			'--generate-union-enums',
			'-p',
			spec,
			'-o',
			'src/lib/api/generated',
			'-n',
			'RuntaraRuntimeApi.ts'
		],
		{ cwd: root, stdio: 'inherit' }
	);
	process.exit(result.status ?? 1);
} finally {
	rmSync(dir, { recursive: true, force: true });
}
