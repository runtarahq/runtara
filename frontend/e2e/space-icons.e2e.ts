import { expect, test } from '@playwright/test';
import {
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	openNewSpace,
	reload,
	routePermissions,
	waitForRouteReady
} from './helpers';

test('cards show an icon or the letters', async ({ page }) => {
	await open(page, '/');
	const mark = (space: string) =>
		page.locator(`[data-testid="space-card"][data-space="${space}"]`).getByTestId('space-mark');
	await expect(mark('Operations')).toHaveText('📦');
	await expect(mark('Support')).toHaveText('Su');
});

test('pick an icon when creating a space', async ({ page }) => {
	const name = `Partnerships ${Date.now().toString(36)}`;
	await open(page, '/s/sales');
	await openNewSpace(page);
	await page.getByTestId('space-name').fill(name);
	await page.getByRole('dialog', { name: 'New space' }).getByTestId('icon-button').click();
	await page.getByTestId('icon-picker').getByRole('button', { name: '🎯' }).click();
	await page.getByTestId('create-space').click();
	await expect(page.getByTestId('space-heading')).toHaveText(name);
	await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('🎯');

	// Clean up created space so parallel specs stay tidy.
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
});

test('change the icon from the header, type any emoji, or go back to letters', async ({ page }) => {
	const name = `IconTest${Date.now().toString(36)}`;
	const manifest = loadManifest();
	const created = await apiFetch<{ id: string }>('POST', '/api/runtime/spaces', {
		name,
		parentId: manifest.topSpaceId,
		dimensionId: manifest.dimensions.teamId
	});
	const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, '-');
	try {
		await open(page, `/s/${slug}`);
		const header = page.getByTestId('icon-button').getByTestId('space-mark');
		await expect(header).toHaveText('Ic');
		await page.getByTestId('icon-button').click();
		await page.getByTestId('icon-input').fill('ab');
		await expect(page.getByTestId('icon-picker').getByRole('alert')).toHaveText(
			'An icon is one emoji.'
		);
		await page.getByTestId('icon-input').fill('🛟');
		await page.getByTestId('icon-input').press('Enter');
		await expect(header).toHaveText('🛟');

		// Kept, and shown on the card at the top.
		await reload(page);
		await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('🛟');
		await page.goto('/');
		await expect(
			page.locator(`[data-testid="space-card"][data-space="${name}"]`).getByTestId('space-mark')
		).toHaveText('🛟');

		await page.goto(`/s/${slug}`);
		await page.getByTestId('icon-button').click();
		await page.getByTestId('icon-clear').click();
		await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('Ic');
	} finally {
		await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(created.id)}`).catch(
			() => undefined
		);
	}
});

test('a read-only role sees the icon but cannot change it', async ({ page }) => {
	await routePermissions(page, 'viewer');
	await open(page, '/s/operations');
	await expect(page.getByTestId('space-mark').first()).toHaveText('📦');
	await expect(page.getByTestId('icon-button')).toHaveCount(0);
	await clearApiIntercepts(page);
});

test('IconPicker rejects multi-emoji, accepts flag and ZWJ emojis, and persists Use letters instead', async ({
	page
}) => {
	const name = `EmojiTest${Date.now().toString(36)}`;
	const manifest = loadManifest();
	const created = await apiFetch<{ id: string }>('POST', '/api/runtime/spaces', {
		name,
		parentId: manifest.topSpaceId,
		dimensionId: manifest.dimensions.teamId
	});
	const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, '-');
	try {
		await open(page, `/s/${slug}`);
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		const header = page.getByTestId('icon-button').getByTestId('space-mark');
		const picker = page.getByTestId('icon-picker');

		await page.getByTestId('icon-button').click();
		await page.getByTestId('icon-input').fill('🎉🎊');
		await expect(picker.getByRole('alert')).toHaveText('An icon is one emoji.');
		await expect(picker.getByRole('button', { name: 'Use', exact: true })).toBeDisabled();

		await page.getByTestId('icon-input').fill('🇩🇪');
		await expect(picker.getByRole('alert')).toHaveCount(0);
		await picker.getByRole('button', { name: 'Use', exact: true }).click();
		await expect(header).toHaveText('🇩🇪');

		await page.getByTestId('icon-button').click();
		await page.getByTestId('icon-input').fill('👩‍💻');
		await expect(picker.getByRole('alert')).toHaveCount(0);
		await page.getByTestId('icon-input').press('Enter');
		await expect(header).toHaveText('👩‍💻');

		await reload(page);
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('👩‍💻');

		await page.getByTestId('icon-button').click();
		await page.getByTestId('icon-clear').click();
		await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('Em');
		await reload(page);
		await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('Em');
	} finally {
		await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(created.id)}`).catch(
			() => undefined
		);
	}
});

test('failed PATCH reverts space icon and shows error notice', async ({ page }) => {
	const manifest = loadManifest();
	await open(page, '/s/support');
	await waitForRouteReady(page, page.getByTestId('space-heading'));
	await interceptApiStatus(
		page,
		`/api/runtime/spaces/${manifest.spaces.support}`,
		500,
		{ success: false, error: 'server_error', message: 'Failed' },
		'PATCH'
	);

	await page.getByTestId('icon-button').click();
	await page.getByTestId('icon-picker').getByRole('button', { name: '🎯' }).click();
	await expect(page.getByTestId('notice')).toContainText('The icon was not changed');
	await expect(page.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('Su');
});
