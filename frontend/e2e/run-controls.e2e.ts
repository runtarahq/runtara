import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	releaseSerialLock,
	reload,
	routePermissions,
	startRun,
	waitForRunStatus,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test('pause, resume and stop a real run in progress', async ({ page }) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.slow, { warehouse: 'Berlin-North' });
	await waitForRunStatus(runId, ['running', 'suspended']);

	await open(page, `/runs/${runId}`);
	await waitForRouteReady(page, page.getByTestId('run-detail'));

	await page.getByTestId('pause').click();
	await expect(page.getByTestId('confirm-text')).toHaveText(
		'It stops before its next step and keeps everything it has done. Resume carries on from there.'
	);
	await page.getByTestId('confirm').click();
	await expect(page.getByTestId('run-status')).toHaveText('Paused', { timeout: 15_000 });
	await expect(page.getByTestId('wait-reason')).toHaveText('Paused by a person');
	await expect(page.getByTestId('run-explanation')).toHaveText(
		'Paused before its next step. Resume carries on from there.'
	);

	await page.getByTestId('resume').click();
	await expect(page.getByTestId('run-status')).toHaveText(/Running|Waiting/, { timeout: 15_000 });

	await page.getByTestId('stop').click();
	await expect(page.getByTestId('confirm-text')).toHaveText(
		'Steps that already ran are not undone, and a stopped run cannot be resumed.'
	);
	await page.getByTestId('confirm').click();
	await expect(page.getByTestId('run-status')).toHaveText('Stopped', { timeout: 15_000 });
	await expect(page.getByTestId('end-reason')).toHaveText('Stopped by a person');
	await expect(page.getByTestId('pause')).toHaveCount(0);
});

test('run again from the start warns about side effects first', async ({ page }) => {
	const m = loadManifest();
	await open(page, `/runs/${m.runs.failedId}`);
	await page.getByTestId('run-again').click();
	await expect(page.getByTestId('confirm-text')).toHaveText(
		'Every step runs again, including steps that send messages, write to other apps or move money. The new run starts with the same data.'
	);
	await page.getByRole('button', { name: 'Cancel' }).click();
	await expect(page).toHaveURL(new RegExp(`/runs/${m.runs.failedId}`));
	await page.getByTestId('run-again').click();
	await page.getByTestId('confirm').click();
	await expect(page).not.toHaveURL(new RegExp(`/runs/${m.runs.failedId}`));
	await expect(page.getByTestId('run-detail')).toBeVisible();
});

test('details, published state, child runs and the parent', async ({ page }) => {
	const m = loadManifest();
	await open(page, `/runs/${m.runs.failedId}`);
	await expect(page.getByTestId('run-status')).toHaveText(/Failed/);
	await expect(page.getByTestId('run-state')).toContainText('SKU-4410');
	await expect(page.getByTestId('run-state')).toContainText('reordering');

	await page.goto(`/runs/${m.runs.parentId}`);
	await expect(page.getByTestId('run-children')).toContainText(m.runs.childId);
	await page.getByTestId('run-children').getByRole('link', { name: m.runs.childId }).click();
	await expect(page.getByTestId('parent-run')).toHaveText(m.runs.parentId);
});

test('a waiting run points to its question', async ({ page }) => {
	const m = loadManifest();
	const runId = m.runs.approvalRunIds[0];
	await open(page, `/runs/${runId}`);
	await expect(page.getByTestId('run-status')).toHaveText(/Waiting/);
	await page.getByTestId('answer').click();
	await expect(page).toHaveURL(/\/waiting\?d=/);
});

test('Escape closes Pause, Stop, and Run-again dialogs and permits reopening (P0-15)', async ({
	page
}) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.slow, { warehouse: 'Munich' });
	try {
		await open(page, `/runs/${runId}`);
		await waitForRouteReady(page, page.getByTestId('run-detail'));

		// Pause dialog: Escape -> hidden -> reopen works cleanly.
		await page.getByTestId('pause').click();
		const pauseDialog = page.getByRole('dialog', { name: 'Pause this run?' });
		await expect(pauseDialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(pauseDialog).toHaveCount(0);
		await page.getByTestId('pause').click();
		await expect(pauseDialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(pauseDialog).toHaveCount(0);

		// Stop dialog: Escape -> hidden -> reopen works cleanly.
		await page.getByTestId('stop').click();
		const stopDialog = page.getByRole('dialog', { name: 'Stop this run?' });
		await expect(stopDialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(stopDialog).toHaveCount(0);
		await page.getByTestId('stop').click();
		await expect(stopDialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(stopDialog).toHaveCount(0);

		// Run again dialog on failed run: Escape -> hidden -> reopen works cleanly.
		await page.goto(`/runs/${m.runs.failedId}`);
		await waitForRouteReady(page, page.getByTestId('run-detail'));
		await page.getByTestId('run-again').click();
		const againDialog = page.getByRole('dialog', { name: 'Run again from the start?' });
		await expect(againDialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(againDialog).toHaveCount(0);
		await page.getByTestId('run-again').click();
		await expect(againDialog).toBeVisible();
	} finally {
		await fetch(`${m.apiBaseUrl}/api/runtime/workflows/instances/${runId}/stop`, {
			method: 'POST'
		}).catch(() => undefined);
	}
});

test('mid-step pause notice shows while running and clears when paused (P0-17)', async ({
	page
}) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.slow, { warehouse: 'Hamburg' });
	try {
		await open(page, `/runs/${runId}`);
		await waitForRouteReady(page, page.getByTestId('run-detail'));

		// Simulate backend returning outcome: 'requested' while run is still running mid-step.
		await interceptApiStatus(
			page,
			'/pause',
			200,
			{ success: true, data: { outcome: 'requested' } },
			'POST'
		);
		await page.getByTestId('pause').click();
		await page.getByTestId('confirm').click();
		await expect(page.getByTestId('pause-requested')).toHaveText('It pauses before its next step.');

		// Real pause transitions to Paused and clears the pending notice.
		await clearApiIntercepts(page);
		await page.getByTestId('pause').click();
		await page.getByTestId('confirm').click();
		await expect(page.getByTestId('run-status')).toHaveText('Paused', { timeout: 15_000 });
		await expect(page.getByTestId('pause-requested')).toHaveCount(0);
		await expect(page.getByTestId('run-explanation')).toHaveText(
			'Paused before its next step. Resume carries on from there.'
		);
	} finally {
		await fetch(`${m.apiBaseUrl}/api/runtime/workflows/instances/${runId}/stop`, {
			method: 'POST'
		}).catch(() => undefined);
	}
});

test('viewer hides Answer it (mayRun, P1-13), Details Copy copies ID, empty state and stop error', async ({
	page,
	context,
	browserName
}) => {
	const m = loadManifest();
	if (browserName === 'chromium') {
		await context.grantPermissions(['clipboard-read', 'clipboard-write']);
	}

	const waitingRunId = m.runs.approvalRunIds[0];
	await open(page, `/runs/${waitingRunId}`);
	await waitForRouteReady(page, page.getByTestId('run-detail'));
	await expect(page.getByTestId('answer')).toBeVisible();

	// Viewer hides Answer it, Pause, and Stop on waiting run.
	await routePermissions(page, 'viewer');
	await reload(page);
	await waitForRouteReady(page, page.getByTestId('run-detail'));
	await expect(page.getByTestId('answer')).toHaveCount(0);
	await expect(page.getByTestId('pause')).toHaveCount(0);
	await expect(page.getByTestId('stop')).toHaveCount(0);

	// Viewer also hides Retry and Run again on failed run, while Copy button works.
	await page.goto(`/runs/${m.runs.failedId}`);
	await waitForRouteReady(page, page.getByTestId('run-detail'));
	await expect(page.getByTestId('retry')).toHaveCount(0);
	await expect(page.getByTestId('run-again')).toHaveCount(0);

	await page.getByTestId('copy-run-id').click();
	await expect(page.getByTestId('copy-run-id')).toHaveText('Copied');
	if (browserName === 'chromium') {
		const copied = await page.evaluate(() => navigator.clipboard.readText());
		expect(copied).toBe(m.runs.failedId);
	}

	// Restore owner, check empty run-state on a fresh running run and stop error alert.
	await clearApiIntercepts(page);
	const freshRun = await startRun(m.workflows.slow, { warehouse: 'Cologne' });
	try {
		await page.goto(`/runs/${freshRun}`);
		await waitForRouteReady(page, page.getByTestId('run-detail'));
		await expect(page.getByTestId('run-state')).toContainText('This run has published no state.');

		await interceptApiStatus(
			page,
			'/stop',
			500,
			{ success: false, error: 'internal', message: 'Could not stop the run.' },
			'POST'
		);
		await page.getByTestId('stop').click();
		await page.getByTestId('confirm').click();
		await expect(page.getByRole('alert')).toHaveText('Could not stop the run.');
	} finally {
		await clearApiIntercepts(page);
		await fetch(`${m.apiBaseUrl}/api/runtime/workflows/instances/${freshRun}/stop`, {
			method: 'POST'
		}).catch(() => undefined);
	}
});
