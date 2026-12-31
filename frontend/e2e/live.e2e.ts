import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	advanceControllableRun,
	answerDecision,
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	number,
	open,
	releaseSerialLock,
	restoreLiveStream,
	routeDropLiveStream,
	startRun,
	topicsHeld,
	waitForDecisionForRun,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test('a new run deep in a space shows in visible Activity and transitions to failed in place', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/finance/activity');
	await expect(page.getByTestId('run-row').first()).toBeVisible();
	const before = await number(page, 'a-runs');
	await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.spaces.finance}`);

	const runId = await startRun(m.workflows.controllable, {
		invoice: `INV-LIVE-${Date.now().toString(36)}`,
		slot: 'a'
	});
	const row = page.locator(`[data-testid="run-row"][data-run="${runId}"]`);
	await expect(row).toBeVisible({ timeout: 15_000 });
	await expect(row).toContainText('Process vendor bill');
	await expect.poll(() => number(page, 'a-runs'), { timeout: 15_000 }).toBe(before + 1);

	// Failing the run turns the same row red, in place.
	await advanceControllableRun(runId, 'fail');
	await expect(row).toHaveAttribute('data-status', 'failed', { timeout: 15_000 });
	await expect(row).toContainText('Failed');
});

test('the home: the top numbers and the Finance card both count a run three levels down', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/');
	const finance = page.locator('[data-testid="space-card"][data-space="Finance"]');
	await expect(finance).toBeVisible();
	await expect.poll(() => topicsHeld(page)).toContain(`rollup:${m.spaces.finance}`);
	const top = await number(page, 'n-runs');
	const card = Number(await finance.getByTestId('card-runs').textContent());

	const runId = await startRun(m.workflows.controllable, {
		invoice: `INV-HOME-${Date.now().toString(36)}`,
		slot: 'b'
	});
	await expect.poll(() => number(page, 'n-runs'), { timeout: 15_000 }).toBe(top + 1);
	await expect(finance.getByTestId('card-runs')).toHaveText(String(card + 1), { timeout: 15_000 });

	// A failure increments the workspace failing counter live.
	const failingBefore = await number(page, 'n-failing');
	await advanceControllableRun(runId, 'fail');
	await expect.poll(() => number(page, 'n-failing'), { timeout: 15_000 }).toBe(failingBefore + 1);
});

test('a run transitions live on run detail via real SSE', async ({ page }) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.controllable, {
		invoice: `INV-DETAIL-${Date.now().toString(36)}`,
		slot: 'c'
	});
	await waitForDecisionForRun(runId);

	await open(page, `/runs/${runId}`);
	await expect(page.getByTestId('run-status')).toHaveText(/Waiting/);
	await expect.poll(() => topicsHeld(page)).toContain(`run:${runId}`);

	await advanceControllableRun(runId, 'fail');
	await expect(page.getByTestId('run-status')).toContainText(/Failed/i, { timeout: 15_000 });
});

test('answering a decision updates the Everyone waiting inbox live via real SSE', async ({
	page
}) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.approval, {
		vendor: 'Live SSE Vendor',
		amount: 333,
		slot: 'e',
		question: 'Approve Live SSE Vendor?'
	});
	const decision = await waitForDecisionForRun(runId);

	try {
		await open(page, `/waiting?everyone=1&d=${encodeURIComponent(decision.id)}`);
		await expect(page.getByRole('region', { name: 'The decision' })).toContainText(
			'Approve Live SSE Vendor?'
		);
		await expect(page.getByTestId('inbox-row').first()).toBeVisible();
		const before = await page.getByTestId('inbox-row').count();
		await expect.poll(() => topicsHeld(page)).toContain('decisions:all');

		await answerDecision(decision, { decision: 'approve' });
		await expect(page.getByTestId('inbox-row')).toHaveCount(before - 1, { timeout: 15_000 });
	} finally {
		await answerDecision(decision, { decision: 'approve' }).catch(() => undefined);
	}
});

test('off-screen areas hold no subscriptions', async ({ page }) => {
	const m = loadManifest();
	await page.setViewportSize({ width: 1360, height: 400 });
	await open(page, '/');
	await expect
		.poll(() => topicsHeld(page), { timeout: 15_000 })
		.toContain(`rollup:${m.topSpaceId}`);

	// Visible cards subscribe as they come into view; below-the-fold cards do not.
	await expect
		.poll(
			async () =>
				(await topicsHeld(page)).filter(
					(t) => t.startsWith('rollup:') && t !== `rollup:${m.topSpaceId}`
				).length
		)
		.toBeGreaterThan(0);
	const held = await topicsHeld(page);
	const cardTopics = held.filter((t) => t.startsWith('rollup:') && t !== `rollup:${m.topSpaceId}`);
	expect(cardTopics.length).toBeGreaterThan(0);
	expect(cardTopics.length).toBeLessThan(5);
	expect(
		held.some(
			(t) =>
				(t.startsWith('activity:') && t !== `activity:${m.topSpaceId}`) ||
				t.startsWith('run:') ||
				t.startsWith('start:')
		)
	).toBe(false);

	// Leaving the home drops its topics; the inbox holds only its own.
	await page.goto('/waiting');
	await expect
		.poll(async () => (await topicsHeld(page)).sort(), { timeout: 15_000 })
		.toEqual(['decisions:me', 'waiting-count']);
});

test('a dropped connection shows Reconnecting… then resumes and catches up', async ({ page }) => {
	const m = loadManifest();
	await open(page, '/');
	await expect
		.poll(() => topicsHeld(page), { timeout: 15_000 })
		.toContain(`rollup:${m.topSpaceId}`);
	const before = await number(page, 'n-runs');

	await routeDropLiveStream(page);
	await expect(page.getByTestId('reconnecting')).toHaveText('Reconnecting…', { timeout: 15_000 });

	await startRun(m.workflows.pass, { campaign: 'While Offline' });
	await restoreLiveStream(page);
	await expect(page.getByTestId('reconnecting')).toBeHidden({ timeout: 15_000 });
	await expect
		.poll(() => number(page, 'n-runs'), { timeout: 15_000 })
		.toBeGreaterThanOrEqual(before + 1);
});

test('after a long outage the server forgot us: the page refetches what it shows', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/');
	await expect
		.poll(() => topicsHeld(page), { timeout: 15_000 })
		.toContain(`rollup:${m.topSpaceId}`);
	const before = await number(page, 'n-runs');

	await routeDropLiveStream(page, { forget: true });
	await expect(page.getByTestId('reconnecting')).toBeVisible({ timeout: 15_000 });
	await startRun(m.workflows.pass, { campaign: 'Outage 1' });
	await startRun(m.workflows.pass, { campaign: 'Outage 2' });
	await restoreLiveStream(page);
	await expect(page.getByTestId('reconnecting')).toBeHidden({ timeout: 15_000 });
	await expect
		.poll(() => number(page, 'n-runs'), { timeout: 15_000 })
		.toBeGreaterThanOrEqual(before + 2);
	await expect
		.poll(() => topicsHeld(page), { timeout: 15_000 })
		.toContain(`rollup:${m.topSpaceId}`);
});

test('live space.changed and space.created broadcasts update open views without reload (P2-07)', async ({
	page
}) => {
	const m = loadManifest();
	const tempSpaceName = `EmailLive${Date.now().toString(36)}`;
	let tempSpaceId = '';
	try {
		// Case A: space.changed updates TopBar breadcrumb live on home.
		await open(page, '/');
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		await expect.poll(() => topicsHeld(page)).toContain(`contents:${m.topSpaceId}`);

		await apiFetch('PATCH', '/api/runtime/workspace', { name: 'Acme Live' });
		await expect(page.getByTestId('breadcrumb')).toContainText('Acme Live', { timeout: 15_000 });
		await apiFetch('PATCH', '/api/runtime/workspace', { name: 'Acme' });
		await expect(page.getByTestId('breadcrumb')).toContainText('Acme', { timeout: 15_000 });

		// Case B: space.created updates open space overview live.
		await page.goto('/s/marketing');
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		await expect.poll(() => topicsHeld(page)).toContain(`contents:${m.spaces.marketing}`);
		await expect.poll(() => topicsHeld(page)).toContain(`rollup:${m.spaces.marketing}`);

		const created = await apiFetch<{ id: string }>('POST', '/api/runtime/spaces', {
			name: tempSpaceName,
			parentId: m.spaces.marketing,
			dimensionId: m.dimensions.teamId
		});
		tempSpaceId = created.id;
		await expect(page.getByTestId('subspace-row').filter({ hasText: tempSpaceName })).toBeVisible({
			timeout: 15_000
		});
	} finally {
		await apiFetch('PATCH', '/api/runtime/workspace', { name: 'Acme' }).catch(() => undefined);
		if (tempSpaceId) {
			await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(tempSpaceId)}`).catch(
				() => undefined
			);
		}
	}
});

test('overlapping topics do not double-apply events, and useLive clears stale data on param change + error (P2-06, P2-07)', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/finance');
	await waitForRouteReady(page, page.getByTestId('space-line'));
	await expect.poll(() => topicsHeld(page)).toContain(`rollup:${m.spaces.finance}`);
	await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.spaces.finance}`);

	const lineBefore = (await page.getByTestId('space-line').textContent()) ?? '';
	const matchBefore = /(\d[\d,]*)\s+runs?\s+today/.exec(lineBefore);
	expect(matchBefore).toBeTruthy();
	const runsBefore = Number(matchBefore![1].replace(/,/g, ''));

	await startRun(m.workflows.child, { order_id: 'ORD-OVL' });
	await expect
		.poll(
			async () => {
				const text = (await page.getByTestId('space-line').textContent()) ?? '';
				const match = /(\d[\d,]*)\s+runs?\s+today/.exec(text);
				return match ? Number(match[1].replace(/,/g, '')) : -1;
			},
			{ timeout: 15_000 }
		)
		.toBe(runsBefore + 1);

	// Changing query params during an API error clears stale Library data and shows LoadError (P2-06).
	await page.goto('/library/workflows');
	await waitForRouteReady(page, page.getByTestId('library-table'));

	await interceptApiStatus(page, '/api/runtime/workflows', 500, undefined, 'GET');
	await page.getByRole('radio', { name: 'Needs attention' }).click();
	await expect(page.getByTestId('load-error')).toBeVisible();
	await expect(page.getByTestId('library-table')).toHaveCount(0);

	await clearApiIntercepts(page);
	await page.getByRole('button', { name: 'Try again' }).click();
	await expect(page.getByTestId('library-table')).toBeVisible();
});
