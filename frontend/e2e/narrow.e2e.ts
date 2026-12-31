import { expect, test, type Locator, type Page } from '@playwright/test';
import { apiFetch, loadManifest, open, openNewSpace, waitForRouteReady } from './helpers';

async function expectNoHorizontalOverflow(page: Page, ready: Locator) {
	await waitForRouteReady(page, ready);
	const overflow = await page.evaluate(
		() => document.documentElement.scrollWidth - window.innerWidth
	);
	expect(overflow).toBeLessThanOrEqual(0);
}

const baselineRoutes: Array<{
	label: string;
	path: (m: ReturnType<typeof loadManifest>) => string;
	ready: (p: Page) => Locator;
}> = [
	{ label: '/', path: () => '/', ready: (p) => p.getByTestId('space-cards') },
	{
		label: '/s/marketing',
		path: () => '/s/marketing',
		ready: (p) => p.getByTestId('subspace-row').first()
	},
	{
		label: '/s/marketing?view=grouped',
		path: () => '/s/marketing?view=grouped',
		ready: (p) => p.getByTestId('group-table')
	},
	{
		label: '/s/marketing?region=dach',
		path: () => '/s/marketing?region=dach',
		ready: (p) => p.getByTestId('cut-table')
	},
	{
		label: '/s/marketing/activity',
		path: () => '/s/marketing/activity',
		ready: (p) => p.getByTestId('activity-table')
	},
	{
		label: '/s/marketing/library/workflows',
		path: () => '/s/marketing/library/workflows',
		ready: (p) => p.getByTestId('library-table')
	},
	{
		label: '/runs/:failed',
		path: (m) => `/runs/${m.runs.failedId}`,
		ready: (p) => p.getByTestId('run-detail')
	},
	{
		label: '/waiting?everyone=1',
		path: () => '/waiting?everyone=1',
		ready: (p) => p.getByTestId('decision-question')
	},
	{
		label: '/new?space=finance',
		path: (m) => `/new?space=${m.spaces.finance}`,
		ready: (p) => p.getByTestId('suggestion').first()
	},
	{
		label: '/workflows/:fail',
		path: (m) => `/workflows/${m.workflows.fail}`,
		ready: (p) => p.getByTestId('workflow-page')
	},
	{
		label: '/settings',
		path: () => '/settings',
		ready: (p) => p.getByTestId('api-key').first()
	},
	{
		label: '/settings/members',
		path: () => '/settings/members',
		ready: (p) => p.getByTestId('members')
	},
	{ label: '/connect', path: () => '/connect', ready: (p) => p.getByTestId('app-picker') },
	{
		label: '/connect?app=shopify_access_token',
		path: () => '/connect?app=shopify_access_token',
		ready: (p) => p.getByTestId('new-connection')
	},
	{
		label: '/connections/:shopify',
		path: (m) => `/connections/${m.connections.shopify}`,
		ready: (p) => p.getByTestId('connection-page')
	},
	{
		label: '/activity',
		path: () => '/activity',
		ready: (p) => p.getByTestId('activity-table')
	}
];

test.describe('Baseline', () => {
	test.use({ viewport: { width: 390, height: 844 } });

	for (const route of baselineRoutes) {
		test(`no sideways scrolling at 390 px: ${route.label}`, async ({ page }) => {
			const m = loadManifest();
			await open(page, route.path(m));
			await expectNoHorizontalOverflow(page, route.ready(page));
		});
	}
});

test.describe('M1–M4 targets', () => {
	test.describe('1024x768 desktop-narrow', () => {
		test.use({ viewport: { width: 1024, height: 768 } });

		test('SpaceCard RunChart stays inside 4-column card bounds at 1024x768', async ({ page }) => {
			await open(page, '/');
			await waitForRouteReady(page, page.getByTestId('space-cards'));
			const cards = page.getByTestId('space-card');
			const count = await cards.count();
			expect(count).toBeGreaterThan(0);
			for (let i = 0; i < count; i++) {
				const card = cards.nth(i);
				const chart = card.locator('svg');
				if ((await chart.count()) === 0) continue;
				const cardBox = await card.boundingBox();
				const chartBox = await chart.boundingBox();
				expect(cardBox).not.toBeNull();
				expect(chartBox).not.toBeNull();
				expect(chartBox!.x).toBeGreaterThanOrEqual(cardBox!.x);
				expect(chartBox!.x + chartBox!.width).toBeLessThanOrEqual(
					cardBox!.x + cardBox!.width + 0.5
				);
			}
		});

		test('SpaceCard draws no run chart when there were no runs', async ({ page }) => {
			const name = `Zero Runs ${Date.now().toString(36)}`;
			await open(page, '/');
			await waitForRouteReady(page, page.getByTestId('space-cards'));
			const dialog = await openNewSpace(page);
			await dialog.getByTestId('space-name').fill(name);
			await dialog.getByTestId('create-space').click();
			await expect(page.getByTestId('space-heading')).toHaveText(name);

			try {
				await page.goto('/');
				await waitForRouteReady(page, page.getByTestId('space-cards'));
				const card = page.locator(`[data-testid="space-card"][data-space="${name}"]`);
				await expect(card).toBeVisible();
				await expect(card.locator('svg rect')).toHaveCount(0);
			} finally {
				const spacesRes = await apiFetch<{ spaces: Array<{ id: string; name: string }> }>(
					'GET',
					'/api/runtime/spaces'
				);
				const created = spacesRes.spaces.find((s) => s.name === name);
				if (created) {
					await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(created.id)}`).catch(
						() => undefined
					);
				}
			}
		});
	});

	test.describe('390x844 mobile layout and M1–M4 routes', () => {
		test.use({ viewport: { width: 390, height: 844 } });

		test('WaitingView choice cards stack in 1 column on 390x844', async ({ page }) => {
			await open(page, '/waiting?everyone=1');
			await waitForRouteReady(page, page.getByTestId('decision-question'));
			const options = page.getByTestId('option');
			expect(await options.count()).toBeGreaterThanOrEqual(2);
			const b0 = await options.nth(0).boundingBox();
			const b1 = await options.nth(1).boundingBox();
			expect(b0).not.toBeNull();
			expect(b1).not.toBeNull();
			expect(b1!.y).toBeGreaterThanOrEqual(b0!.y + b0!.height - 1);
			expect(Math.abs(b1!.x - b0!.x)).toBeLessThanOrEqual(2);
		});

		test('ActivityView runLabel is visible inside cell and clickable at 390x844', async ({
			page
		}) => {
			const m = loadManifest();
			await open(page, '/activity');
			await waitForRouteReady(page, page.getByTestId('activity-table'));
			const row = page.getByTestId('run-row').filter({ hasText: m.runs.labeledRunLabel }).first();
			const runLabel = row.getByTestId('run-label');
			await expect(runLabel).toBeVisible();
			const tdBox = await runLabel.locator('..').boundingBox();
			const labelBox = await runLabel.boundingBox();
			expect(tdBox).not.toBeNull();
			expect(labelBox).not.toBeNull();
			expect(labelBox!.x + labelBox!.width).toBeLessThanOrEqual(tdBox!.x + tdBox!.width + 1);
			await runLabel.click();
			await expect(page.getByTestId('label-filter')).toBeVisible();
		});

		test('EverythingInside shows Lives in path below 768px on workflows', async ({ page }) => {
			await open(page, '/s/operations');
			await waitForRouteReady(page, page.getByTestId('subspace-row').first());
			await page.getByRole('switch', { name: 'Everything inside' }).click();
			const inside = page.getByTestId('everything-inside');
			await expect(inside).toBeVisible();
			const workflowWhere = inside
				.getByTestId('workflow-row')
				.first()
				.locator('a + div')
				.filter({ hasText: /Operations|Inventory/ });
			await expect(workflowWhere).toBeVisible();
		});

		test('WaitingView and RunDetailView scroll detail into view on mobile selection', async ({
			page
		}) => {
			const m = loadManifest();
			await open(page, '/waiting?everyone=1');
			await waitForRouteReady(page, page.getByTestId('decision-question'));
			await page.getByTestId('inbox-row').nth(1).click();
			const question = page.getByTestId('decision-question');
			await expect(question).toBeInViewport();
			const qBox = await question.boundingBox();
			expect(qBox).not.toBeNull();
			expect(qBox!.y).toBeLessThan(400);

			await open(page, `/runs/${m.runs.failedId}`);
			await waitForRouteReady(page, page.getByTestId('run-detail'));
			await page.getByTestId('step').first().click();
			const stepHeading = page.getByTestId('step-detail').getByRole('heading', { level: 2 });
			await expect(stepHeading).toBeInViewport();
			const sBox = await stepHeading.boundingBox();
			expect(sBox).not.toBeNull();
			expect(sBox!.y).toBeLessThan(400);
		});

		test('390x844: /waiting/questions and /waiting/questions/:key', async ({ page }) => {
			await open(page, '/waiting/questions?everyone=1');
			await expectNoHorizontalOverflow(page, page.getByText(/QUESTIONS · \d+/));
			await page.locator('a[href^="/waiting/questions/"]').first().click();
			await expectNoHorizontalOverflow(page, page.locator('table'));
		});

		test('390x844: /workflows/:id/edit (non-placeholder)', async ({ page }) => {
			const m = loadManifest();
			await open(page, `/workflows/${m.workflows.studio}/edit`);
			await expect(page.getByTestId('placeholder')).toHaveCount(0);
			// A phone reads the workflow (steps and runs) instead of the editor.
			await expectNoHorizontalOverflow(page, page.getByTestId('studio-phone'));
			await expect(page.getByTestId('studio-phone-note')).toHaveText(
				'Editing needs a wider screen.'
			);
			await expect(page.getByTestId('studio-phone-step').first()).toBeVisible();
			await expect(page.getByTestId('studio-workspace')).toHaveCount(0);
		});
	});
});

test('Activity on a phone: statuses are a list to pick from, and the table has no cut columns', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await open(page, '/activity');
	await expect(page.getByTestId('show-select')).toBeVisible();
	await expect(page.getByTestId('show-filter')).toBeHidden();
	const region = page.getByRole('region', { name: 'Activity' });
	const overflow = await region.evaluate((el) => el.scrollWidth - el.clientWidth);
	expect(overflow).toBeLessThanOrEqual(1);
	await page.getByTestId('show-select').selectOption('failed');
	await expect(page).toHaveURL(/show=failed/);
});
