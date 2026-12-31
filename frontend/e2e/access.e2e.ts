import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	releaseSerialLock,
	reload,
	restoreLiveStream,
	routeDropLiveStream,
	routeLimitExceeded,
	routeMaintenance,
	routePermissions,
	routeServerVersion,
	topicsHeld,
	waitForRouteReady,
	withRuntimeConfig
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test.describe('Baseline', () => {
	test('a read-only role sees everything and changes nothing', async ({ page }) => {
		const m = loadManifest();
		await routePermissions(page, 'viewer');
		await open(page, '/');
		await expect(page.getByTestId('space-heading')).toHaveText('Acme');
		await expect(page.getByTestId('new-workflow')).toHaveCount(0);
		await expect(page.getByTestId('new-space')).toHaveCount(0);

		await page.goto(`/runs/${m.runs.failedId}`);
		await expect(page.getByTestId('run-status')).toContainText(/Failed/i);
		await expect(page.getByTestId('retry')).toHaveCount(0);
		await expect(page.getByTestId('run-again')).toHaveCount(0);

		await page.goto('/waiting?everyone=1');
		await page.getByTestId('inbox-row').first().click();
		await expect(page.getByTestId('read-only')).toHaveText(
			'You can see this question but not answer it.'
		);
		await expect(page.getByTestId('send-answer')).toHaveCount(0);
	});

	test('an owner sees the controls and who is signed in', async ({ page }) => {
		const m = loadManifest();
		await open(page, '/');
		await expect(page.getByTestId('new-workflow')).toBeVisible();
		await page.getByTestId('avatar').click();
		await expect(page.getByTestId('profile-menu')).toContainText(m.me.name);
	});

	test('a request refused for a limit shows a notice naming it', async ({ page }) => {
		await open(page, '/');
		await expect(page.locator('[data-testid="space-card"][data-space="Marketing"]')).toBeVisible();
		await routeLimitExceeded(page, '/overview', 'apiRequestsPerMinute', 600, {
			status: 429,
			retryAfterSeconds: 12
		});
		await page.locator('[data-testid="space-card"][data-space="Marketing"]').click();
		await expect(page.getByTestId('notice')).toContainText('Too many API requests');
		await expect(page.getByTestId('notice')).toContainText(
			'This workspace may make at most 600 API requests a minute. Try again in 12 s.'
		);
	});

	test('making an API key over the limit says which limit', async ({ page }) => {
		await open(page, '/settings');
		const before = await page.getByTestId('api-key').count();
		expect(before).toBeGreaterThanOrEqual(2);
		await routeLimitExceeded(page, '/api/runtime/api-keys', 'maxApiKeys', before, {
			status: 403,
			method: 'POST'
		});
		await page.getByTestId('key-name').fill('One too many');
		await page.getByTestId('make-key').click();
		await expect(page.getByTestId('notice')).toContainText('Limit reached');
		await expect(page.getByTestId('notice')).toContainText(
			`This workspace has reached its limit of ${before} API keys.`
		);
		await expect(page.getByTestId('settings-keys').getByRole('alert')).toHaveText(
			`This workspace has reached its limit of ${before} API keys.`
		);
		await expect(page.getByTestId('api-key')).toHaveCount(before);
	});

	test('maintenance replaces the app and it comes back on its own', async ({ page }) => {
		await open(page, '/');
		await routeMaintenance(page, true);
		await reload(page);
		await expect(page.getByTestId('session-gate')).toHaveAttribute('data-phase', 'maintenance');
		await expect(page.getByRole('heading', { name: 'Runtara is being updated.' })).toBeVisible();
		await routeMaintenance(page, false);
		await page.evaluate(() => window.dispatchEvent(new Event('online')));
		await expect(page.getByTestId('space-heading')).toHaveText('Acme', { timeout: 15_000 });
	});

	test('a dev console stays quiet on server version mismatch', async ({ page }) => {
		await routeServerVersion(page, '15.0.0');
		await open(page, '/');
		await expect(page.getByTestId('space-heading')).toHaveText('Acme');
		await expect(page.getByTestId('notice')).toHaveCount(0);
	});

	test('versioned console tolerates minor diff of 1 and warns once on major mismatch', async ({
		page
	}) => {
		await withRuntimeConfig(page, { version: '12.0.0' });
		await routeServerVersion(page, '12.1.0');
		await open(page, '/');
		await expect(page.getByTestId('space-heading')).toHaveText('Acme');
		await expect(page.getByTestId('notice')).toHaveCount(0);

		await clearApiIntercepts(page);
		await routeServerVersion(page, '15.0.0');
		await reload(page);
		const notice = page.getByTestId('notice');
		await expect(notice).toHaveCount(1);
		await expect(notice).toContainText('This console was not built for this server');
		await expect(notice).toContainText('Console 12.0.0, server 15.0.0. Some pages may not work.');
	});

	test('mid-session 503 maintenance replaces the app and auto-recovers', async ({ page }) => {
		await open(page, '/settings');
		await waitForRouteReady(page, page.getByTestId('ai-status'));
		await expect(page.getByTestId('api-key').first()).toBeVisible();
		await expect(page.getByTestId('settings-people')).toContainText('member');
		await expect.poll(async () => (await topicsHeld(page)).length).toBeGreaterThan(0);

		await page.getByTestId('workspace-name').fill('Acme Updated');
		await routeMaintenance(page, true);
		await page.getByTestId('save-workspace').click();
		await expect(page.getByTestId('session-gate')).toHaveAttribute('data-phase', 'maintenance');
		await expect(page.getByRole('heading', { name: 'Runtara is being updated.' })).toBeVisible();
		await routeMaintenance(page, false);
		await page.evaluate(() => window.dispatchEvent(new Event('online')));
		await expect(page.getByTestId('settings')).toBeVisible({ timeout: 15_000 });
		await expect(page.getByTestId('workspace-name')).toHaveValue('Acme');
	});

	test('external ?back=https://evil.com redirect is rejected and lands on /', async ({ page }) => {
		await open(page, '/welcome?back=https://evil.com');
		const expectedOrigin = new URL(page.url()).origin;
		await expect(page.locator('a[href*="evil.com"]')).toHaveCount(0);
		await page.getByTestId('setup-primary').click();
		await expect(page).toHaveURL(/\/$/);
		const landed = new URL(page.url());
		expect(landed.origin).toBe(expectedOrigin);
		expect(landed.pathname).toBe('/');
		expect(landed.hostname).not.toBe('evil.com');
	});
});

test.describe('M1–M4 targets', () => {
	test('ProfileMenu shows workspace name and Settings menuitem navigating to /settings', async ({
		page
	}) => {
		await open(page, '/');
		await page.getByTestId('avatar').click();
		const menu = page.getByTestId('profile-menu');
		await expect(menu).toContainText('Acme');
		const settings = menu.getByRole('menuitem', { name: 'Settings' });
		await expect(settings).toHaveAttribute('href', '/settings');
		await settings.click();
		await expect(page.getByTestId('settings')).toBeVisible();
	});

	test('canManageWorkspace() allows editing when permissions enforcement is off and denies viewer', async ({
		page
	}) => {
		await interceptApiStatus(page, '/api/runtime/me', 200, {
			org_id: 'e2e',
			user_id: 'local',
			email: null,
			name: 'Local User',
			role: null,
			scope: 'full',
			permissions: {}
		});
		await open(page, '/settings');
		await expect(page.getByTestId('workspace-name')).toBeEnabled();
		await expect(page.getByTestId('save-workspace')).toBeVisible();
		await expect(page.getByTestId('settings')).not.toContainText('not change them');

		await clearApiIntercepts(page);
		await routePermissions(page, 'viewer');
		await reload(page);
		await expect(page.getByTestId('settings')).toContainText(
			'You can see these settings but not change them.'
		);
		await expect(page.getByTestId('workspace-name')).toBeDisabled();
	});

	test('protocol-relative ?back=//evil.com open redirect is rejected and lands on /', async ({
		page
	}) => {
		await open(page, '/welcome?back=//evil.com');
		const expectedOrigin = new URL(page.url()).origin;
		await expect(page.locator('a[href*="evil.com"]')).toHaveCount(0);
		await page.getByTestId('setup-primary').click();
		await expect(page).toHaveURL(/\/$/);
		const landed = new URL(page.url());
		expect(landed.origin).toBe(expectedOrigin);
		expect(landed.pathname).toBe('/');
		expect(landed.hostname).not.toBe('evil.com');
	});

	test('401 on SSE /api/live/stream stops reconnect loop', async ({ page }) => {
		await interceptApiStatus(page, '/api/live/stream', 401, { error: 'unauthorized' });
		let streamCount = 0;
		page.on('request', (req) => {
			if (req.url().includes('/api/live/stream')) streamCount++;
		});
		await open(page, '/');
		await expect.poll(() => streamCount).toBeGreaterThanOrEqual(1);
		await expect(page.getByTestId('reconnecting')).toHaveCount(0);
		const before = streamCount;
		await page.evaluate(async () => {
			window.dispatchEvent(new Event('online'));
			await new Promise((r) => setTimeout(r, 1500));
		});
		expect(streamCount).toBe(before);
		await expect(page.getByTestId('reconnecting')).toHaveCount(0);
	});

	test('mid-session 503 on SSE /api/live/stream enters maintenance', async ({ page }) => {
		await open(page, '/');
		await routeDropLiveStream(page);
		await interceptApiStatus(page, '/api/live/stream', 503, { status: 'maintenance' });
		await restoreLiveStream(page);
		await expect(page.getByTestId('session-gate')).toHaveAttribute('data-phase', 'maintenance', {
			timeout: 15_000
		});
		await expect(page.getByRole('heading', { name: 'Runtara is being updated.' })).toBeVisible();
	});
});

test('a viewer opening New workflow is told they cannot make one, before any click', async ({
	page
}) => {
	await routePermissions(page, 'viewer');
	await open(page, '/new');
	await expect(
		page.getByRole('heading', { name: 'You can see the workflows but not make them.' })
	).toBeVisible();
	await expect(page.getByTestId('source-request')).toHaveCount(0);
});

test('the waiting queue has Everyone, kept in the address, and the overview leads to it', async ({
	page
}) => {
	await open(page, '/');
	await expect(page.getByTestId('n-waiting')).toHaveAttribute('href', '/waiting?everyone=1');
	await page.getByTestId('n-waiting').click();
	await expect(page).toHaveURL('/waiting?everyone=1');
	const whose = page.getByRole('radiogroup', { name: 'Whose' });
	await expect(whose.getByRole('radio', { name: /^Everyone/ })).toHaveAttribute(
		'aria-checked',
		'true'
	);
	await expect(page.getByTestId('inbox-row').first()).toBeVisible();
	await whose.getByRole('radio', { name: /^Me/ }).click();
	await expect(page).toHaveURL('/waiting');
});
