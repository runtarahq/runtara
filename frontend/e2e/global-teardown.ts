import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export default function globalTeardown() {
	if (process.env.E2E_BASE_URL || process.env.E2E_KEEP_STACK === '1') return;
	execFileSync(process.execPath, [path.join(root, 'scripts/e2e-stack.mjs'), 'down'], {
		cwd: root,
		env: {
			...process.env,
			E2E_DUMP_LOGS: process.env.CI ? '1' : (process.env.E2E_DUMP_LOGS ?? '0')
		},
		stdio: 'inherit'
	});
}
