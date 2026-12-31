import { expect, type Page, test } from '@playwright/test';
import type { Decision, DecisionQuestion } from '../src/lib/api/types';
import {
	acquireSerialLock,
	answerDecision,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	releaseSerialLock,
	reload,
	routePermissions,
	startRun,
	topicsHeld,
	waitForDecisionForRun
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

interface AnswerManyCall {
	operationId: string;
	answers: { decisionId: string; value: unknown }[];
	note?: string;
}

function trackBulkAnswerRequests(page: Page): AnswerManyCall[] {
	const calls: AnswerManyCall[] = [];
	page.on('request', (req) => {
		if (req.method() !== 'POST') return;
		if (!req.url().includes('/api/runtime/operations/requests/submit-batch')) return;
		try {
			const parsed = req.postDataJSON() as AnswerManyCall | null;
			if (parsed) calls.push(parsed);
		} catch {
			/* ignore */
		}
	});
	return calls;
}

async function spawnApprovalBatch(slots: Array<{ slot: string; vendor: string; amount: number }>) {
	const m = loadManifest();
	const decisions: Decision[] = [];
	for (const s of slots) {
		const runId = await startRun(m.workflows.approval, {
			vendor: s.vendor,
			amount: s.amount,
			slot: s.slot,
			question: `Approve expense for ${s.vendor} (€${s.amount})?`
		});
		decisions.push(await waitForDecisionForRun(runId));
	}
	return { wfId: m.workflows.approval, questionKey: m.decisions.questionKey, decisions };
}

test.describe('Baseline', () => {
	test('Questions list shows real grouped approvals and opens detail table with sorting & filters', async ({
		page
	}) => {
		const m = loadManifest();
		await open(page, '/waiting/questions?everyone=1');
		await expect.poll(() => topicsHeld(page)).toContain('decisions:all');

		await expect(page.getByRole('heading', { name: 'Waiting on everyone' })).toBeVisible();
		await expect(page.getByRole('radio', { name: /^Everyone/ })).toHaveAttribute(
			'aria-checked',
			'true'
		);
		const row = page.getByTestId('question-row').filter({ hasText: 'Approve expense' }).first();
		await expect(row).toBeVisible();
		await expect(row).toContainText('Finance › Payables');
		await expect(row).toContainText(/\d+ waiting/);

		await row.click();
		await expect(page).toHaveURL(
			new RegExp(`/waiting/questions/${m.decisions.questionKey}\\?everyone=1`)
		);
		await expect(page.getByTestId('edit-question')).toHaveAttribute(
			'href',
			`/workflows/${m.workflows.approval}/edit?step=approve_expense`
		);
		expect(await page.getByTestId('question-decision-row').count()).toBeGreaterThanOrEqual(2);

		// Sort by Waiting column updates URL and aria-sort (defaults to ascending / `asked`).
		const waitingHeader = page.locator('th', { hasText: 'Waiting' });
		const waitingBtn = page.getByRole('button', { name: 'Waiting', exact: true });
		await expect(waitingHeader).toHaveAttribute('aria-sort', 'ascending');
		await waitingBtn.click();
		await expect(waitingHeader).toHaveAttribute('aria-sort', 'descending');
		await expect(page).toHaveURL(/sort=-asked/);
		await waitingBtn.click();
		await expect(waitingHeader).toHaveAttribute('aria-sort', 'ascending');
		await expect(page).not.toHaveURL(/[?&]sort=/);
	});

	test('single-row immediate answer, bulk Undo within 5s (zero HTTP), and natural 5s flush', async ({
		page
	}) => {
		const calls = trackBulkAnswerRequests(page);
		const { questionKey, decisions } = await spawnApprovalBatch([
			{ slot: 'c', vendor: 'Batch Vendor C', amount: 310 },
			{ slot: 'd', vendor: 'Batch Vendor D', amount: 420 },
			{ slot: 'e', vendor: 'Batch Vendor E', amount: 530 }
		]);

		try {
			await open(page, `/waiting/questions/${questionKey}?everyone=1`);
			const rowC = page.getByTestId('question-decision-row').filter({ hasText: 'Batch Vendor C' });
			const rowD = page.getByTestId('question-decision-row').filter({ hasText: 'Batch Vendor D' });
			const rowE = page.getByTestId('question-decision-row').filter({ hasText: 'Batch Vendor E' });
			await expect(rowC).toBeVisible();
			await expect(rowD).toBeVisible();
			await expect(rowE).toBeVisible();

			// 1. Single-row immediate answer keeps row in place until reload.
			await rowC.getByTestId('row-answer-btn').filter({ hasText: 'Approve' }).click();
			await expect(rowC).toHaveAttribute('data-status', 'answered');
			await expect(rowC).toContainText('Answered');

			// 2. Bulk select D & E -> Confirm -> Undo within 5s sends ZERO submit-batch requests.
			await rowD.getByTestId('row-checkbox').check();
			await rowE.getByTestId('row-checkbox').check();
			await expect(page.getByTestId('bulk-actions')).toContainText('2 selected');
			await page.getByTestId('bulk-answer-btn').filter({ hasText: 'Approve' }).click();
			const dialog = page.getByRole('dialog', { name: 'Approve for 2 runs?' });
			await expect(dialog).toBeVisible();
			await dialog.getByTestId('bulk-note').fill('Batch approved');
			await dialog.getByTestId('bulk-confirm-submit').click();

			await expect(page.getByTestId('bulk-undo')).toBeVisible();
			expect(calls.length).toBe(0);
			await page.getByTestId('bulk-undo').click();
			await expect(page.getByTestId('bulk-bar')).toHaveCount(0);
			await expect(rowD).toHaveAttribute('data-status', 'open');
			await expect(rowE).toHaveAttribute('data-status', 'open');
			expect(calls.length).toBe(0);

			// 3. Re-submit D & E and let the 5s Undo timer expire naturally -> 1 real submit-batch call!
			await rowD.getByTestId('row-checkbox').check();
			await rowE.getByTestId('row-checkbox').check();
			await page.getByTestId('bulk-answer-btn').filter({ hasText: 'Approve' }).click();
			await page.getByTestId('bulk-note').fill('Final batch');
			await page.getByTestId('bulk-confirm-submit').click();
			await expect(page.getByTestId('bulk-undo')).toBeVisible();
			await expect(page.getByTestId('bulk-undo')).toHaveCount(0, { timeout: 10_000 });
			await expect.poll(() => calls.length).toBe(1);
			expect(calls[0].note).toBe('Final batch');
			expect(calls[0].answers).toHaveLength(2);

			await reload(page);
			await expect(rowC).toHaveCount(0);
			await expect(rowD).toHaveCount(0);
			await expect(rowE).toHaveCount(0);
		} finally {
			for (const d of decisions) {
				await answerDecision(d, { decision: 'approve' }).catch(() => undefined);
			}
		}
	});

	test('navigating away before 5s expires flushes submit-batch immediately', async ({ page }) => {
		const calls = trackBulkAnswerRequests(page);
		const { questionKey, decisions } = await spawnApprovalBatch([
			{ slot: 'c', vendor: 'NavFlush C', amount: 150 },
			{ slot: 'd', vendor: 'NavFlush D', amount: 250 }
		]);

		try {
			await open(page, `/waiting/questions/${questionKey}?everyone=1`);
			await page
				.getByTestId('question-decision-row')
				.filter({ hasText: 'NavFlush C' })
				.getByTestId('row-checkbox')
				.check();
			await page
				.getByTestId('question-decision-row')
				.filter({ hasText: 'NavFlush D' })
				.getByTestId('row-checkbox')
				.check();
			await page.getByTestId('bulk-answer-btn').filter({ hasText: 'Approve' }).click();
			await page.getByTestId('bulk-confirm-submit').click();
			await expect(page.getByTestId('bulk-undo')).toBeVisible();

			await page.getByRole('link', { name: '← All questions' }).click();
			await expect(page).toHaveURL('/waiting/questions?everyone=1');
			await expect.poll(() => calls.length, { timeout: 10_000 }).toBe(1);
		} finally {
			for (const d of decisions) {
				await answerDecision(d, { decision: 'approve' }).catch(() => undefined);
			}
		}
	});

	test('non-bulk form-kind decision cannot be selected or bulk-answered and renders Open link', async ({
		page
	}) => {
		const m = loadManifest();
		const q: DecisionQuestion = {
			key: 'wf_form/ask_form',
			question: 'Provide compliance details',
			workflowId: 'wf_form',
			workflowName: 'Compliance review',
			spacePath: 'Finance',
			open: 1,
			oldestAt: new Date().toISOString(),
			facts: [{ key: 'case', label: 'Case', type: 'text' }],
			answers: [],
			canEdit: true
		};
		const formDecision: Decision = {
			id: 'act_q_form',
			requestId: 'req_q_form',
			runId: 'run_q_form',
			workflowId: 'wf_form',
			workflowName: 'Compliance review',
			spaceId: m.spaces.finance,
			spacePath: 'Finance',
			question: 'Provide compliance details',
			why: null,
			facts: [{ label: 'Case', value: '#C-9' }],
			questionKey: 'wf_form/ask_form',
			factValues: { case: '#C-9' },
			warning: null,
			answer: {
				kind: 'form',
				schema: {
					notes: { type: 'string', required: true, label: 'Notes', order: 1 }
				}
			},
			bulk: false,
			assignee: null,
			deadline: null,
			askedAt: new Date().toISOString(),
			status: 'open',
			answered: null
		};
		await interceptApiStatus(
			page,
			'/api/runtime/operations/queues',
			200,
			{ success: true, data: { items: [q] } },
			'GET'
		);
		await interceptApiStatus(
			page,
			'/api/runtime/operations/requests/query',
			200,
			{ success: true, data: { items: [formDecision], counts: { me: 1, team: 0, all: 1 } } },
			'POST'
		);

		await open(page, '/waiting/questions/wf_form/ask_form');
		await expect(page.getByTestId('question-decision-row')).toHaveCount(1);
		await expect(page.getByTestId('row-checkbox')).toHaveCount(0);
		await expect(page.getByTestId('row-answer-btn')).toHaveCount(0);
		await expect(page.getByRole('link', { name: 'Open' })).toHaveAttribute(
			'href',
			'/waiting?d=act_q_form'
		);
		await clearApiIntercepts(page);
	});

	test('filtered empty state copy and LoadError recovery on /waiting/questions', async ({
		page
	}) => {
		const m = loadManifest();
		await open(
			page,
			`/waiting/questions/${m.decisions.questionKey}?everyone=1&f.vendor=NONEXISTENT`
		);
		await expect(page.getByTestId('question-filtered-empty')).toHaveText(
			'Nothing waiting matches. Turn a filter off to see the rest.'
		);

		await interceptApiStatus(
			page,
			'/api/runtime/operations/queues',
			500,
			{ success: false, error: 'server_error', message: 'Failed' },
			'GET'
		);
		await open(page, '/waiting/questions?everyone=1');
		await expect(page.getByTestId('load-error')).toContainText(
			'Waiting questions could not be loaded right now.'
		);
		await clearApiIntercepts(page);
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByTestId('question-row').first()).toBeVisible();
	});

	test('viewer permission gating and single-row 409 INPUT_ALREADY_ANSWERED conflict', async ({
		page
	}) => {
		const m = loadManifest();
		await routePermissions(page, 'viewer');
		await open(page, `/waiting/questions/${m.decisions.questionKey}?everyone=1`);
		await expect(page.getByTestId('edit-question')).toHaveCount(0);
		await expect(page.getByTestId('select-all')).toHaveCount(0);
		await expect(page.getByTestId('row-checkbox')).toHaveCount(0);
		await expect(page.getByTestId('row-answer-btn')).toHaveCount(0);

		await clearApiIntercepts(page);
		await reload(page);

		const firstId = m.decisions.openIds[0];
		await interceptApiStatus(
			page,
			`/actions/${firstId}/submit`,
			409,
			{
				success: false,
				error: 'INPUT_ALREADY_ANSWERED',
				message: 'Someone answered this already.'
			},
			'POST'
		);

		const firstRow = page.getByTestId('question-decision-row').first();
		await firstRow.getByTestId('row-answer-btn').filter({ hasText: 'Approve' }).click();
		await expect(page.getByTestId('question-error')).toHaveText('Someone answered this already.');
		await clearApiIntercepts(page);
	});

	test('bulk answer invalid items surface question-error without a 0-run green banner', async ({
		page
	}) => {
		const m = loadManifest();
		await open(page, `/waiting/questions/${m.decisions.questionKey}?everyone=1`);

		await interceptApiStatus(
			page,
			'/api/runtime/operations/requests/submit-batch',
			200,
			{
				success: true,
				data: {
					answered: [],
					alreadyAnswered: [],
					invalid: [{ decisionId: m.decisions.openIds[0], code: 'INPUT_INVALID_PAYLOAD' }]
				}
			},
			'POST'
		);

		await page.getByTestId('row-checkbox').first().check();
		await page.getByTestId('bulk-answer-btn').filter({ hasText: 'Approve' }).click();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect(page.getByTestId('bulk-undo')).toHaveCount(0, { timeout: 10_000 });
		await expect(page.getByTestId('bulk-bar')).toHaveCount(0);
		await expect(page.getByTestId('question-error')).toBeVisible();
		await clearApiIntercepts(page);
	});
});
