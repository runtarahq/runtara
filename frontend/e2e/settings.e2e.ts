import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	open,
	releaseSerialLock,
	reload,
	routePermissions
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test.afterEach(async () => {
	// Always restore the seeded Acme workspace metadata so subsequent specs see a clean workspace.
	await apiFetch('PATCH', '/api/runtime/workspace', {
		name: 'Acme',
		description: 'Outdoor gear retailer',
		timeZone: 'Europe/Berlin'
	}).catch(() => undefined);
});

test.describe('Baseline', () => {
	test('rename the workspace and change its time zone', async ({ page }) => {
		await open(page, '/settings');
		await expect(page.getByTestId('save-workspace')).toBeDisabled();
		await page.getByTestId('workspace-name').fill('Acme GmbH');
		await page.getByTestId('time-zone').fill('Europe/Lisbon');
		await page.getByTestId('save-workspace').click();
		await expect(page.getByTestId('saved')).toHaveText('Saved.');
		await page.goto('/');
		await expect(page.getByTestId('space-heading')).toHaveText('Acme GmbH');
	});

	test('make an API key, see it once, copy it, and revoke it', async ({
		page,
		context,
		browserName
	}) => {
		if (browserName === 'chromium') {
			await context.grantPermissions(['clipboard-read', 'clipboard-write']);
		}
		const keyLabel = `Billing export ${Date.now().toString(36)}`;
		await open(page, '/settings');
		const before = await page.getByTestId('api-key').count();
		expect(before).toBeGreaterThanOrEqual(2);

		await page.getByTestId('key-name').fill(keyLabel);
		await page.getByTestId('make-key').click();
		await expect(page.getByTestId('new-key')).toContainText(`${keyLabel} is ready`);
		await expect(page.getByTestId('new-key-value')).toHaveText(/^rt_/);
		await page.getByTestId('new-key').getByRole('button', { name: 'Copy' }).click();
		await expect(page.getByTestId('new-key').getByRole('button', { name: 'Copied' })).toBeVisible();
		await expect(page.getByTestId('api-key')).toHaveCount(before + 1);
		await page.getByRole('button', { name: 'Done' }).click();
		await expect(page.getByTestId('new-key')).toHaveCount(0);

		await page
			.getByTestId('api-key')
			.filter({ hasText: keyLabel })
			.getByTestId('revoke-key')
			.click();
		await expect(page.getByTestId('confirm-text')).toContainText(
			'Anything using it stops working at once.'
		);
		await page.getByTestId('confirm').click();
		await expect(page.getByTestId('api-key')).toHaveCount(before);
	});

	test('local auth mode shows active local operator and hides email invitations on /settings/members', async ({
		page
	}) => {
		await open(page, '/settings/members');
		await expect(page.getByRole('heading', { name: 'Your team' })).toBeVisible();
		await expect(page.getByTestId('invite-unavailable-local')).toBeVisible();
		await expect(page.getByTestId('invite-emails')).toHaveCount(0);
		await expect(page.getByTestId('team')).toContainText('Local User');
	});

	test('a read-only role sees settings and the team but changes nothing', async ({ page }) => {
		await routePermissions(page, 'viewer');
		await open(page, '/settings');
		await expect(page.getByText('You can see these settings but not change them.')).toBeVisible();
		await expect(page.getByTestId('workspace-name')).toBeDisabled();
		await expect(page.getByTestId('save-workspace')).toHaveCount(0);
		await expect(page.getByTestId('make-key')).toBeVisible();
		await expect(page.getByTestId('keys-admin-only')).toHaveCount(0);

		await page.goto('/settings/members');
		await expect(page.getByTestId('invite')).toHaveCount(0);
		await expect(page.getByRole('heading', { name: 'Your team' })).toBeVisible();
	});

	test('ProfileMenu Settings link, 28px page-heading on Settings & Your team, and Workspace.description persistence', async ({
		page
	}) => {
		await open(page, '/');
		await page.getByTestId('avatar').click();
		await expect(page.getByTestId('profile-menu')).toBeVisible();
		await page.getByTestId('settings-link').click();
		await expect(page).toHaveURL('/settings');

		const settingsHeading = page.getByRole('heading', { name: 'Settings' });
		await expect(settingsHeading).toBeVisible();
		expect(await settingsHeading.evaluate((el) => getComputedStyle(el).fontSize)).toBe('28px');

		await expect(page.getByTestId('workspace-description')).toHaveValue('Outdoor gear retailer');
		await page.getByTestId('workspace-name').fill('Nordic Gear');
		await expect(page.getByText('What Nordic Gear does')).toBeVisible();
		await page.getByTestId('workspace-description').fill('We build outdoor gear.');
		await page.getByTestId('save-workspace').click();
		await expect(page.getByTestId('saved')).toHaveText('Saved.');

		await reload(page);
		await expect(page.getByTestId('workspace-name')).toHaveValue('Nordic Gear');
		await expect(page.getByTestId('workspace-description')).toHaveValue('We build outdoor gear.');

		await page.goto('/settings/members');
		const teamHeading = page.getByRole('heading', { name: 'Your team' });
		await expect(teamHeading).toBeVisible();
		expect(await teamHeading.evaluate((el) => getComputedStyle(el).fontSize)).toBe('28px');
		await expect(
			page.getByTestId('breadcrumb').getByRole('link', { name: 'Settings' })
		).toHaveAttribute('href', '/settings');
	});

	test('TeamView shows role help copy when invitations are supported (OIDC mode)', async ({
		page
	}) => {
		await interceptApiStatus(
			page,
			'/api/runtime/me',
			200,
			{
				org_id: 'e2e',
				user_id: 'u_owner',
				email: 'owner@acme.example',
				name: 'Owner',
				role: 'owner',
				scope: 'full',
				auth_provider: 'oidc',
				invitations_supported: true,
				permissions: {}
			},
			'GET'
		);
		await interceptApiStatus(
			page,
			'/api/runtime/people',
			200,
			{
				members: [],
				invitations: [],
				authMode: 'oidc',
				invitationsSupported: true
			},
			'GET'
		);
		await open(page, '/settings');
		await page.getByTestId('open-team').click();
		await expect(page).toHaveURL('/settings/members');

		await page.getByTestId('invite-role').selectOption('member');
		await expect(page.getByText('Builds, runs and answers.')).toBeVisible();
		await page.getByTestId('invite-role').selectOption('viewer');
		await expect(page.getByText('Sees everything, changes nothing.')).toBeVisible();
		await page.getByTestId('invite-role').selectOption('admin');
		await expect(page.getByText('Everything, including people and keys.')).toBeVisible();
		await page.getByTestId('invite-role').selectOption('owner');
		await expect(page.getByText('Everything, and the workspace itself.')).toBeVisible();
		await clearApiIntercepts(page);
	});

	test('clearing Workspace Name keeps input empty, disables Save, and 422 invalid_time_zone shows alert', async ({
		page
	}) => {
		await open(page, '/settings');
		await page.getByTestId('workspace-name').fill('');
		await expect(page.getByTestId('workspace-name')).toHaveValue('');
		await expect(page.getByTestId('save-workspace')).toBeDisabled();

		await page.getByTestId('workspace-name').fill('Acme');
		await page.getByTestId('time-zone').fill('Europe/London');
		await interceptApiStatus(
			page,
			'/api/runtime/workspace',
			422,
			{ success: false, error: 'invalid_time_zone', message: 'That is not a time zone.' },
			'PATCH'
		);
		await page.getByTestId('save-workspace').click();
		await expect(page.getByTestId('settings-workspace').getByRole('alert')).toHaveText(
			'That is not a time zone.'
		);
		await clearApiIntercepts(page);
	});

	test('Revoke API key dialog supports Escape + reopen cleanly without revoking', async ({
		page
	}) => {
		await open(page, '/settings');
		const before = await page.getByTestId('api-key').count();
		const row = page.getByTestId('api-key').filter({ hasText: 'Staging CI key' });
		await row.getByTestId('revoke-key').click();
		const dialog = page.getByRole('dialog', { name: 'Revoke Staging CI key?' });
		await expect(dialog).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		await expect(page.getByTestId('api-key')).toHaveCount(before);

		await row.getByTestId('revoke-key').click();
		await expect(dialog).toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
		await expect(page.getByTestId('api-key')).toHaveCount(before);
	});

	test('permissions enforcement off (role: null, permissions: {}) keeps Settings & Team editable', async ({
		page
	}) => {
		await interceptApiStatus(
			page,
			'/api/runtime/me',
			200,
			{
				org_id: 'e2e',
				user_id: 'local',
				email: null,
				name: 'Local User',
				role: null,
				scope: 'full',
				permissions: {}
			},
			'GET'
		);
		await interceptApiStatus(
			page,
			'/api/runtime/people',
			200,
			{
				members: [],
				invitations: [],
				authMode: 'oidc',
				invitationsSupported: true
			},
			'GET'
		);
		await open(page, '/settings');
		await expect(page.getByText('You can see these settings but not change them.')).toHaveCount(0);
		await expect(page.getByTestId('workspace-name')).toBeEnabled();
		await expect(page.getByTestId('make-key')).toBeVisible();
		await expect(page.getByTestId('open-team')).toHaveText('Invite people');

		await page.goto('/settings/members');
		await expect(page.getByTestId('invite')).toBeVisible();
		await expect(page.getByTestId('send-invites')).toBeVisible();
		await clearApiIntercepts(page);
	});
});

test('UTC can always be picked again, an unknown zone or an empty name is said, and leaving unsaved asks', async ({
	page
}) => {
	await open(page, '/settings');
	const zone = page.getByTestId('time-zone');
	await zone.fill('Europe/Lisbon');
	await page.getByTestId('save-workspace').click();
	await expect(page.getByTestId('saved')).toHaveText('Saved.');
	await zone.fill('UTC');
	await expect(page.getByTestId('save-workspace')).toBeEnabled();
	await zone.fill('Mars/Olympus');
	await expect(page.getByText('Pick a time zone from the list')).toBeVisible();
	await expect(page.getByTestId('save-workspace')).toBeDisabled();
	await zone.fill('UTC');
	await page.getByTestId('workspace-name').fill('');
	await expect(page.getByTestId('name-problem')).toHaveText('Give the workspace a name.');
	await page.getByTestId('workspace-name').fill('Acme Two');
	await page.getByTestId('open-team').click();
	await expect(page.getByTestId('unsaved-settings')).toBeVisible();
	await page.getByTestId('leave-unsaved').click();
	await expect(page).toHaveURL('/settings/members');
});
