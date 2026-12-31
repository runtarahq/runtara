import { expect, test } from '@playwright/test';
import {
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	reload,
	routePermissions,
	waitForRouteReady
} from './helpers';

const TEMP_WORKFLOW_SOURCE = `(ns workflow.temp-item-test
  (:require [runtara.core :as wf]))

(def config {:name "Temp item test" :durable true})

(defn run [data]
  (let [_ ^{:id "step-1" :name "Log"} (wf/log :info "ok")]
    {:ok true}))
`;

async function createTempWorkflowWithSchedule(spaceId: string): Promise<string> {
	const name = `Item test ${Date.now().toString(36)}`;
	const created = await apiFetch<{ id: string }>('POST', '/api/runtime/workflows/create', {
		name,
		description: 'Temporary workflow for item page tests',
		spaceId
	});
	const id = created.id;
	const updated = await apiFetch<{ version?: number; currentVersionNumber?: number }>(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/update`,
		{ lispSource: TEMP_WORKFLOW_SOURCE }
	);
	const v = Number(updated?.version ?? updated?.currentVersionNumber ?? 2) || 2;
	await apiFetch(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${v}/compile`,
		{}
	);
	await apiFetch(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${v}/set-current`,
		{}
	);
	await apiFetch('PATCH', `/api/runtime/workflows/${encodeURIComponent(id)}/placement`, {
		spaceId,
		tags: []
	});
	await apiFetch('POST', '/api/runtime/triggers', {
		workflow_id: id,
		trigger_type: 'CRON',
		active: true,
		single_instance: false,
		configuration: { expression: '0 * * * *', timezone: 'Europe/Berlin' }
	});
	return id;
}

test('a workflow route mounts the DSL 4.0 Studio with space breadcrumb', async ({ page }) => {
	const m = loadManifest();
	await open(page, `/workflows/${m.workflows.fail}/edit`);
	await waitForRouteReady(page, page.getByTestId('studio-workspace'));

	await expect(page.getByTestId('studio-canvas')).toBeVisible();
	await expect(page.getByTestId('studio-node-start')).toBeVisible();
	await expect(page.getByTestId('breadcrumb')).toContainText('Inventory');
	await expect(page.getByTestId('breadcrumb')).toContainText('Reorder low stock');
});

test('a link to something that is not there says so', async ({ page }) => {
	await open(page, '/workflows/wf_nope');
	await expect(page.getByRole('heading', { name: 'This workflow is not here.' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'All workflows in Library' })).toHaveAttribute(
		'href',
		'/library/workflows'
	);

	// The editor of a missing workflow says so too.
	await page.goto('/workflows/wf_nope/edit');
	await expect(page.getByRole('heading', { name: 'Workflow not found' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'Back to overview' })).toHaveAttribute('href', '/');

	await page.goto('/connections/c_nope');
	await expect(page.getByRole('heading', { name: 'This connection is not here.' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'All connections in Library' })).toHaveAttribute(
		'href',
		'/library/connections'
	);
});

test('a sign-in waiting for a member offers Confirm and Turn it down, hidden for viewer (P1-11, SYN-982)', async ({
	page
}) => {
	const m = loadManifest();
	const pendingBody = {
		success: true,
		data: {
			connection: {
				id: 'c_pending',
				title: 'Stripe',
				app: 'Stripe',
				spaceId: m.spaces.marketing,
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				usedBy: 1,
				credentials: 'Pending',
				health: { tone: 'waiting', text: 'Not connected yet' },
				needsAttention: true,
				status: 'PENDING_CONFIRMATION',
				validUntil: null
			},
			usedBy: []
		}
	};
	const waitingBody = {
		pending: {
			id: 'pend_1',
			account: { display: 'billing@acme.example' },
			startedBy: 'u_ada',
			pendingUntil: '2099-01-01T12:00:00Z'
		}
	};
	await interceptApiStatus(page, '/connections/c_pending/overview', 200, pendingBody, 'GET');
	await interceptApiStatus(page, '/connections/c_pending/oauth/pending', 200, waitingBody, 'GET');

	await open(page, '/connections/c_pending');
	await waitForRouteReady(page, page.getByTestId('connection-page'));
	const waiting = page.getByTestId('oauth-pending');
	await expect(waiting).toContainText('Someone signed in to Stripe as billing@acme.example.');
	await expect(page.getByTestId('oauth-confirm')).toBeVisible();
	await expect(page.getByTestId('oauth-reject')).toHaveText('Turn it down');

	// Viewers see what waits, but only a member who may change it decides.
	await routePermissions(page, 'viewer');
	await reload(page);
	await waitForRouteReady(page, page.getByTestId('connection-page'));
	await expect(page.getByTestId('oauth-pending')).toContainText('Someone signed in to Stripe');
	await expect(page.getByTestId('oauth-confirm')).toHaveCount(0);

	await clearApiIntercepts(page);
	await interceptApiStatus(page, '/connections/c_pending/overview', 200, pendingBody, 'GET');
	await interceptApiStatus(page, '/connections/c_pending/oauth/pending', 200, waitingBody, 'GET');
	await interceptApiStatus(page, '/connections/c_pending/oauth/confirm', 200, {}, 'POST');
	await reload(page);
	await waitForRouteReady(page, page.getByTestId('connection-page'));
	const confirmed = page.waitForRequest(
		(r) => r.url().includes('/connections/c_pending/oauth/confirm') && r.method() === 'POST'
	);
	await page.getByTestId('oauth-confirm').click();
	expect((await confirmed).postDataJSON()).toEqual({ pendingId: 'pend_1' });
});

test('Library cross-links navigate to connection and workflow item pages with Everything inside', async ({
	page
}) => {
	await open(page, '/s/marketing/library/connections');
	await waitForRouteReady(page, page.getByTestId('library-row'));

	const deepSwitch = page.getByRole('switch', { name: 'Everything inside' });
	await expect(deepSwitch).toHaveAttribute('aria-checked', 'false');
	await deepSwitch.click();
	await expect(deepSwitch).toHaveAttribute('aria-checked', 'true');
	await expect(page.locator('thead')).toContainText('Lives in');
	const linkedInLink = page
		.getByTestId('library-row')
		.filter({ hasText: 'LinkedIn' })
		.getByRole('link')
		.first();
	await expect(linkedInLink).toHaveAttribute('href', /\/connections\//);

	await linkedInLink.click();
	await waitForRouteReady(page, page.getByTestId('connection-page'));
	await expect(page.getByTestId('item-name')).toHaveText('LinkedIn');
});

test('a workflow page lists its starts and versions: a start is removed, an earlier version made live, the workflow deleted', async ({
	page
}) => {
	const m = loadManifest();
	const id = await createTempWorkflowWithSchedule(m.spaces.inventory);
	// Publish a second version so version switching is exercised too.
	const v2Res = await apiFetch<{ version?: number; currentVersionNumber?: number }>(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/update`,
		{ lispSource: TEMP_WORKFLOW_SOURCE.replace('"ok"', '"ok-v2"') }
	);
	const v2 = Number(v2Res?.version ?? v2Res?.currentVersionNumber ?? 3) || 3;
	await apiFetch(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${v2}/compile`,
		{}
	);
	await apiFetch(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/versions/${v2}/set-current`,
		{}
	);

	try {
		await open(page, `/workflows/${id}`);
		await waitForRouteReady(page, page.getByTestId('workflow-page'));

		// Its schedule, in words.
		const starts = page.getByTestId('workflow-starts');
		await expect(starts.getByTestId('start-row')).toHaveCount(1);
		await expect(starts.getByTestId('start-row')).toContainText('Every hour');
		await starts.getByTestId('remove-start').click();
		await page.getByTestId('confirm-remove-start').click();
		await expect(starts.getByTestId('start-row')).toHaveCount(0);
		await expect(starts).toContainText('Nothing starts it on its own.');

		// The newest version is live; an earlier one can be made live.
		const versions = page.getByTestId('workflow-versions');
		const rows = versions.getByTestId('version-row');
		await expect(rows.first()).toContainText('Live');
		const count = await rows.count();
		if (count > 1) {
			await rows.nth(1).getByTestId('make-live').click();
			await expect(rows.nth(1)).toContainText('Live');
			await expect(rows.first().getByTestId('live-version')).toHaveCount(0);
		}

		// Deleting asks first, then goes back to where it lived.
		await page.getByTestId('delete-workflow').click();
		await page.getByTestId('confirm-delete-workflow').click();
		await expect(page).not.toHaveURL(/\/workflows\//);
		await page.goto(`/workflows/${id}`);
		await expect(page.getByRole('heading', { name: 'This workflow is not here.' })).toBeVisible();
	} finally {
		await apiFetch('POST', `/api/runtime/workflows/${encodeURIComponent(id)}/delete`).catch(
			() => undefined
		);
	}
});

test('a viewer sees the starts and versions but cannot remove, make live or delete', async ({
	page
}) => {
	const m = loadManifest();
	await routePermissions(page, 'viewer');
	await open(page, `/workflows/${m.workflows.fail}`);
	await waitForRouteReady(page, page.getByTestId('workflow-page'));
	await expect(page.getByTestId('start-row')).toHaveCount(1);
	await expect(page.getByTestId('remove-start')).toHaveCount(0);
	await expect(page.getByTestId('edit-start')).toHaveCount(0);
	await expect(page.getByTestId('toggle-start')).toHaveCount(0);
	await expect(page.getByTestId('add-start')).toHaveCount(0);
	await expect(page.getByTestId('make-live')).toHaveCount(0);
	await expect(page.getByTestId('delete-workflow')).toHaveCount(0);
});

test('a start is edited, paused and resumed; another is added, and its address replaced', async ({
	page
}) => {
	const m = loadManifest();
	const id = await createTempWorkflowWithSchedule(m.spaces.inventory);
	try {
		await open(page, `/workflows/${id}`);
		await waitForRouteReady(page, page.getByTestId('workflow-page'));
		const starts = page.getByTestId('workflow-starts');
		const schedule = starts.getByTestId('start-row').first();

		// The header's start links down to it.
		await page.getByTestId('item-fact-link').click();
		await expect(page).toHaveURL(/#starts$/);

		// A schedule is edited with a preset; the cron follows.
		await schedule.getByTestId('edit-start').click();
		await page.getByRole('radio', { name: 'Every day' }).click();
		await page.getByTestId('schedule-time').fill('07:30');
		await expect(page.getByTestId('schedule-cron')).toHaveValue('30 7 * * *');
		await expect(page.getByTestId('schedule-next')).toBeVisible();
		await page.getByTestId('save-start').click();
		await expect(schedule.getByTestId('start-value')).toContainText('30 7 * * *');
		await expect(schedule.getByTestId('start-line')).toContainText('Next run');

		// Paused in one click; the notice puts it back.
		await schedule.getByTestId('toggle-start').click();
		await expect(schedule.getByTestId('start-state')).toHaveText('Paused');
		await page.getByTestId('notice-action').click();
		await expect(schedule.getByTestId('start-state')).toHaveText('On');

		// A request start is added and its address shown at once.
		await starts.getByTestId('add-start').click();
		await page.getByTestId('add-source-request').click();
		const address = page.getByTestId('added-address');
		await expect(address).toContainText(/\/events\/http\/[^/]+\/run$/);
		const first = await address.textContent();
		await page.getByTestId('added-done').click();
		await expect(starts.getByTestId('start-row')).toHaveCount(2);
		const request = starts.getByTestId('start-row').filter({ hasText: '/events/http/' }).first();
		await expect(request.getByTestId('start-value')).toHaveText(first!.trim());
		// A long address stays inside its row, cut short, with Copy beside it.
		await page.setViewportSize({ width: 1100, height: 900 });
		const row = (await request.boundingBox())!;
		const copy = (await request.getByTestId('copy-start-value').boundingBox())!;
		expect(copy.x + copy.width).toBeLessThanOrEqual(row.x + row.width);

		// Its address is replaced after asking; the old one is gone.
		await request.getByTestId('edit-start').click();
		await page.getByTestId('new-address').click();
		await page.getByTestId('confirm-new-address').click();
		await expect(request.getByTestId('start-value')).not.toHaveText(first!.trim());
		await expect(request.getByTestId('start-value')).toContainText('/events/http/');
	} finally {
		await apiFetch('POST', `/api/runtime/workflows/${encodeURIComponent(id)}/delete`).catch(
			() => undefined
		);
	}
});
