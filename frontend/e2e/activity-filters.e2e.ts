import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	advanceControllableRun,
	answerDecision,
	apiFetch,
	loadManifest,
	open,
	releaseSerialLock,
	startRun,
	topicsHeld,
	waitForDecisionForRun,
	waitForRunStatus,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test('search (debounce-safe P1-12), workflow and label filters live in the link', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));

	// Typing character-by-character across the 250ms debounce retains full input without clobbering.
	const searchInput = page.getByTestId('run-search');
	await searchInput.pressSequentially('reorder', { delay: 100 });
	await expect(searchInput).toHaveValue('reorder');
	await expect(page).toHaveURL(/q=reorder/);
	await expect(page.getByTestId('run-row').first()).toContainText('Reorder low stock');
	await expect(page.getByTestId('run-row').filter({ hasNotText: 'Reorder low stock' })).toHaveCount(
		0
	);

	await searchInput.fill('');
	await expect(page).not.toHaveURL(/q=/);

	// Label filter clicks the seeded run label and filters to it.
	const labeled = page.getByTestId('run-label').filter({ hasText: m.runs.labeledRunLabel }).first();
	await labeled.click();
	await expect(page).toHaveURL(new RegExp(`label=${m.runs.labeledRunLabel}`));
	await expect(page.getByTestId('label-filter')).toContainText(m.runs.labeledRunLabel);
	await expect(page.getByTestId('run-row').first()).toContainText(m.runs.labeledRunLabel);
	await page.getByRole('button', { name: 'Clear the label filter' }).click();

	await page.getByTestId('range').selectOption('7d');
	await expect(page).toHaveURL(/range=7d/);
	await page.getByTestId('workflow-filter').selectOption({ label: 'Publish campaign update' });
	await expect(page).toHaveURL(/workflow=/);
	await expect(page.getByTestId('run-row').first()).toContainText('Publish campaign update');

	// The link restores the same view.
	const url = page.url();
	await page.goto('/');
	await page.goto(url.replace(/^https?:\/\/[^/]+/, ''));
	await expect(page.getByTestId('workflow-filter')).toHaveValue(/.+/);
	await expect(page.getByTestId('run-row').first()).toContainText('Publish campaign update');
});

test('custom dates serialize in Workspace.timeZone and show empty state', async ({ page }) => {
	await open(page, '/s/operations/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));

	await page.getByTestId('range').selectOption('custom');
	const reqFrom = page.waitForRequest(
		(r) =>
			r.url().includes('/api/runtime/executions') &&
			!r.url().includes('/summary') &&
			r.url().includes('createdFrom=')
	);
	await page.getByTestId('from').fill('2026-11-01');
	const fromUrl = new URL((await reqFrom).url());
	expect(fromUrl.searchParams.get('createdFrom')).toBe('2026-10-31T23:00:00.000Z');

	const reqBoth = page.waitForRequest(
		(r) =>
			r.url().includes('/api/runtime/executions') &&
			!r.url().includes('/summary') &&
			r.url().includes('createdTo=')
	);
	await page.getByTestId('to').fill('2026-11-02');
	const bothUrl = new URL((await reqBoth).url());
	expect(bothUrl.searchParams.get('createdFrom')).toBe('2026-10-31T23:00:00.000Z');
	expect(bothUrl.searchParams.get('createdTo')).toBe('2026-11-02T23:00:00.000Z');

	await expect(page.getByTestId('activity-empty')).toHaveText('No runs like that in these dates.');
	await expect(page.getByTestId('a-runs')).toContainText('Runs in these dates');
});

test('copy a run id across all browsers', async ({ page, context, browserName }) => {
	if (browserName === 'chromium') {
		await context.grantPermissions(['clipboard-read', 'clipboard-write']);
	}

	await open(page, '/s/operations/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));
	const row = page.getByTestId('run-row').first();
	const id = await row.getAttribute('data-run');
	expect(id).toBeTruthy();

	await row.getByTestId('copy-run-id').click();
	await expect(row.getByTestId('copy-run-id')).toHaveText('Copied');

	if (browserName === 'chromium') {
		const copied = await page.evaluate(() => navigator.clipboard.readText());
		expect(copied).toBe(id);
	}
});

test('status filters update rows & 4 numbers, and row clicks navigate safely (P0-11)', async ({
	page
}) => {
	await open(page, '/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));

	await expect(page.getByTestId('a-runs')).toContainText('Runs today');
	await expect(page.getByTestId('a-failed')).toBeVisible();
	await expect(page.getByTestId('a-waiting')).toBeVisible();
	await expect(page.getByTestId('a-running')).toBeVisible();

	// Failed filter shows failed rows and clicking opens /runs/:id.
	await page.getByRole('radio', { name: 'Failed' }).click();
	await expect(page).toHaveURL(/show=failed/);
	await expect(page.getByTestId('run-row').first()).toHaveAttribute('data-status', 'failed');
	const failedId = await page.getByTestId('run-row').first().getAttribute('data-run');
	await page.getByTestId('run-row').first().locator('td').nth(3).click();
	await expect(page).toHaveURL(`/runs/${failedId}`);

	// Waiting filter shows waiting rows and clicking opens /waiting?d=.
	await page.goto('/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));
	await page.getByRole('radio', { name: 'Waiting' }).click();
	await expect(page).toHaveURL(/show=suspended/);
	await expect(page.getByTestId('run-row').first()).toHaveAttribute('data-status', 'suspended');
	await page.getByTestId('run-row').first().locator('td').nth(3).click();
	await expect(page).toHaveURL(/\/waiting\?d=/);

	// Finished filter shows completed rows.
	await page.goto('/activity');
	await waitForRouteReady(page, page.getByTestId('run-row'));
	await page.getByRole('radio', { name: 'Finished' }).click();
	await expect(page).toHaveURL(/show=completed/);
	await expect(page.getByTestId('run-row').first()).toHaveAttribute('data-status', 'completed');
});

test('filtered Activity views receive live transitions via run.changed SSE (P0-20)', async ({
	page
}) => {
	const m = loadManifest();

	// Failed view receives failed run only when it fails.
	await open(page, '/s/finance/activity?show=failed');
	await waitForRouteReady(page, page.getByTestId('activity-filters'));
	await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.spaces.finance}`);

	const runId1 = await startRun(m.workflows.controllable, {
		invoice: `INV-AF1-${Date.now().toString(36)}`,
		slot: 'a'
	});
	await waitForDecisionForRun(runId1);
	await expect(page.locator(`[data-testid="run-row"][data-run="${runId1}"]`)).toHaveCount(0);
	await advanceControllableRun(runId1, 'fail');
	await expect(page.locator(`[data-testid="run-row"][data-run="${runId1}"]`)).toHaveAttribute(
		'data-status',
		'failed',
		{ timeout: 15_000 }
	);

	// Finished view receives newly finished run live.
	await page.goto('/s/finance/activity?show=completed');
	await waitForRouteReady(page, page.getByTestId('activity-filters'));
	await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.spaces.finance}`);

	const runId2 = await startRun(m.workflows.controllable, {
		invoice: `INV-AF2-${Date.now().toString(36)}`,
		slot: 'b'
	});
	await waitForDecisionForRun(runId2);
	await expect(page.locator(`[data-testid="run-row"][data-run="${runId2}"]`)).toHaveCount(0);
	await advanceControllableRun(runId2, 'ok');
	await expect(page.locator(`[data-testid="run-row"][data-run="${runId2}"]`)).toHaveAttribute(
		'data-status',
		'completed',
		{ timeout: 15_000 }
	);

	// Waiting view receives newly created waiting decision run live.
	await page.goto('/activity?show=suspended');
	await waitForRouteReady(page, page.getByTestId('run-row'));
	await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.topSpaceId}`);

	const runId3 = await startRun(m.workflows.approval, {
		vendor: 'ActivityFilter Live',
		amount: 210,
		slot: 'd',
		question: 'Approve ActivityFilter Live?'
	});
	const d3 = await waitForDecisionForRun(runId3);
	try {
		await expect(page.locator(`[data-testid="run-row"][data-run="${runId3}"]`)).toBeVisible({
			timeout: 15_000
		});
	} finally {
		await answerDecision(d3, { decision: 'approve' }).catch(() => undefined);
	}
});

test('paused run semantics, cut Activity, and 50-row Show more paging', async ({ page }) => {
	const m = loadManifest();

	// Paused run appears in Waiting and opens /runs/:id from All.
	const slowRunId = await startRun(m.workflows.slow, { warehouse: 'PauseCheck' });
	try {
		await waitForRunStatus(slowRunId, ['running', 'suspended']);
		await open(page, '/s/operations/activity?show=suspended');
		await waitForRouteReady(page, page.getByTestId('activity-filters'));
		await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.spaces.operations}`);

		await apiFetch(
			'POST',
			`/api/runtime/workflows/instances/${encodeURIComponent(slowRunId)}/pause`,
			{}
		);
		await waitForRunStatus(slowRunId, 'paused');

		await page.goto('/s/operations/activity');
		const pausedRow = page.locator(`[data-testid="run-row"][data-run="${slowRunId}"]`);
		await expect(pausedRow).toHaveAttribute('data-status', 'paused');
		await expect(pausedRow).toContainText('Paused');
		await pausedRow.locator('td').nth(3).click();
		await expect(page).toHaveURL(`/runs/${slowRunId}`);
	} finally {
		await apiFetch(
			'POST',
			`/api/runtime/workflows/instances/${encodeURIComponent(slowRunId)}/stop`,
			{}
		).catch(() => undefined);
	}

	// Cut Activity copy and empty-state phrasing across ranges.
	await page.goto('/s/marketing/activity?region=dach');
	await waitForRouteReady(page, page.getByTestId('activity-filters'));
	await expect(page.getByText('Every run tagged Marketing and DACH.')).toBeVisible();
	await page.getByTestId('run-search').fill('no-such-run-xyz');
	await page.getByTestId('range').selectOption('yesterday');
	await expect(page.getByTestId('activity-empty')).toHaveText('No runs like that yesterday.');
	await page.getByTestId('range').selectOption('7d');
	await expect(page.getByTestId('activity-empty')).toHaveText(
		'No runs like that in the last 7 days.'
	);

	// 50-row paging Show more via native page.route (without executing 55 real workflows).
	const makeRows = (start: number, count: number) =>
		Array.from({ length: count }, (_, idx) => ({
			id: `00000000-0000-4000-8000-${String(start + idx).padStart(12, '0')}`,
			workflowId: m.workflows.pass,
			workflowName: 'Publish campaign update',
			spaceId: m.spaces.content,
			spacePath: 'Marketing › Content',
			startedBy: 'Manual',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null
		}));

	await page.route('**/api/runtime/executions?*', async (route) => {
		const u = new URL(route.request().url());
		const reqSize = Number(u.searchParams.get('size') ?? '50');
		const content = makeRows(1, Math.min(reqSize, 55));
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
					totalElements: 55,
					totalPages: content.length < 55 ? 2 : 1,
					first: true,
					last: content.length >= 55,
					numberOfElements: content.length
				}
			})
		});
	});

	await page.goto('/activity?range=7d');
	await waitForRouteReady(page, page.getByTestId('run-row'));
	await expect(page.getByTestId('run-row')).toHaveCount(50);
	await page.getByRole('button', { name: 'Show more' }).click();
	await expect(page.getByTestId('run-row')).toHaveCount(55);
	await page.unroute('**/api/runtime/executions?*');
});
