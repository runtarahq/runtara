import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	openNewSpace,
	releaseSerialLock
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test.describe('Baseline', () => {
	test('an area that cannot load says so and recovers on Try again', async ({ page }) => {
		await open(page, '/');
		await expect(page.locator('[data-testid="space-card"][data-space="Marketing"]')).toBeVisible();
		await interceptApiStatus(page, '/overview', 500);
		await page.locator('[data-testid="space-card"][data-space="Marketing"]').click();
		await expect(page.getByTestId('load-error')).toHaveText(
			/This space could not be loaded right now\./
		);
		await clearApiIntercepts(page);
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByTestId('load-error')).toHaveCount(0);
		await expect(page.getByTestId('space-heading')).toHaveText('Marketing');
	});

	test('409 duplicate_name and name_is_other_space show errors in CreateSpaceDialog', async ({
		page
	}) => {
		await open(page, '/');
		const dialog = await openNewSpace(page);
		await dialog.getByTestId('space-name').fill('Partnerships');
		await interceptApiStatus(
			page,
			'/api/runtime/spaces',
			409,
			{
				success: false,
				error: 'duplicate_name',
				message: 'There is already a space called Partnerships here.'
			},
			'POST'
		);
		await dialog.getByTestId('create-space').click();
		await expect(dialog.getByTestId('space-check')).toHaveText(
			'There is already a space called Partnerships here.'
		);
		await expect(dialog).toBeVisible();

		await clearApiIntercepts(page);
		await dialog.getByRole('radio', { name: 'Region' }).click();
		await dialog.getByTestId('space-name').fill('LATAM');
		await interceptApiStatus(
			page,
			'/api/runtime/spaces',
			409,
			{
				success: false,
				error: 'name_is_other_space',
				message: 'There is already a space called LATAM.'
			},
			'POST'
		);
		await dialog.getByTestId('create-space').click();
		await expect(dialog.getByTestId('space-check')).toHaveText(
			'There is already a space called LATAM.'
		);
		await expect(dialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(dialog).toBeHidden();
	});

	test('422 invalid_name and invalid_icon validations across CreateSpaceDialog, SettingsView, and IconPicker', async ({
		page
	}) => {
		await open(page, '/');
		const dialog = await openNewSpace(page);
		await dialog.getByTestId('space-name').fill('Brand Ops');
		await interceptApiStatus(
			page,
			'/api/runtime/spaces',
			422,
			{ success: false, error: 'invalid_name', message: 'Give the space a name.' },
			'POST'
		);
		await dialog.getByTestId('create-space').click();
		await expect(dialog.getByTestId('space-check')).toHaveText('Give the space a name.');

		await clearApiIntercepts(page);
		await interceptApiStatus(
			page,
			'/api/runtime/spaces',
			422,
			{ success: false, error: 'invalid_icon', message: 'An icon is one emoji.' },
			'POST'
		);
		await dialog.getByTestId('create-space').click();
		await expect(dialog.getByTestId('space-check')).toHaveText('An icon is one emoji.');
		await page.keyboard.press('Escape');

		await open(page, '/settings');
		await expect(page.getByTestId('workspace-name')).toHaveValue('Acme');
		await page.getByTestId('workspace-name').fill('Acme 2');
		await interceptApiStatus(
			page,
			'/api/runtime/workspace',
			422,
			{ success: false, error: 'invalid_name', message: 'Give the workspace a name.' },
			'PATCH'
		);
		await page.getByTestId('save-workspace').click();
		await expect(page.getByTestId('settings-workspace').getByRole('alert')).toHaveText(
			'Give the workspace a name.'
		);

		await clearApiIntercepts(page);
		await page.getByTestId('key-name').fill('Shop backend');
		await interceptApiStatus(
			page,
			'/api/runtime/api-keys',
			422,
			{ error: 'invalid_name', message: 'Give the key a name.' },
			'POST'
		);
		await page.getByTestId('make-key').click();
		await expect(page.getByTestId('settings-keys').getByRole('alert')).toHaveText(
			'Give the key a name.'
		);

		await clearApiIntercepts(page);
		await open(page, '/s/marketing');
		await page.getByTestId('icon-button').click();
		const picker = page.getByTestId('icon-picker');
		await expect(picker).toBeVisible();
		await picker.getByTestId('icon-input').fill('abc');
		await expect(picker.getByRole('alert')).toHaveText('An icon is one emoji.');
		await expect(picker.getByRole('button', { name: 'Use', exact: true })).toBeDisabled();

		await picker.getByTestId('icon-input').fill('');
		await interceptApiStatus(
			page,
			'/api/runtime/spaces/',
			422,
			{ success: false, error: 'invalid_icon', message: 'An icon is one emoji.' },
			'PATCH'
		);
		await picker.getByRole('button').first().click();
		await expect(page.getByTestId('notice')).toContainText('The icon was not changed');
	});

	test('422 INPUT_INVALID_PAYLOAD on WaitingView submit shows alert', async ({ page }) => {
		await open(page, '/waiting?everyone=1');
		await expect(page.getByTestId('decision-question')).toBeVisible();
		const send = page.getByTestId('send-answer');
		if (await send.isDisabled()) {
			await page.getByTestId('option').first().click();
		}
		await interceptApiStatus(
			page,
			'/submit',
			422,
			{
				success: false,
				error: 'INPUT_INVALID_PAYLOAD',
				message: 'Pick one of the answers.'
			},
			'POST'
		);
		await send.click();
		await expect(page.getByTestId('decision').getByRole('alert')).toHaveText(
			'Pick one of the answers.'
		);
	});

	test('404 item and run routes render missing states', async ({ page }) => {
		await open(page, '/connections/00000000-0000-4000-8000-000000000000');
		await expect(page.getByTestId('item-missing')).toBeVisible();
		await expect(page.getByRole('heading', { name: 'This connection is not here.' })).toBeVisible();
		await expect(page.getByText('It may have been deleted, or the link is wrong.')).toBeVisible();
		await expect(page.getByRole('link', { name: 'All connections in Library' })).toHaveAttribute(
			'href',
			'/library/connections'
		);

		await open(page, '/runs/00000000-0000-4000-8000-000000000000');
		await expect(page.getByRole('heading', { name: 'This run does not exist.' })).toBeVisible();
		await expect(
			page.getByText('It may be older than what is kept, or the link is wrong.')
		).toBeVisible();
	});

	test('LoadError and Try again recovery across all 7 areas', async ({ page }) => {
		const m = loadManifest();
		const areas: Array<{
			path: string;
			urlPart: string;
			scope?: 'settings-people' | 'settings-keys';
			expectedError: string;
			ready: () => ReturnType<typeof page.getByTestId>;
		}> = [
			{
				path: '/activity',
				urlPart: '/api/runtime/executions',
				expectedError: 'Activity could not be loaded right now.',
				ready: () => page.getByTestId('activity-table')
			},
			{
				path: '/library/workflows',
				urlPart: '/api/runtime/workflows',
				expectedError: 'This list could not be loaded right now.',
				ready: () => page.getByTestId('library-table')
			},
			{
				path: `/runs/${m.runs.failedId}`,
				urlPart: `/api/runtime/workflows/instances/${m.runs.failedId}`,
				expectedError: 'This run could not be loaded right now.',
				ready: () => page.getByTestId('run-detail')
			},
			{
				path: '/waiting?everyone=1',
				urlPart: '/api/runtime/operations/requests/query',
				expectedError: 'The inbox could not be loaded right now.',
				ready: () => page.getByTestId('inbox-row')
			},
			{
				path: '/settings',
				urlPart: '/api/runtime/people',
				scope: 'settings-people',
				expectedError: 'The people in this workspace could not be loaded right now.',
				ready: () => page.getByTestId('settings-people')
			},
			{
				path: '/settings',
				urlPart: '/api/runtime/api-keys',
				scope: 'settings-keys',
				expectedError: 'API keys could not be loaded right now.',
				ready: () => page.getByTestId('api-key')
			},
			{
				path: '/settings/members',
				urlPart: '/api/runtime/people',
				expectedError: 'Your team could not be loaded right now.',
				ready: () => page.getByTestId('members')
			},
			{
				path: `/connections/${m.connections.stripe}`,
				urlPart: '/overview',
				expectedError: 'This connection could not be loaded right now.',
				ready: () => page.getByTestId('connection-page')
			},
			{
				path: '/connect',
				urlPart: '/connections/types',
				expectedError: 'The apps could not be loaded right now.',
				ready: () => page.getByTestId('app-picker')
			}
		];

		for (const area of areas) {
			await clearApiIntercepts(page);
			await interceptApiStatus(page, area.urlPart, 500);
			await open(page, area.path);
			const container = area.scope ? page.getByTestId(area.scope) : page.locator('main');
			const err = container.getByTestId('load-error');
			await expect(err).toContainText(area.expectedError);
			await clearApiIntercepts(page);
			await err.getByRole('button', { name: 'Try again' }).click();
			await expect(err).toHaveCount(0);
			await expect(area.ready().first()).toBeVisible();
		}
	});
});

test.describe('M1–M4 targets', () => {
	test('409 INPUT_ALREADY_ANSWERED keeps "Someone answered this already." visible in WaitingView', async ({
		page
	}) => {
		const m = loadManifest();
		const decisionId = m.decisions.openIds[0];
		await open(page, `/waiting?everyone=1&d=${decisionId}`);
		await expect(page.getByTestId('decision-question')).toBeVisible();

		const send = page.getByTestId('send-answer');
		if (await send.isDisabled()) {
			await page.getByTestId('option').first().click();
		}
		await interceptApiStatus(
			page,
			'/submit',
			409,
			{
				success: false,
				error: 'INPUT_ALREADY_ANSWERED',
				message: 'Someone answered this already.'
			},
			'POST'
		);
		await send.click();
		await expect(page.getByTestId('decision').getByRole('alert')).toContainText(
			'Someone answered this already.'
		);
	});

	test('SettingsView clearing Workspace Name retains empty string and disables Save', async ({
		page
	}) => {
		await open(page, '/settings');
		const nameInput = page.getByTestId('workspace-name');
		await expect(nameInput).toHaveValue('Acme');
		await nameInput.fill('');
		await expect(nameInput).toHaveValue('');
		await expect(page.getByTestId('save-workspace')).toBeDisabled();
	});
});
