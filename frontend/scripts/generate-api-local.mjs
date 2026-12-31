#!/usr/bin/env node
// Regenerate src/lib/api/generated/RuntaraRuntimeApi.ts from a local runtara checkout:
// `cargo run --bin dump_openapi` prints the runtime API's OpenAPI document without a
// running server (a server only serves it with ENABLE_OPENAPI_DOCS set).
// RUNTARA_DIR=<path> picks the repository root (default ..).

import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const runtara = path.resolve(root, process.env.RUNTARA_DIR ?? '..');
if (!existsSync(path.join(runtara, 'Cargo.toml'))) {
	console.error(`${runtara}: no runtara checkout (set RUNTARA_DIR)`);
	process.exit(1);
}

const dump = spawnSync('cargo', ['run', '-q', '-p', 'runtara-server', '--bin', 'dump_openapi'], {
	cwd: runtara,
	encoding: 'utf8',
	maxBuffer: 64 * 1024 * 1024,
	stdio: ['ignore', 'pipe', 'inherit']
});
if (dump.status !== 0 || !dump.stdout.trim().startsWith('{')) {
	console.error('dump_openapi failed');
	process.exit(dump.status || 1);
}

const dir = mkdtempSync(path.join(tmpdir(), 'runtara-openapi-'));
const spec = path.join(dir, 'openapi.json');
try {
	writeFileSync(spec, dump.stdout);
	console.log(`openapi.json from ${runtara}`);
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
