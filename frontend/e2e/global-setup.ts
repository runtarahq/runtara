import { execFileSync } from 'node:child_process';
import { existsSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export default function globalSetup() {
	rmSync(path.join(os.tmpdir(), 'runtara-frontend-e2e-serial.lock'), {
		recursive: true,
		force: true
	});
	if (process.env.E2E_BASE_URL) return;
	if (!existsSync(path.join(root, 'dist/index.html'))) {
		execFileSync('npm', ['run', 'build'], { cwd: root, stdio: 'inherit' });
	}
	const cmd = process.env.E2E_REUSE_STACK === '1' ? 'up' : 'reset';
	execFileSync(process.execPath, [path.join(root, 'scripts/e2e-stack.mjs'), cmd], {
		cwd: root,
		stdio: 'inherit'
	});
}
