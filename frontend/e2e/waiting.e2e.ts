import { expect, test } from '@playwright/test';
import type { Decision } from '../src/lib/api/types';
import {
	acquireSerialLock,
	answerDecision,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	open,
	releaseSerialLock,
	startRun,
	topicsHeld,
	waitForDecisionForRun
} from './helpers';

test.describe.configure({ mode: 'serial' });
test.beforeAll(() => acquireSerialLock());
test.afterAll(() => releaseSerialLock());

test.describe('Baseline', () => {
	test('Waiting on everyone → answer a real decision with a note', async ({ page }) => {
		const m = loadManifest();
		const runId = await startRun(m.workflows.approval, {
			vendor: 'Alpine Lamp Co',
			amount: 240,
			slot: 'c',
			question: 'Approve Alpine Lamp Co invoice (€240)?'
		});
		const decision = await waitForDecisionForRun(runId);

		await open(page, `/waiting?everyone=1&d=${decision.id}`);
		await expect(page.getByTestId('decision-question')).toBeVisible();
		await expect(page.getByTestId('decision')).toContainText('Approve Alpine Lamp Co invoice');
		await expect(page.getByTestId('option')).toHaveText(['Approve', 'Reject']);

		// No default on the step: nothing is preselected.
		await expect(page.getByTestId('send-answer')).toBeDisabled();
		await page.getByTestId('option').first().click();
		await expect(page.getByTestId('send-answer')).toBeEnabled();
		await page.getByRole('textbox').fill('Verified with finance.');
		await page.getByTestId('send-answer').click();

		await expect(page.getByTestId('answered')).toContainText(
			'Approve. The run carried on from where it was waiting.'
		);
		await expect(page.getByRole('link', { name: 'Open the run' })).toHaveAttribute(
			'href',
			`/runs/${runId}`
		);
	});

	test('deep-link ?d= loads decision directly and view mode toggles to By question and back', async ({
		page
	}) => {
		const m = loadManifest();
		const decisionId = m.decisions.openIds[0];
		await open(page, `/waiting?everyone=1&d=${decisionId}`);
		await expect(page.getByTestId('decision-question')).toBeVisible();
		await expect(page.locator('[data-testid="inbox-row"][aria-current="true"]')).toHaveCount(1);

		await page.getByRole('radio', { name: 'By question' }).click();
		await expect(page).toHaveURL('/waiting/questions?everyone=1');
		await expect(page.getByTestId('questions-list')).toBeVisible();

		await page.getByRole('radio', { name: 'One by one' }).click();
		await expect(page).toHaveURL('/waiting?everyone=1');
		await expect(page.getByTestId('inbox')).toBeVisible();
	});

	test('keyboard Arrow navigation in choice radiogroup changes primary CTA label', async ({
		page
	}) => {
		await open(page, '/waiting?everyone=1');
		const firstOpt = page.getByTestId('option').first();
		const secondOpt = page.getByTestId('option').nth(1);
		await firstOpt.click();
		await expect(firstOpt).toHaveAttribute('aria-checked', 'true');
		await expect(page.getByTestId('send-answer')).toHaveText('Approve');

		await firstOpt.focus();
		await page.keyboard.press('ArrowRight');
		await expect(secondOpt).toHaveAttribute('aria-checked', 'true');
		await expect(page.getByTestId('send-answer')).toHaveText('Reject');

		await page.keyboard.press('Home');
		await expect(firstOpt).toHaveAttribute('aria-checked', 'true');
		await expect(page.getByTestId('send-answer')).toHaveText('Approve');
	});

	test('P0-08 live SSE decision.answered updates open decision pane immediately', async ({
		page
	}) => {
		const m = loadManifest();
		const runId = await startRun(m.workflows.approval, {
			vendor: 'External Answer Co',
			amount: 199,
			slot: 'd',
			question: 'Approve External Answer Co?'
		});
		const decision = await waitForDecisionForRun(runId);

		await open(page, `/waiting?everyone=1&d=${decision.id}`);
		await expect(page.getByTestId('decision')).toContainText('Approve External Answer Co?');
		await expect.poll(() => topicsHeld(page)).toContain('decisions:all');

		await answerDecision(decision, { decision: 'reject' });

		await expect(page.getByTestId('decision-error')).toHaveText('Someone answered this already.', {
			timeout: 15_000
		});
		await expect(page.getByTestId('answered')).toContainText('Reject.');
		await expect(page.getByTestId('send-answer')).toHaveCount(0);
	});

	test('DecisionForm full submission with defaults, optional field, and note', async ({ page }) => {
		const m = loadManifest();
		const formDecision: Decision = {
			id: 'act_form_submit',
			requestId: 'req_form_submit',
			runId: 'run_form_submit',
			workflowId: m.workflows.approval,
			workflowName: 'Approve credit memo',
			spaceId: m.spaces.finance,
			spacePath: 'Finance',
			question: 'Approve expedited credit memo?',
			why: 'Needs manual details.',
			facts: [{ label: 'Amount', value: '€420' }],
			questionKey: `${m.workflows.approval}/ask_credit`,
			factValues: {},
			warning: null,
			answer: {
				kind: 'form',
				schema: {
					tier: {
						type: 'string',
						required: true,
						label: 'Tier',
						enum: ['standard', 'urgent'],
						default: 'urgent',
						order: 1
					},
					reason: {
						type: 'string',
						required: true,
						label: 'Reason',
						order: 2
					},
					ref: {
						type: 'string',
						required: false,
						label: 'Reference',
						order: 3
					}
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
			'/api/runtime/operations/requests/query',
			200,
			{ success: true, data: { counts: { me: 1, team: 0, all: 1 }, items: [formDecision] } },
			'POST'
		);
		await interceptApiStatus(
			page,
			'/actions/act_form_submit/submit',
			200,
			{
				success: true,
				data: {
					acceptedAt: new Date().toISOString(),
					receiptId: 'rc_1',
					requestId: 'req_form_submit',
					decision: {
						...formDecision,
						status: 'answered',
						answered: {
							value: { tier: 'urgent', reason: 'Fast track' },
							label: 'Answered',
							note: 'Checked',
							by: 'local',
							at: new Date().toISOString()
						}
					}
				}
			},
			'POST'
		);

		await open(page, '/waiting');
		await expect(page.getByTestId('decision-form')).toBeVisible();
		await expect(page.getByTestId('send-answer')).toHaveText('Send the answer');
		await page.getByTestId('send-answer').click();
		await expect(page.getByText('Reason is required.')).toBeVisible();
		await expect(page.getByLabel('Tier')).toHaveValue('urgent');
		await expect(page.getByLabel('Reference (optional)')).toBeVisible();

		await page.getByLabel('Reason').fill('Fast track');
		await page.getByLabel('Note').fill('Checked');
		await expect(page.getByTestId('send-answer')).toBeEnabled();
		await page.getByTestId('send-answer').click();

		await expect(page.getByTestId('answered')).toContainText(
			'Answered. The run carried on from where it was waiting.'
		);
		await clearApiIntercepts(page);
	});

	test('DecisionForm blur validation, integer check, and un-defaulted required select', async ({
		page
	}) => {
		const m = loadManifest();
		const formDecision: Decision = {
			id: 'act_form_val',
			requestId: 'req_form_val',
			runId: 'run_form_val',
			workflowId: m.workflows.approval,
			workflowName: 'Approve restock',
			spaceId: m.spaces.operations,
			spacePath: 'Operations',
			question: 'Restock validation check?',
			why: null,
			facts: [],
			questionKey: `${m.workflows.approval}/ask_restock`,
			factValues: {},
			warning: null,
			answer: {
				kind: 'form',
				schema: {
					qty: {
						type: 'integer',
						required: true,
						label: 'Quantity',
						order: 1
					},
					carrier: {
						type: 'string',
						required: true,
						label: 'Carrier',
						enum: ['dhl', 'ups'],
						order: 2
					}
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
			'/api/runtime/operations/requests/query',
			200,
			{ success: true, data: { counts: { me: 1, team: 0, all: 1 }, items: [formDecision] } },
			'POST'
		);

		await open(page, '/waiting');
		const qty = page.getByLabel('Quantity');
		const carrier = page.getByLabel('Carrier');
		const send = page.getByTestId('send-answer');

		await expect(carrier).toHaveValue('');
		await expect(carrier.locator('option:checked')).toHaveText('Select…');
		await send.click();
		await expect(qty.locator('..').getByRole('alert')).toHaveText('Quantity is required.');

		const qtyAlert = qty.locator('..').getByRole('alert');
		await qty.fill('1.5');
		await qty.press('Tab');
		await expect(qtyAlert).toHaveText('Quantity must be a whole number.');

		await qty.fill('');
		await qty.press('Tab');
		await expect(qtyAlert).toHaveText('Quantity is required.');

		await qty.fill('2');
		await carrier.selectOption('ups');
		await expect(send).toBeEnabled();
		await clearApiIntercepts(page);
	});

	test('note has 2000-char limit and no-timeout decision displays single deadline line', async ({
		page
	}) => {
		const m = loadManifest();
		const noTimeoutDecision: Decision = {
			id: 'act_no_timeout',
			requestId: 'req_no_timeout',
			runId: 'run_no_timeout',
			workflowId: m.workflows.approval,
			workflowName: 'Approve write-off',
			spaceId: m.spaces.finance,
			spacePath: 'Finance',
			question: 'Approve indefinite wait?',
			why: null,
			facts: [],
			questionKey: `${m.workflows.approval}/ask_indef`,
			factValues: {},
			warning: null,
			answer: {
				kind: 'choice',
				field: 'decision',
				default: 'approve',
				options: [{ value: 'approve', label: 'Approve', effect: null }]
			},
			bulk: false,
			assignee: { kind: 'person', personId: 'local', name: 'Local User' },
			deadline: null,
			askedAt: new Date().toISOString(),
			status: 'open',
			answered: null
		};
		await interceptApiStatus(
			page,
			'/api/runtime/operations/requests/query',
			200,
			{ success: true, data: { counts: { me: 1, team: 0, all: 1 }, items: [noTimeoutDecision] } },
			'POST'
		);

		await open(page, '/waiting');
		await expect(page.getByTestId('decision').locator('textarea')).toHaveAttribute(
			'maxlength',
			'2000'
		);
		await expect(page.getByTestId('deadline')).toHaveText([
			'The run keeps waiting until someone answers.'
		]);
		await clearApiIntercepts(page);
	});
});
