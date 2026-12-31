import { defineConfig, devices } from '@playwright/test';

const frontendPort = process.env.E2E_FRONTEND_PORT ?? '14173';
const baseURL = process.env.E2E_BASE_URL ?? `http://127.0.0.1:${frontendPort}`;

const desktopChrome = {
	...devices['Desktop Chrome'],
	viewport: { width: 1360, height: 900 }
};

// End-to-end flows against the built production static SPA backed by a real
// containerized `runtara-server` + `runtara-executor` stack (`e2e/docker-compose.yml`).
export default defineConfig({
	testDir: 'e2e',
	fullyParallel: true,
	workers: process.env.CI ? 4 : 4,
	retries: process.env.CI ? 1 : 0,
	timeout: 60_000,
	globalSetup: './e2e/global-setup.ts',
	globalTeardown: './e2e/global-teardown.ts',
	use: {
		baseURL,
		viewport: { width: 1360, height: 900 },
		trace: 'retain-on-failure'
	},
	projects: [
		{
			name: 'fresh',
			testMatch: ['**/setup.e2e.ts', '**/fresh.e2e.ts'],
			fullyParallel: false,
			use: desktopChrome
		},
		{
			name: 'seed',
			testMatch: ['**/seed.setup.ts'],
			dependencies: ['fresh'],
			use: desktopChrome
		},
		{
			name: 'seeded-parallel',
			dependencies: ['seed'],
			testMatch: [
				'**/a11y.e2e.ts',
				'**/cuts.e2e.ts',
				'**/narrow.e2e.ts',
				'**/not-found.e2e.ts',
				'**/run.e2e.ts',
				'**/space.e2e.ts',
				'**/space-icons.e2e.ts',
				'**/items.e2e.ts',
				'**/studio-catalog.e2e.ts',
				'**/studio-canvas.e2e.ts',
				'**/studio-authoring.e2e.ts',
				'**/studio-compiler-features.e2e.ts',
				'**/studio-e2e-flows.e2e.ts',
				'**/studio-repl.e2e.ts'
			],
			use: desktopChrome
		},
		{
			name: 'seeded-serial',
			dependencies: ['seeded-parallel'],
			fullyParallel: false,
			timeout: 240_000,
			testMatch: [
				'**/live.e2e.ts',
				'**/activity-filters.e2e.ts',
				'**/waiting.e2e.ts',
				'**/waiting-questions.e2e.ts',
				'**/run-controls.e2e.ts',
				'**/connect.e2e.ts',
				'**/settings.e2e.ts',
				'**/access.e2e.ts',
				'**/busy.e2e.ts',
				'**/states.e2e.ts',
				'**/scenarios.e2e.ts'
			],
			use: desktopChrome
		},
		{
			name: 'live-harness',
			testMatch: ['**/ai-agent-harness.e2e.ts'],
			fullyParallel: false,
			timeout: 120_000,
			use: desktopChrome
		}
	],
	// E2E_BASE_URL runs the suites against a frontend+backend that are already up.
	webServer: process.env.E2E_BASE_URL
		? undefined
		: {
				command: 'node scripts/serve-e2e-console.mjs',
				url: `${baseURL}/healthz`,
				reuseExistingServer: !process.env.CI
			}
});
