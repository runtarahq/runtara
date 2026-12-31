import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Locator, type Page } from '@playwright/test';
import {
	acquireSerialLock,
	answerDecision,
	apiFetch,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	releaseSerialLock,
	reload,
	restoreLiveStream,
	routeDropLiveStream,
	routePermissions,
	startRun,
	topicsHeld,
	waitForDecisionForRun,
	waitForRouteReady
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

async function auditWcag(page: Page, ready: Locator, includeSelector?: string): Promise<void> {
	await waitForRouteReady(page, ready);
	let builder = new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa']);
	if (includeSelector) {
		builder = builder.include(includeSelector);
	}
	const result = await builder.analyze();
	const problems = result.violations.map(
		(v) =>
			`${v.id}: ${v.help} (${v.nodes
				.map((n) => n.target.join(' '))
				.slice(0, 3)
				.join(', ')})`
	);
	expect(problems).toEqual([]);
}

async function expectNoHorizontalOverflow(page: Page, ready: Locator): Promise<void> {
	await waitForRouteReady(page, ready);
	const overflow = await page.evaluate(
		() => document.documentElement.scrollWidth - window.innerWidth
	);
	expect(overflow).toBeLessThanOrEqual(0);
}

test.describe('Tier 3 — Cross-Feature Pairwise Coverage', () => {
	test('T3-02: cut view -> New workflow (&cut=) -> sample -> Cut Library & Activity -> × preserves tab', async ({
		page
	}) => {
		const m = loadManifest();
		const wfName = `DACH Partner Sync ${Date.now().toString(36)}`;
		let createdWorkflowId = '';
		try {
			await open(page, '/s/marketing?region=dach');
			await expect(page.getByTestId('space-heading')).toHaveText('Marketing · DACH');
			await expect(page.getByTestId('cut-row').first()).toBeVisible();
			const beforeCount = await page.getByTestId('cut-row').count();

			await page.getByRole('link', { name: 'New workflow here' }).click();
			await expect(page).toHaveURL(`/new?space=${m.spaces.marketing}&cut=${m.spaces.dach}`);
			await expect(page.getByTestId('lives-in')).toHaveValue(m.spaces.marketing);
			await expect(page.getByText('· tagged DACH')).toBeVisible();

			await page.getByTestId('source-request').click();
			await expect(page.getByTestId('start-value')).toBeVisible();
			await page.getByTestId('send-sample').click();
			await expect(page.getByTestId('received')).toHaveText('Received', { timeout: 15_000 });
			await page.getByTestId('workflow-name').fill(wfName);
			await page.getByTestId('save-later').click();
			await expect(page).toHaveURL(/\/s\/marketing/);

			await page.goto('/s/marketing?region=dach');
			await expect(page.getByTestId('cut-row')).toHaveCount(beforeCount + 1);
			const createdRow = page.locator(`[data-testid="cut-row"][data-name="${wfName}"]`);
			await expect(createdRow).toBeVisible();
			const href = await createdRow.getByRole('link').first().getAttribute('href');
			createdWorkflowId = href?.split('/')[2] ?? '';

			// Cut Library -> × preserves Library tab
			await page.getByRole('link', { name: 'Library', exact: true }).click();
			await expect(page).toHaveURL('/s/marketing/library/workflows?region=dach');
			await expect(page.getByTestId('library-row')).toHaveCount(beforeCount + 1);
			await page.getByRole('link', { name: 'Step out of DACH' }).click();
			await expect(page).toHaveURL('/s/marketing/library/workflows');
			await expect(page.getByTestId('library-table')).toBeVisible();

			// Cut Activity -> × preserves Activity tab
			await page.goto('/s/marketing?region=dach');
			await page.getByRole('link', { name: 'Activity', exact: true }).click();
			await expect(page).toHaveURL('/s/marketing/activity?region=dach');
			await expect(page.getByText('Every run tagged Marketing and DACH.')).toBeVisible();
			await page.getByRole('link', { name: 'Step out of DACH' }).click();
			await expect(page).toHaveURL('/s/marketing/activity');
			await expect(page.getByTestId('activity-table')).toBeVisible();
		} finally {
			if (createdWorkflowId) {
				await apiFetch(
					'POST',
					`/api/runtime/workflows/${encodeURIComponent(createdWorkflowId)}/delete`
				).catch(() => undefined);
			}
		}
	});

	test('T3-03: a new space inside Marketing -> live space & rollup updates', async ({ page }) => {
		const m = loadManifest();
		const spaceName = `Events${Date.now().toString(36)}`;
		let createdSpaceId = '';
		try {
			await open(page, '/s/marketing');
			await waitForRouteReady(page, page.getByTestId('subspace-row').first());
			await expect.poll(() => topicsHeld(page)).toContain(`rollup:${m.spaces.marketing}`);
			await expect.poll(() => topicsHeld(page)).toContain(`contents:${m.spaces.marketing}`);

			const created = await apiFetch<{ id: string }>('POST', '/api/runtime/spaces', {
				name: spaceName,
				parentId: m.spaces.marketing,
				dimensionId: m.dimensions.teamId
			});
			createdSpaceId = created.id;
			await expect(page.getByTestId('subspace-row').filter({ hasText: spaceName })).toBeVisible({
				timeout: 15_000
			});
		} finally {
			if (createdSpaceId) {
				await apiFetch('DELETE', `/api/runtime/spaces/${encodeURIComponent(createdSpaceId)}`).catch(
					() => undefined
				);
			}
		}
	});

	test('T3-04: By-question Edit the question navigates to DSL 4.0 Studio with ?step=', async ({
		page
	}) => {
		const m = loadManifest();
		await open(page, '/waiting/questions?everyone=1');
		await waitForRouteReady(page, page.getByTestId('questions-list'));
		await page.getByTestId('question-row').filter({ hasText: 'Approve expense' }).first().click();
		await expect(page).toHaveURL(
			new RegExp(`/waiting/questions/${m.decisions.questionKey}\\?everyone=1`)
		);

		await page.getByTestId('edit-question').click();
		await expect(page).toHaveURL(
			new RegExp(`/workflows/${m.workflows.approval}/edit\\?step=approve_expense`)
		);
		await waitForRouteReady(page, page.getByTestId('studio-workspace'));
		await expect(page.getByTestId('placeholder')).toHaveCount(0);
		await expect(page.getByTestId('studio-canvas')).toBeVisible();
	});

	test('T3-06: Activity Waiting + live decision -> Run Detail -> /waiting?d= answer updates Run Detail & Activity', async ({
		page
	}) => {
		const m = loadManifest();
		await open(page, '/activity');
		await waitForRouteReady(page, page.getByTestId('activity-table'));
		await expect.poll(() => topicsHeld(page)).toContain(`activity:${m.topSpaceId}`);

		await page.getByRole('radio', { name: 'Waiting' }).click();
		const runId = await startRun(m.workflows.approval, {
			vendor: 'Urgent Courier',
			amount: 95,
			slot: 'c',
			question: 'Approve urgent courier €95?'
		});
		const decision = await waitForDecisionForRun(runId);

		const liveRow = page.locator(`[data-testid="run-row"][data-run="${runId}"]`);
		await expect(liveRow).toHaveAttribute('data-status', 'suspended', { timeout: 15_000 });

		await page.goto(`/runs/${runId}`);
		await expect(page.getByTestId('run-status')).toHaveText(/Waiting/);
		await expect.poll(() => topicsHeld(page)).toContain(`run:${runId}`);

		await page.getByTestId('answer').click();
		await expect(page).toHaveURL(new RegExp(`/waiting\\?d=${decision.id}`));
		await page.getByTestId('option').first().click();
		await page.getByTestId('send-answer').click();
		await expect(page.getByTestId('answered')).toBeVisible();

		await page.goto(`/runs/${runId}`);
		await expect(page.getByTestId('run-status')).toHaveText(/Running|Finished/, {
			timeout: 15_000
		});
		await page.goto('/activity?show=suspended');
		await expect(page.locator(`[data-testid="run-row"][data-run="${runId}"]`)).toHaveCount(0);
	});

	test('T3-07: viewer hides editing/Answer it/Edit the question; empty permissions: {} restores controls', async ({
		page
	}) => {
		const m = loadManifest();
		await routePermissions(page, 'viewer');
		await open(page, '/settings');
		await expect(page.getByText('You can see these settings but not change them.')).toBeVisible();
		await expect(page.getByTestId('workspace-name')).toBeDisabled();
		await expect(page.getByTestId('save-workspace')).toHaveCount(0);
		await expect(page.getByTestId('make-key')).toBeVisible();

		// Run detail hides Retry and Answer it
		await page.goto(`/runs/${m.runs.failedId}`);
		await expect(page.getByTestId('retry')).toHaveCount(0);
		await page.goto(`/runs/${m.runs.approvalRunIds[0]}`);
		await expect(page.getByTestId('run-status')).toHaveText(/Waiting/);
		await expect(page.getByTestId('answer')).toHaveCount(0);

		// By question hides Edit the question, Answer buttons, and checkboxes
		await page.goto(`/waiting/questions/${m.decisions.questionKey}?everyone=1`);
		await expect(page.getByTestId('edit-question')).toHaveCount(0);
		await expect(page.getByTestId('row-answer-btn')).toHaveCount(0);
		await expect(page.getByTestId('select-all')).toHaveCount(0);

		// Studio editor read-only for viewer
		await page.goto(`/workflows/${m.workflows.fail}/edit`);
		await waitForRouteReady(page, page.getByTestId('studio-workspace'));
		await expect(page.getByRole('button', { name: /^Publish$/i })).toBeDisabled();
		await expect(page.getByRole('button', { name: /^Undo$/i })).toBeDisabled();

		// Enforcement-Off: permissions: {} restores editing controls
		await clearApiIntercepts(page);
		await interceptApiStatus(page, '/api/runtime/me', 200, {
			org_id: 'e2e',
			user_id: 'local',
			email: null,
			name: 'Local User',
			role: null,
			scope: 'full',
			permissions: {}
		});
		await reload(page);

		await page.goto('/settings');
		await expect(page.getByTestId('workspace-name')).toBeEnabled();
		await expect(page.getByTestId('make-key')).toBeVisible();

		await page.goto(`/waiting/questions/${m.decisions.questionKey}?everyone=1`);
		await expect(page.getByTestId('edit-question')).toBeVisible();
		await expect(page.getByTestId('row-answer-btn').first()).toBeVisible();
		await expect(page.getByTestId('select-all')).toBeVisible();
	});

	test('T3-09: /s/emea/dach & /?view=grouped at 1024x768 & 390x844 -> 0 axe errors & no overflow', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1024, height: 768 });
		await open(page, '/?view=grouped');
		await auditWcag(page, page.getByTestId('group-table'));

		await open(page, '/s/emea/dach');
		await waitForRouteReady(page, page.getByTestId('region-direct-empty'));
		await page.getByRole('switch', { name: 'Everything inside' }).click();
		await expect(page.getByTestId('everything-inside')).toBeVisible();
		expect(await page.getByTestId('workflow-row').count()).toBeGreaterThan(0);
		await auditWcag(
			page,
			page.getByTestId('everything-inside'),
			'[data-testid="everything-inside"]'
		);

		await page.setViewportSize({ width: 390, height: 844 });
		await open(page, '/?view=grouped');
		await expectNoHorizontalOverflow(page, page.getByTestId('group-table'));
		await auditWcag(page, page.getByTestId('group-table'));

		await open(page, '/s/emea/dach');
		await expectNoHorizontalOverflow(page, page.getByTestId('region-direct-empty'));
		await auditWcag(page, page.getByTestId('region-direct-empty'));
	});

	test('T4-09: Schedule cron edit + App Connect return + polling fallback during SSE drop', async ({
		page
	}) => {
		const m = loadManifest();
		const connTitle = `Finance Stripe ${Date.now().toString(36)}`;
		const wfName = `Weekday Finance Digest ${Date.now().toString(36)}`;

		await open(page, `/new?space=${m.spaces.finance}`);
		await page.getByTestId('source-schedule').click();
		await page.getByTestId('edit-schedule').click();
		await page.getByTestId('schedule-cron-input').fill('not-a-cron');
		await page.getByTestId('save-schedule').click();
		await expect(page.getByRole('alert')).toContainText('5- or 6-part cron schedule');

		await page.getByTestId('schedule-cron-input').fill('15 8 * * 1-5');
		await page.getByTestId('save-schedule').click();
		await expect(page.getByTestId('start-value')).toHaveText('Weekdays at 08:15 Europe/Berlin');

		await page.goto(`/new?space=${m.spaces.finance}`);
		await page.getByTestId('source-app').click();
		await page.getByTestId('app-choice').selectOption('Stripe');
		await page.getByTestId('app-go').click();
		await page.getByTestId('connect-app-start').click();
		await expect(page).toHaveURL(new RegExp(`/connect\\?.*space=${m.spaces.finance}.*return=`));
		await expect(page.getByTestId('back-return')).toHaveText('Back to workflow');
		await page.getByTestId('connection-title').fill(connTitle);
		await page.getByTestId('field-secret_key').fill('sk_test_finance_999');
		await page.getByTestId('save-connection').click();
		await expect(page).toHaveURL(/\/new\?.*start=/);
		await expect(page.getByTestId('notice')).toContainText(`${connTitle} is connected`);

		await routeDropLiveStream(page);
		await expect(page.getByTestId('reconnecting')).toBeVisible({ timeout: 15_000 });
		await page.getByTestId('send-sample').click();
		await expect(page.getByTestId('received')).toHaveText('Received', { timeout: 15_000 });
		await restoreLiveStream(page);

		await page.getByTestId('workflow-name').fill(wfName);
		await page.getByTestId('save-later').click();
		await expect(page).toHaveURL('/s/finance');
		await expect(page.getByTestId('workflow-row').filter({ hasText: wfName })).toBeVisible();
	});

	test('T4-02: High-volume By-question partial alreadyAnswered conflict during 5s bulk Undo window', async ({
		page
	}) => {
		const m = loadManifest();
		const run1 = await startRun(m.workflows.approval, {
			vendor: 'Conflict Alpha',
			amount: 612,
			slot: 'c',
			question: 'Approve Conflict Alpha?'
		});
		const run2 = await startRun(m.workflows.approval, {
			vendor: 'Conflict Beta',
			amount: 410,
			slot: 'd',
			question: 'Approve Conflict Beta?'
		});
		const d1 = await waitForDecisionForRun(run1);
		const d2 = await waitForDecisionForRun(run2);

		try {
			await open(page, `/waiting/questions/${m.decisions.questionKey}?everyone=1`);
			const row1 = page.getByTestId('question-decision-row').filter({ hasText: 'Conflict Alpha' });
			const row2 = page.getByTestId('question-decision-row').filter({ hasText: 'Conflict Beta' });
			await row1.getByTestId('row-checkbox').check();
			await row2.getByTestId('row-checkbox').check();
			await page.getByTestId('bulk-answer-btn').filter({ hasText: 'Approve' }).click();
			await page.getByTestId('bulk-confirm-submit').click();
			await expect(page.getByTestId('bulk-undo')).toBeVisible();

			// Answer d1 externally before the 5s Undo timer expires
			await answerDecision(d1, { decision: 'reject' });

			await expect(page.getByTestId('bulk-bar')).toContainText('already answered', {
				timeout: 15_000
			});
		} finally {
			await answerDecision(d1, { decision: 'approve' }).catch(() => undefined);
			await answerDecision(d2, { decision: 'approve' }).catch(() => undefined);
		}
	});
});
