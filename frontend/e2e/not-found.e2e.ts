import { expect, test } from '@playwright/test';
import { open } from './helpers';

test('an address that leads nowhere keeps the app around it and offers a way back', async ({
	page
}) => {
	await open(page, '/nope/at/all');
	await expect(
		page.getByRole('heading', { name: 'There is nothing at this address.' })
	).toBeVisible();
	await expect(page.getByTestId('jump')).toBeVisible();
	await page.getByRole('link', { name: 'Go to the overview' }).click();
	await expect(page).toHaveURL('/');
});

test('an unknown Library list says so and links the real ones', async ({ page }) => {
	await open(page, '/library/agents');
	await expect(
		page.getByRole('heading', { name: 'There is no such list in the Library.' })
	).toBeVisible();
	await page.getByRole('link', { name: 'Connections' }).last().click();
	await expect(page).toHaveURL('/library/connections');
});

test('a space that moved is offered where it lives now', async ({ page }) => {
	await open(page, '/s/dach');
	await expect(page.getByRole('heading', { name: 'This space does not exist.' })).toBeVisible();
	await expect(page.getByRole('link', { name: /^Open .*DACH$/ })).toHaveAttribute(
		'href',
		'/s/emea/dach'
	);
	await expect(page.getByRole('link', { name: 'Go to the overview' })).toBeVisible();
});

test('each page names itself in the tab title', async ({ page }) => {
	await open(page, '/s/marketing');
	await expect(page).toHaveTitle(/^Marketing · /);
	await open(page, '/s/marketing/activity');
	await expect(page).toHaveTitle(/^Activity · Marketing · /);
	await open(page, '/library/connections');
	await expect(page).toHaveTitle(/^Library · /);
	await expect(
		page.getByRole('heading', { level: 1, name: 'Library · Connections' })
	).toBeAttached();
	await open(page, '/nope');
	await expect(page).toHaveTitle('Not found · Runtara');
});
