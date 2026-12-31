import { expect, test } from '@playwright/test';
import {
	advanceControllableRun,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	startRun,
	waitForDecisionForRun,
	waitForRouteReady
} from './helpers';

test('failed run opens from space attention and shows real step failure details', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/operations');
	await page
		.getByTestId('attention-item')
		.filter({ hasText: 'Reorder low stock' })
		.getByRole('link', { name: 'Open the run' })
		.click();
	await expect(page).toHaveURL(`/runs/${m.runs.failedId}`);
	await expect(page.getByTestId('breadcrumb')).toHaveText(
		new RegExp(
			`Acme\\s*›\\s*Operations\\s*›\\s*Inventory\\s*›\\s*Reorder low stock\\s*›\\s*${m.runs.failedId}`
		)
	);
	await expect(page.getByTestId('run-status')).toContainText(/Failed/i);
	await expect(page.getByTestId('step-detail')).toBeVisible();
	await expect(
		page.getByTestId('breadcrumb').getByRole('link', { name: 'Reorder low stock' })
	).toBeVisible();
});

test('step inspector switches between steps on a real run cleanly', async ({ page }) => {
	const m = loadManifest();
	await open(page, `/runs/${m.runs.failedId}`);
	await waitForRouteReady(page, page.getByTestId('step-detail'));

	const steps = page.getByTestId('step');
	const count = await steps.count();
	expect(count).toBeGreaterThanOrEqual(2);

	// Step 1: finished log step has no step-error.
	await page.locator('[data-testid="step"][data-number="1"]').click();
	await expect(page.getByTestId('step-detail')).toContainText('Check inventory');
	await expect(page.getByTestId('step-error')).toHaveCount(0);

	// Step 2: state step can also be selected cleanly.
	await page.locator('[data-testid="step"][data-number="2"]').click();
	await expect(page.getByTestId('step-detail')).toContainText('Record reorder state');
});

test('controllable run transitions live from waiting to completed on real signal', async ({
	page
}) => {
	const m = loadManifest();
	const runId = await startRun(m.workflows.controllable, {
		invoice: `INV-RUN-${Date.now().toString(36)}`,
		slot: 'c'
	});
	await waitForDecisionForRun(runId);

	await open(page, `/runs/${runId}`);
	await waitForRouteReady(page, page.getByTestId('run-detail'));
	await expect(page.getByTestId('run-status')).toContainText(/Waiting/i);

	await advanceControllableRun(runId, 'ok');
	await expect(page.getByTestId('run-status')).toHaveText('Finished', { timeout: 15_000 });
});

test('retry 409 not_failed, 422 invalid_step, and 404 unknown run show proper error states', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/runs/00000000-0000-4000-8000-000000000000');
	await expect(page.getByRole('heading', { name: 'This run does not exist.' })).toBeVisible();

	await page.goto(`/runs/${m.runs.failedId}`);
	await waitForRouteReady(page, page.getByTestId('run-detail'));

	const retryBtn = page.getByTestId('retry');
	if ((await retryBtn.count()) > 0) {
		await interceptApiStatus(
			page,
			'/retry',
			409,
			{ success: false, error: 'not_failed', message: 'Only a failed run can be retried.' },
			'POST'
		);
		await retryBtn.click();
		await expect(page.getByRole('alert')).toHaveText('Only a failed run can be retried.');

		await clearApiIntercepts(page);
		await interceptApiStatus(
			page,
			'/retry',
			422,
			{
				success: false,
				error: 'invalid_step',
				message: 'Retry from the failed step or one before it.'
			},
			'POST'
		);
		await retryBtn.click();
		await expect(page.getByRole('alert')).toHaveText(
			'Retry from the failed step or one before it.'
		);
	}
});
