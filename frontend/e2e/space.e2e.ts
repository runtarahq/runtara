import { expect, test } from '@playwright/test';
import {
	answerDecision,
	apiFetch,
	loadManifest,
	open,
	openNewSpace,
	startRun,
	waitForDecisionForRun,
	waitForRouteReady
} from './helpers';

async function deleteSpaceByName(name: string): Promise<void> {
	const res = await apiFetch<{ spaces: Array<{ id: string; name: string }> }>(
		'GET',
		'/api/runtime/spaces'
	);
	const found = res.spaces.find((s) => s.name === name);
	if (found) {
		await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(found.id)}`).catch(
			() => undefined
		);
	}
}

test('creating a space', async ({ page }) => {
	const m = loadManifest();
	const spaceName = `Partnerships ${Date.now().toString(36)}`;
	const slug = spaceName.toLowerCase().replace(/[^a-z0-9]+/g, '-');
	try {
		await open(page, '/s/marketing');
		await openNewSpace(page);
		const dialog = page.getByRole('dialog', { name: 'New space' });
		await expect(dialog.getByTestId('space-parent')).toHaveValue(m.spaces.marketing);
		await dialog.getByTestId('space-name').fill('Content');
		await expect(dialog.getByTestId('space-check')).toHaveText(
			'There is already a space called Content here.'
		);
		await expect(dialog.getByTestId('create-space')).toBeDisabled();
		await dialog.getByTestId('space-name').fill(spaceName);
		await expect(dialog.getByText('You land in the new space. It starts empty.')).toBeVisible();
		await dialog.getByTestId('create-space').click();

		await expect(page).toHaveURL(`/s/marketing/${slug}`);
		await expect(page.getByTestId('breadcrumb')).toHaveText(
			new RegExp(`Acme\\s*›\\s*Marketing\\s*›\\s*${spaceName}`)
		);
		await expect(page.getByTestId('empty-space')).toContainText(`Nothing in ${spaceName} yet.`);
		await expect(page.getByRole('link', { name: `New workflow in ${spaceName}` })).toBeVisible();
		await expect(page.getByTestId('new-space')).toHaveText(`New space inside ${spaceName}`);
		await page.getByTestId('breadcrumb').getByRole('link', { name: 'Marketing' }).click();
		await expect(page.getByTestId('subspace-row').filter({ hasText: spaceName })).toBeVisible();
	} finally {
		await deleteSpaceByName(spaceName);
	}
});

test('names that clash with the other dimension', async ({ page }) => {
	const regionName = `LATAM ${Date.now().toString(36)}`;
	try {
		await open(page, '/');
		await openNewSpace(page);
		const dialog = page.getByRole('dialog', { name: 'New space' });
		// A team space named like a region: allowed, but discouraged.
		await dialog.getByTestId('space-name').fill('DACH');
		await expect(dialog.getByTestId('space-check')).toHaveText(
			'DACH is already a region. Tag work with it instead of making a space for it.'
		);
		await expect(dialog.getByTestId('create-space')).toBeEnabled();
		// A region named like a team space: blocked.
		await dialog.getByRole('radio', { name: 'Region' }).click();
		await dialog.getByTestId('space-name').fill('Marketing');
		await expect(dialog.getByTestId('space-check')).toHaveText(
			'Marketing is already a team space. Pick another name for the region.'
		);
		await expect(dialog.getByTestId('create-space')).toBeDisabled();
		await expect(dialog.getByTestId('space-parent')).toHaveCount(0);
		// A new region: the person stays where they were.
		await dialog.getByTestId('space-name').fill(regionName);
		await expect(
			dialog.getByText('Regions cut across teams: any workflow can be tagged with one.')
		).toBeVisible();
		await dialog.getByTestId('create-space').click();
		await expect(dialog).toBeHidden();
		await expect(page).toHaveURL(/\/$/);
		await expect(page.getByTestId('space-heading')).toHaveText('Acme');
	} finally {
		await deleteSpaceByName(regionName);
	}
});

test('leaf region with tagged work is not empty and toggles Everything inside', async ({
	page
}) => {
	await open(page, '/s/emea/dach');
	await waitForRouteReady(page, page.getByTestId('space-heading'));
	await expect(page.getByTestId('space-heading')).toHaveText('DACH');
	await expect(page.getByTestId('empty-space')).toHaveCount(0);
	await expect(page.getByRole('radio', { name: 'Grouped by Function' })).toBeVisible();
	await expect(page.getByRole('switch', { name: 'Everything inside' })).toBeVisible();
	await expect(page.getByTestId('region-direct-empty')).toContainText(
		'Nothing lives directly in DACH.'
	);

	await page.getByRole('switch', { name: 'Everything inside' }).click();
	await expect(page.getByTestId('everything-inside')).toBeVisible();
	expect(
		await page.getByTestId('everything-inside').getByTestId('workflow-row').count()
	).toBeGreaterThanOrEqual(4);
	await expect(page.getByTestId('everything-inside')).toContainText('Publish campaign update');
	await expect(page.getByTestId('everything-inside')).toContainText('Reorder low stock');
});

test('creating a nested space inside a Region space via SpaceOverview and command menu', async ({
	page
}) => {
	const m = loadManifest();
	const subRegion = `Austria ${Date.now().toString(36)}`;
	const slug = subRegion.toLowerCase().replace(/[^a-z0-9]+/g, '-');
	try {
		await open(page, '/s/emea');
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		const dialog = await openNewSpace(page);
		await expect(dialog.getByTestId('space-parent')).toHaveValue(m.spaces.emea);
		await expect(dialog.getByRole('radiogroup', { name: 'It is a' })).toHaveCount(0);

		await dialog.getByTestId('space-name').fill(subRegion);
		await dialog.getByTestId('create-space').click();
		await expect(page).toHaveURL(`/s/emea/${slug}`);
		await expect(page.getByTestId('breadcrumb')).toHaveText(
			new RegExp(`Acme\\s*›\\s*EMEA\\s*›\\s*${subRegion}`)
		);
		await expect(page.getByTestId('empty-space')).toContainText(`Nothing in ${subRegion} yet.`);

		await page.goto('/s/emea');
		await waitForRouteReady(page, page.getByTestId('space-heading'));
		await page.keyboard.press('ControlOrMeta+k');
		const jump = page.getByRole('dialog', { name: 'Jump to anything' });
		await expect(jump).toBeVisible();
		const newSpaceItem = jump.getByRole('button', { name: /New space…/ });
		await expect(newSpaceItem).toContainText('inside EMEA');
		await newSpaceItem.click();
		const newDialog = page.getByRole('dialog', { name: 'New space' });
		await expect(newDialog).toBeVisible();
		await expect(newDialog.getByTestId('space-parent')).toHaveValue(m.spaces.emea);
	} finally {
		await deleteSpaceByName(subRegion);
	}
});

test('cross-dimension conflict offers actionable tag-instead and icon Enter does not submit outer form', async ({
	page
}) => {
	await open(page, '/s/marketing');
	const dialog = await openNewSpace(page);

	await dialog.getByTestId('icon-button').click();
	await expect(dialog.getByTestId('icon-picker')).toBeVisible();
	await dialog.getByTestId('icon-input').fill('🚀');
	await dialog.getByTestId('icon-input').press('Enter');
	await expect(dialog.getByTestId('icon-picker')).toHaveCount(0);
	await expect(dialog).toBeVisible();
	await expect(dialog.getByTestId('icon-button').getByTestId('space-mark')).toHaveText('🚀');

	await dialog.getByTestId('space-name').fill('DACH');
	await expect(dialog.getByTestId('space-check')).toHaveText(
		'DACH is already a region. Tag work with it instead of making a space for it.'
	);
	await expect(dialog.getByTestId('tag-instead')).toHaveText(
		"Tag Marketing's work with DACH instead"
	);
	await dialog.getByTestId('tag-instead').click();

	await expect(dialog).toBeHidden();
	await expect(page).toHaveURL('/s/marketing?region=dach');
	await expect(page.getByTestId('space-heading')).toHaveText('Marketing · DACH');
});

test('connection rows link to detail and Everything inside renders direct space name and hides empty sections', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/marketing');
	await waitForRouteReady(page, page.getByTestId('section-connections'));
	await page.getByTestId('section-connections').getByRole('link', { name: 'HubSpot' }).click();
	await expect(page).toHaveURL(`/connections/${m.connections.hubspot}`);
	await expect(page.getByTestId('item-name')).toHaveText('HubSpot');

	await page.goto('/s/marketing');
	await waitForRouteReady(page, page.getByTestId('space-heading'));
	await page.getByRole('switch', { name: 'Everything inside' }).click();
	const everything = page.getByTestId('everything-inside');
	await expect(everything).toBeVisible();
	await expect(
		everything.locator('[data-testid="workflow-row"][data-name="Capture inbound lead"]')
	).toContainText('Marketing');
	// Only workflows are listed: the console shows no tables.
	await expect(everything.getByRole('heading', { name: /^TABLES ·/ })).toHaveCount(0);

	// A sub-space lists its workflows the same way.
	await page.goto('/s/marketing/paid/search');
	await waitForRouteReady(page, page.getByTestId('space-heading'));
	await page.getByRole('switch', { name: 'Everything inside' }).click();
	await expect(page.getByTestId('everything-inside')).toBeVisible();
	await expect(page.getByRole('heading', { name: /^WORKFLOWS ·/ })).toBeVisible();
	await expect(page.getByRole('heading', { name: /^TABLES ·/ })).toHaveCount(0);
});

test('SpaceOverview live decision clearing without reload', async ({ page }) => {
	const m = loadManifest();
	const uniqueVendor = `LiveClear ${Date.now().toString(36)}`;
	const runId = await startRun(m.workflows.approval, {
		vendor: uniqueVendor,
		amount: 75,
		slot: 'e',
		question: `Approve ${uniqueVendor}?`
	});
	const decision = await waitForDecisionForRun(runId);
	let answered = false;
	try {
		await open(page, '/s/finance');
		await waitForRouteReady(page, page.getByTestId('needs-attention'));
		const item = page
			.locator('[data-testid="attention-item"]')
			.filter({ has: page.locator(`a[href*="${decision.id}"]`) });
		await expect(item).toBeVisible();

		await answerDecision(decision, { decision: 'approve' });
		answered = true;
		await expect(item).toHaveCount(0, { timeout: 15_000 });
	} finally {
		if (!answered) {
			await answerDecision(decision, { decision: 'approve' }).catch(() => undefined);
		}
	}
});
