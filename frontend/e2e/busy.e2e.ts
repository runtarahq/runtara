import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	number,
	open,
	releaseSerialLock,
	reload,
	restoreLiveStream,
	routeDropLiveStream,
	routePermissions,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test('busy home → space → Library and Activity', async ({ page }) => {
	await open(page, '/');
	await expect(page.getByTestId('space-heading')).toHaveText('Acme');
	await expect(page.getByTestId('space-line')).toHaveText(/5 spaces · \d+ workflows/);
	expect(await number(page, 'n-waiting')).toBeGreaterThanOrEqual(2);
	expect(await number(page, 'n-failing')).toBeGreaterThanOrEqual(1);
	await expect(page.getByTestId('n-failing').locator('[data-value]')).toHaveClass(
		/text-failed-text/
	);
	await expect(page.getByTestId('space-card')).toHaveCount(5);
	await expect(page.getByRole('radio', { name: 'All · 5' })).toBeVisible();

	// Cards and table show the same data, filters and sort.
	await page.getByRole('radio', { name: 'Table' }).click();
	await expect(page.locator('div[role="region"][aria-label="Spaces"]')).toHaveAttribute(
		'tabindex',
		'0'
	);
	await expect(page.getByTestId('space-row')).toHaveCount(5);
	await page.getByRole('radio', { name: 'A–Z' }).click();
	await expect(page.getByTestId('space-row')).toHaveText([
		/Finance/,
		/Marketing/,
		/Operations/,
		/Sales/,
		/Support/
	]);
	await page.getByRole('radio', { name: 'Cards' }).click();

	// Into Marketing.
	await page.locator('[data-testid="space-card"][data-space="Marketing"]').click();
	await expect(page).toHaveURL('/s/marketing');
	await expect(page.getByTestId('breadcrumb')).toHaveText(/Acme\s*›\s*Marketing/);
	await expect(page.getByTestId('subspace-row')).toHaveCount(2);
	await expect(page.getByTestId('subspace-row').filter({ hasText: 'Content' })).toBeVisible();
	await expect(page.getByTestId('subspace-row').filter({ hasText: 'Paid' })).toBeVisible();
	await page.getByRole('button', { name: 'Expand Paid' }).click();
	await expect(page.getByTestId('expanded')).toContainText('SPACE');
	await expect(page.getByTestId('section-connections')).toContainText('HubSpot');
	// No tables on the overview: Records took their place (16).
	await expect(page.getByTestId('section-tables')).toHaveCount(0);
	await expect(page.getByTestId('space-line')).not.toContainText('table');

	// Library: kinds in order. An old tables link lands on Records.
	await page.goto('/s/marketing/library/tables');
	await expect(page.getByRole('tab')).toHaveText([/^Workflows/, /^Connections/, /^Records/]);
	await expect(page.getByRole('tabpanel', { name: /Records/ })).toBeVisible();
	await page.getByTestId('kind-workflows').click();
	await expect(page.getByTestId('library-row').first()).toBeVisible();
	const directCount = await page.getByTestId('library-row').count();
	expect(directCount).toBeGreaterThanOrEqual(1);
	await page.getByRole('switch', { name: 'Everything inside' }).click();
	await expect
		.poll(() => page.getByTestId('library-row').count())
		.toBeGreaterThanOrEqual(directCount + 2);
	await expect(page.locator('thead')).toContainText('Lives in');
	await page.getByTestId('library-search').fill('zzz');
	await expect(page.getByTestId('library-empty')).toHaveText('Nothing here matches “zzz”.');

	// Activity for Marketing and everything inside.
	await page.getByRole('link', { name: 'Activity', exact: true }).click();
	await expect(page.getByText('Every run in Marketing and the spaces inside it.')).toBeVisible();
	await expect(page.getByTestId('run-row').first()).toBeVisible();
	await page.getByRole('radio', { name: 'Stopped' }).click();
	await expect(page.getByTestId('activity-empty')).toHaveText('No runs like that today.');
});

test('a failing workflow row in Library opens the workflow, and its failed run beside it', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/operations/inventory/library/workflows');
	const row = page.locator('[data-testid="library-row"][data-name="Reorder low stock"]');
	await row.getByRole('link', { name: 'See the failed run' }).click();
	await expect(page).toHaveURL(new RegExp(`/runs/`));
	await page.goBack();
	await row.getByRole('link', { name: 'Reorder low stock' }).click();
	await expect(page).toHaveURL(`/workflows/${m.workflows.fail}`);
});

test('Getting started guards missing workflowId and restricted permissions', async ({ page }) => {
	await interceptApiStatus(page, '/api/onboarding/getting-started', 200, {
		success: true,
		data: {
			dismissed: false,
			items: [
				{ key: 'first_workflow', state: 'open', detail: null, workflowId: null },
				{ key: 'decide_next', state: 'open', detail: null, workflowId: null },
				{ key: 'ai_tool', state: 'open', detail: null, workflowId: null },
				{ key: 'invite', state: 'open', detail: null, workflowId: null }
			]
		}
	});
	await open(page, '/');
	await waitForRouteReady(page, page.getByTestId('getting-started'));
	await expect(page.getByTestId('gs-decide_next')).toBeVisible();
	await expect(page.getByTestId('gs-decide_next').getByRole('link', { name: 'Open' })).toHaveCount(
		0
	);

	await clearApiIntercepts(page);
	await interceptApiStatus(page, '/api/onboarding/getting-started', 200, {
		success: true,
		data: {
			dismissed: false,
			items: [
				{ key: 'first_workflow', state: 'open', detail: null, workflowId: null },
				{ key: 'decide_next', state: 'open', detail: null, workflowId: 'wf_001' },
				{ key: 'ai_tool', state: 'open', detail: null, workflowId: null },
				{ key: 'invite', state: 'open', detail: null, workflowId: null }
			]
		}
	});
	await routePermissions(page, 'viewer', { 'workflow:read': 'allow' });
	await reload(page);
	await waitForRouteReady(page, page.getByTestId('welcome'));
	await expect(page.getByTestId('getting-started')).toHaveCount(0);
});

test('overview recovers from initial LoadError and preserves existing data on refresh failure', async ({
	page
}) => {
	const m = loadManifest();
	await interceptApiStatus(page, `/api/runtime/spaces/${m.topSpaceId}/overview`, 500);
	await open(page, '/');
	await expect(page.getByTestId('load-error')).toContainText(
		'The overview could not be loaded right now.'
	);

	await clearApiIntercepts(page);
	await page.getByTestId('load-error').getByRole('button', { name: 'Try again' }).click();
	await expect(page.getByTestId('load-error')).toHaveCount(0);
	await expect(page.getByTestId('space-card')).toHaveCount(5);

	await interceptApiStatus(page, `/api/runtime/spaces/${m.topSpaceId}/overview`, 500);
	await routeDropLiveStream(page, { forget: true });
	await expect(page.getByTestId('reconnecting')).toBeVisible({ timeout: 15_000 });
	await restoreLiveStream(page);
	await expect(page.getByTestId('reconnecting')).toHaveCount(0, { timeout: 15_000 });
	await expect(page.getByTestId('load-error')).toHaveCount(0);
	await expect(page.getByTestId('space-heading')).toHaveText('Acme');
	await expect(page.getByTestId('space-card')).toHaveCount(5);
});

test('Library Connect ?space= and Show more paging', async ({ page }) => {
	const m = loadManifest();
	await open(page, '/s/marketing/library/connections');
	await waitForRouteReady(page, page.getByTestId('library-table'));
	await expect(page.getByRole('link', { name: 'Connect an app' })).toHaveAttribute(
		'href',
		`/connect?space=${m.spaces.marketing}`
	);

	// 50-row Library Show more paging via native page.route
	const makeWorkflows = (start: number, count: number) =>
		Array.from({ length: count }, (_, idx) => ({
			id: `wf-page-${start + idx}`,
			name: `Workflow ${start + idx}`,
			spaceId: m.spaces.marketing,
			spacePath: 'Marketing',
			tags: [],
			owner: null,
			startLabel: 'Manual',
			status: { tone: 'ok', text: 'Healthy' },
			needsAttention: false,
			failedRunId: null,
			runsToday: 0,
			updated: new Date().toISOString()
		}));

	await page.route('**/api/runtime/workflows?*', async (route) => {
		const u = new URL(route.request().url());
		const reqSize = Number(u.searchParams.get('size') ?? '50');
		const content = makeWorkflows(1, Math.min(reqSize, 58));
		await route.fulfill({
			status: 200,
			headers: {
				'content-type': 'application/json',
				'access-control-allow-origin': route.request().headers().origin || 'http://127.0.0.1:14173',
				'access-control-allow-credentials': 'true'
			},
			body: JSON.stringify({
				success: true,
				data: {
					content,
					number: 0,
					size: reqSize,
					totalElements: 58,
					totalPages: content.length < 58 ? 2 : 1,
					first: true,
					last: content.length >= 58,
					numberOfElements: content.length
				}
			})
		});
	});

	await open(page, '/library/workflows');
	await waitForRouteReady(page, page.getByTestId('library-table'));
	await expect(page.getByTestId('library-row')).toHaveCount(50);
	await expect(page.getByTestId('show-more')).toBeVisible();
	await page.getByTestId('show-more').click();
	await expect(page.getByTestId('library-row')).toHaveCount(58);
	await expect(page.getByTestId('show-more')).toHaveCount(0);
	await page.unroute('**/api/runtime/workflows?*');
});

test('Everything inside switch persists across Library tab switches', async ({ page }) => {
	await open(page, '/s/marketing/library/workflows');
	await waitForRouteReady(page, page.getByTestId('library-table'));
	const toggle = page.getByRole('switch', { name: 'Everything inside' });
	await expect(toggle).toHaveAttribute('aria-checked', 'false');
	await toggle.click();
	await expect(toggle).toHaveAttribute('aria-checked', 'true');
	await page.getByTestId('kind-connections').click();
	await expect(page).toHaveURL('/s/marketing/library/connections');
	await expect(toggle).toHaveAttribute('aria-checked', 'true');
	await expect(page.getByTestId('library-table')).toBeVisible();
});
