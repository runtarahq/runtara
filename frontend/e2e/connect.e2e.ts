import { expect, test } from '@playwright/test';
import {
	acquireSerialLock,
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	listTriggers,
	loadManifest,
	open,
	releaseSerialLock,
	restoreLiveStream,
	routeDropLiveStream,
	routePermissions,
	triggerSample,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test('connect a new app: the key is sealed with real seal-wasm and the connection opens', async ({
	page
}) => {
	const title = `Courier API ${Date.now().toString(36)}`;
	await open(page, '/connect');
	await expect(page.getByTestId('app').first()).toBeVisible();
	expect(await page.getByTestId('app').count()).toBeGreaterThan(5);
	await page.getByTestId('app-search').fill('HTTP Bearer');
	await page.getByTestId('app').filter({ hasText: 'HTTP Bearer Token' }).first().click();
	await expect(page.getByRole('heading', { name: /Connect HTTP Bearer Token/ })).toBeVisible();
	await expect(page.getByTestId('connection-title')).toBeVisible();
	await page.getByTestId('connection-title').fill(title);
	await page.getByTestId('connection-space').selectOption({ label: 'Operations' });
	await page.getByTestId('field-base_url').fill('https://api.courier.example');
	await expect(page.getByTestId('save-connection')).toBeDisabled();
	await page.getByTestId('field-token').fill('s3cret-value');
	await expect(page.getByTestId('field-token')).toHaveAttribute('type', 'password');

	// Nothing readable leaves the browser: the request carries only the real seal-wasm envelope.
	const sent = page.waitForRequest((r) => r.method() === 'POST' && /\/connections$/.test(r.url()));
	await page.getByTestId('save-connection').click();
	const req = await sent;
	expect(req.postData()).not.toContain('s3cret-value');
	const payload = req.postDataJSON() as {
		connectionParameters: Record<string, unknown>;
		sealedSecrets?: Record<string, unknown>;
	};
	expect(payload.connectionParameters).toEqual({
		base_url: 'https://api.courier.example',
		token: { $entered: true }
	});
	expect(payload.sealedSecrets).toBeTruthy();
	expect(typeof payload.sealedSecrets).toBe('object');
	expect((payload.sealedSecrets as { mock?: unknown }).mock).toBeUndefined();

	await expect(page.getByTestId('item-name')).toHaveText(title);
	await expect(page.getByTestId('breadcrumb')).toContainText('Operations');
	await expect(page.getByTestId('notice')).toContainText(`${title} is connected`);
});

test('an app already connected is offered first', async ({ page }) => {
	await open(page, '/connect?app=Shopify');
	await expect(page.getByTestId('already-have')).toContainText('Shopify');
	await expect(page.getByTestId('connection-title')).toHaveValue('Shopify 2');
	await page.getByTestId('already-have').getByRole('link', { name: 'Shopify' }).click();
	await expect(page.getByTestId('item-name')).toHaveText('Shopify');
});

test('a read-only role sees the apps but cannot connect', async ({ page }) => {
	await routePermissions(page, 'viewer');
	await open(page, '/connect?app=stripe_api_key');
	await expect(page.getByText('You can see the apps but not connect them.')).toBeVisible();
});

test('the editor sits under its workflow', async ({ page }) => {
	const m = loadManifest();
	await open(page, `/workflows/${m.workflows.fail}/edit`);
	await expect(page).toHaveURL(new RegExp(`/workflows/${m.workflows.fail}/edit$`));
	await waitForRouteReady(page, page.getByTestId('studio-workspace'));
	await expect(page.getByTestId('studio-canvas')).toBeVisible();
	await expect(page.getByTestId('studio-node-start')).toBeVisible();
	const breadcrumb = page.getByTestId('breadcrumb');
	await expect(breadcrumb).toContainText('Inventory');
	await expect(breadcrumb).toContainText('Reorder low stock');
});

test('Connect prefills Lives in from ?space= (P1-11), handles empty search and 409 duplicate_title', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, '/s/marketing/library/connections');
	await page.getByRole('link', { name: 'Connect an app' }).click();
	await expect(page).toHaveURL(`/connect?space=${m.spaces.marketing}`);

	// Empty search shows helpful fallback.
	await page.getByTestId('app-search').fill('nonexistent-xyz-app');
	await expect(
		page.getByText(
			'No app like that. Try "HTTP API Key" or "HTTP Bearer Token" for any HTTP API that takes a key.'
		)
	).toBeVisible();

	// Pick Stripe: space is prefilled from ?space= and required secret disables save.
	await page.getByTestId('app-search').fill('Stripe');
	await page
		.getByTestId('app')
		.filter({ hasText: /^Stripe/ })
		.first()
		.click();
	await expect(page.getByTestId('connection-space')).toHaveValue(m.spaces.marketing);
	await expect(page.getByTestId('field-secret_key')).toHaveAttribute('aria-required', 'true');
	await expect(page.getByTestId('save-connection')).toBeDisabled();

	// Duplicate connection title returns 409 duplicate_title alert.
	await page.getByTestId('connection-title').fill('Stripe');
	await page.getByTestId('field-secret_key').fill('sk_test_123');
	await page.getByTestId('save-connection').click();
	await expect(page.getByRole('alert')).toContainText(/already|Stripe/i);
});

test('New workflow: Schedule inline cron edit without 404 (P0-04), custom Step 3 name (P1-08), and Open in the editor', async ({
	page
}) => {
	const m = loadManifest();
	const wfName = `Nightly ops check ${Date.now().toString(36)}`;
	await open(page, `/new?space=${m.spaces.operations}`);
	await waitForRouteReady(page, page.getByTestId('new-workflow-page'));
	await expect(page.getByTestId('lives-in')).toHaveValue(m.spaces.operations);

	// Keyboard shortcut '2' picks A schedule without navigating away.
	await page.keyboard.press('2');
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'listening');

	// Invalid cron shows alert without closing editor.
	await page.getByTestId('edit-schedule').click();
	await expect(page.getByTestId('schedule-editor')).toBeVisible();
	await page.getByTestId('schedule-cron-input').fill('bad cron');
	await page.getByTestId('save-schedule').click();
	await expect(page.getByRole('alert')).toHaveText(
		'Enter a 5- or 6-part cron schedule, e.g. 0 6 * * *.'
	);

	// Valid 5-part cron updates start-value inline and stays on /new.
	await page.getByTestId('schedule-cron-input').fill('30 7 * * 1-5');
	await page.getByTestId('save-schedule').click();
	await expect(page.getByTestId('start-value')).toHaveText('Weekdays at 07:30 Europe/Berlin');
	await expect(page).toHaveURL(new RegExp(`/new\\?space=${m.spaces.operations}`));

	// Sample run advances to Received, preserving Step 3 workflow name input and opening editor.
	await page.getByTestId('send-sample').click();
	await expect(page.getByTestId('received')).toBeVisible({ timeout: 15_000 });
	await expect(page.getByTestId('payload')).toBeVisible();
	await page.getByTestId('workflow-name').fill(wfName);
	await page.getByTestId('open-editor').click();

	await expect(page).toHaveURL(/\/workflows\/[^/]+\/edit$/);
	const createdId = new URL(page.url()).pathname.split('/')[2];
	try {
		await waitForRouteReady(page, page.getByTestId('studio-workspace'));
		await expect(page.getByTestId('studio-canvas')).toBeVisible();
		await expect(page.getByTestId('studio-node-start')).toBeVisible();
		await expect(page.getByTestId('breadcrumb')).toContainText(wfName);
	} finally {
		if (createdId) {
			await apiFetch(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(createdId)}/delete`
			).catch(() => undefined);
		}
	}
});

test('New workflow: App Connect ?return= round-trip (P0-04), cut tag propagation, Cancel, and invalid ?start=', async ({
	page
}) => {
	const m = loadManifest();
	const connTitle = `Stripe MKT ${Date.now().toString(36)}`;
	await open(page, `/new?space=${m.spaces.marketing}&cut=${m.spaces.dach}`);
	await waitForRouteReady(page, page.getByTestId('new-workflow-page'));
	await expect(page.getByText('· tagged DACH')).toBeVisible();

	await page.getByTestId('source-app').click();
	await page.getByTestId('app-choice').selectOption('Stripe');
	await page.getByTestId('app-go').click();
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'listening');
	const connectBtn = page.getByTestId('connect-app-start');
	await expect(connectBtn).toHaveAttribute(
		'href',
		new RegExp(`/connect\\?app=Stripe&space=${m.spaces.marketing}&return=.*start%3D`)
	);

	// Round-trip to /connect -> Back to workflow -> Connect -> save returns to pending start.
	await connectBtn.click();
	await expect(page).toHaveURL(
		new RegExp(`/connect\\?app=Stripe&space=${m.spaces.marketing}&return=`)
	);
	await expect(page.getByTestId('connection-space')).toHaveValue(m.spaces.marketing);
	await page.getByTestId('back-return').click();
	await expect(page).toHaveURL(
		new RegExp(`/new\\?space=${m.spaces.marketing}&cut=${m.spaces.dach}&start=`)
	);

	await page.getByTestId('connect-app-start').click();
	await page.getByTestId('connection-title').fill(connTitle);
	await page.getByTestId('field-secret_key').fill('sk_test_mkt_1');
	await page.getByTestId('save-connection').click();

	await expect(page).toHaveURL(
		new RegExp(`/new\\?space=${m.spaces.marketing}&cut=${m.spaces.dach}&start=`)
	);
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'listening');

	const startId = new URL(page.url()).searchParams.get('start')!;
	expect(startId).toBeTruthy();

	// Real SSE arrival via sample endpoint advances to Received; clearing name falls back to default workflow name.
	await triggerSample(startId);
	await expect(page.getByTestId('received')).toBeVisible({ timeout: 15_000 });
	await page.getByTestId('workflow-name').fill('');
	await page.getByTestId('save-later').click();
	await expect(page).toHaveURL('/s/marketing');
	await expect(page.getByTestId('section-workflows')).toContainText(
		/Stripe workflow|Untitled workflow/
	);

	// Cancel on Step 2 deletes the start and navigates away; invalid ?start= shows an error alert.
	await page.goto(`/new?space=${m.spaces.marketing}`);
	await page.getByTestId('source-request').click();
	await expect(page.getByTestId('start-value')).toBeVisible();
	await page.getByRole('button', { name: 'Cancel' }).click();
	await expect(page).toHaveURL('/s/marketing');

	await page.goto('/new?start=00000000-0000-4000-8000-000000000000');
	await expect(page.getByRole('alert')).toBeVisible();
});

test('New workflow: SSE-drop polling fallback, sample error, 409 not_received', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, `/new?space=${m.spaces.finance}`);
	await waitForRouteReady(page, page.getByTestId('new-workflow-page'));

	await page.getByTestId('suggestion').first().click();
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'listening');

	// 500 on sample shows alert and re-enables button.
	await interceptApiStatus(
		page,
		'/sample',
		500,
		{ success: false, error: 'fail', message: 'Sample failed.' },
		'POST'
	);
	await page.getByTestId('send-sample').click();
	await expect(page.getByRole('alert')).toHaveText('Sample failed.');
	await expect(page.getByTestId('send-sample')).toBeEnabled();

	// Clear intercept, drop SSE, and verify polling fallback advances to Received.
	await clearApiIntercepts(page);
	await routeDropLiveStream(page);
	await page.getByTestId('send-sample').click();
	await expect(page.getByTestId('received')).toBeVisible({ timeout: 15_000 });
	await restoreLiveStream(page);

	// 409 not_received on save shows alert.
	await interceptApiStatus(
		page,
		'/workflow',
		409,
		{ success: false, error: 'not_received', message: 'Nothing has arrived yet.' },
		'POST'
	);
	await page.getByTestId('save-later').click();
	await expect(page.getByRole('alert')).toHaveText('Nothing has arrived yet.');
});

test('New workflow: Another app asks which app, and a start left listening is taken away on leaving', async ({
	page
}) => {
	const m = loadManifest();
	await open(page, `/new?space=${m.spaces.operations}`);
	await page.getByTestId('source-app').click();
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'where');
	await expect(page.getByTestId('app-go')).toBeDisabled();
	await page.getByTestId('app-choice').selectOption('Stripe');
	const createTriggerRes = page.waitForResponse(
		(res) => res.request().method() === 'POST' && res.url().includes('/api/runtime/triggers')
	);
	await page.getByTestId('app-go').click();
	await expect(page.getByTestId('new-workflow-page')).toHaveAttribute('data-step', 'listening');
	const triggerBody = (await (await createTriggerRes).json()) as {
		data?: { id?: string };
		id?: string;
	};
	const startId = triggerBody.data?.id ?? triggerBody.id ?? '';
	expect(startId).toBeTruthy();

	await page.getByRole('link', { name: 'Runtara' }).click();
	await expect(page).toHaveURL('/');
	await expect
		.poll(async () => (await listTriggers()).some((t) => t.id === startId), { timeout: 10_000 })
		.toBe(false);
});
