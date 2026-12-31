#!/usr/bin/env node
// Manage the containerized Runtara backend stack for E2E tests.
//
// Usage:
//   node scripts/e2e-stack.mjs up     # start postgres, valkey, executor, runtara, proxy and wait
//   node scripts/e2e-stack.mjs reset  # recreate a clean empty stack (fast reset between fresh and seed)
//   node scripts/e2e-stack.mjs down   # dump logs (if E2E_DUMP_LOGS=1) and tear down with volumes
//   node scripts/e2e-stack.mjs logs   # write docker compose logs to test-results/compose.log
import { execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const composeFile = path.join(root, 'e2e/docker-compose.yml');
const projectName = process.env.E2E_COMPOSE_PROJECT ?? 'runtara-frontend-e2e';
const apiPort = process.env.RUNTARA_API_PORT ?? '17001';
const frontendPort = process.env.E2E_FRONTEND_PORT ?? '14173';
const imageTag = process.env.RUNTARA_IMAGE_TAG ?? 'dev';
const pullPolicy = process.env.RUNTARA_PULL_POLICY ?? (process.env.CI ? 'always' : 'missing');

const composeEnv = {
	...process.env,
	COMPOSE_PROJECT_NAME: projectName,
	RUNTARA_IMAGE_TAG: imageTag,
	RUNTARA_PULL_POLICY: pullPolicy,
	RUNTARA_API_PORT: apiPort,
	E2E_FRONTEND_PORT: frontendPort
};

function compose(args, opts = {}) {
	return execFileSync('docker', ['compose', '-f', composeFile, ...args], {
		cwd: root,
		env: composeEnv,
		stdio: opts.capture ? ['ignore', 'pipe', 'pipe'] : 'inherit',
		encoding: 'utf8'
	});
}

async function waitForHealth(timeoutMs = 120_000) {
	const url = `http://127.0.0.1:${apiPort}/health`;
	const deadline = Date.now() + timeoutMs;
	let lastErr = '';
	while (Date.now() < deadline) {
		try {
			const res = await fetch(url);
			if (res.ok) {
				const body = await res.json();
				if (body?.status === 'healthy') return;
			}
			lastErr = `HTTP ${res.status}`;
		} catch (err) {
			lastErr = err instanceof Error ? err.message : String(err);
		}
		await new Promise((r) => setTimeout(r, 1000));
	}
	throw new Error(`runtara-server did not become healthy at ${url} (${lastErr})`);
}

function dumpLogs() {
	try {
		const outDir = path.join(root, 'test-results');
		mkdirSync(outDir, { recursive: true });
		const logs = compose(['logs', '--no-color'], { capture: true });
		writeFileSync(path.join(outDir, 'compose.log'), logs, 'utf8');
	} catch (err) {
		console.warn('Could not capture compose logs:', err instanceof Error ? err.message : err);
	}
}

const cmd = process.argv[2] ?? 'up';

if (cmd === 'up') {
	if (pullPolicy === 'always') {
		compose(['pull', '--quiet']);
	}
	compose(['up', '-d', '--wait', '--wait-timeout', '240']);
	await waitForHealth();
	console.log(
		`E2E stack ready: http://127.0.0.1:${apiPort} (image ghcr.io/runtarahq/runtara:${imageTag})`
	);
} else if (cmd === 'reset') {
	compose(['down', '-v', '--remove-orphans']);
	compose(['up', '-d', '--wait', '--wait-timeout', '240']);
	await waitForHealth();
	console.log(`E2E stack reset cleanly at http://127.0.0.1:${apiPort}`);
} else if (cmd === 'logs') {
	dumpLogs();
} else if (cmd === 'down') {
	if (process.env.E2E_DUMP_LOGS === '1') {
		dumpLogs();
	}
	compose(['down', '-v', '--remove-orphans']);
} else {
	console.error(`Unknown command: ${cmd}`);
	process.exit(1);
}
