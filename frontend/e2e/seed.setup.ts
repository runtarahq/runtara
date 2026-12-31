import { test as setup } from '@playwright/test';
import { existsSync } from 'node:fs';
import { MANIFEST_PATH, seedE2eStack } from './seed';

setup('seed containerized workspace', async () => {
	setup.setTimeout(180_000);
	if (process.env.E2E_REUSE_SEED === '1' && existsSync(MANIFEST_PATH)) {
		return;
	}
	await seedE2eStack({ reset: process.env.E2E_SKIP_SEED_RESET !== '1' });
});
