import '../../routes/layout.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { Decision, DecisionQuestion } from '#lib/api/types.js';
import { app } from '#lib/app/app.svelte.js';
import {
	PENDING_BULK_STORAGE_KEY,
	clearPendingBulk,
	replayPendingBulkAnswers
} from '#lib/app/pending-bulk.js';
import { session } from '#lib/app/session.svelte.js';
import { SubscriptionManager } from '#lib/live/subscriptions.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import QuestionDetailView from './QuestionDetailView.svelte';

const { mockState, mockGoto } = vi.hoisted(() => ({
	mockState: { url: new URL('http://localhost/waiting/questions/wf_1/ask_split') },
	mockGoto: vi.fn<(...args: unknown[]) => Promise<void>>()
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockState.url;
		},
		params: {}
	}
}));

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: () => {}
}));

function makeDecision(index: number): Decision {
	return {
		id: `dec_${index}`,
		requestId: `req_${index}`,
		runId: `run_${index}`,
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spaceId: 'sp_ops',
		spacePath: 'Operations',
		question: 'Ship order in two parts?',
		why: null,
		facts: [{ label: 'Order', value: `#${1000 + index}` }],
		questionKey: 'wf_1/ask_split',
		factValues: { order: `#${1000 + index}` },
		warning: null,
		answer: {
			kind: 'choice',
			field: 'decision',
			options: [
				{ value: 'split', label: 'Split it', effect: null },
				{ value: 'wait', label: 'Wait', effect: null }
			],
			default: null
		},
		bulk: true,
		assignee: { kind: 'person', personId: 'u1', name: 'Ada' },
		deadline: null,
		askedAt: '2026-11-27T11:00:00Z',
		status: 'open',
		answered: null
	};
}

function makeQuestion(open: number): DecisionQuestion {
	return {
		key: 'wf_1/ask_split',
		question: 'Ship order in two parts?',
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spacePath: 'Operations',
		open,
		oldestAt: '2026-11-27T11:00:00Z',
		facts: [{ key: 'order', label: 'Order', type: 'text' }],
		answers: [
			{ value: 'split', label: 'Split it', effect: null },
			{ value: 'wait', label: 'Wait', effect: null }
		],
		canEdit: false
	};
}

describe('QuestionDetailView bulk batch chunking & invalid reason surfacing (R2-2)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		clearPendingBulk();
		const manager = new SubscriptionManager({ sendTopics: async () => {} });
		installLiveClient({
			manager,
			connection: { state: 'live' } as never,
			clientId: 'test',
			start: () => {},
			stop: () => {},
			onState: () => () => {},
			onAny: () => () => {}
		});
		mockGoto.mockReset().mockResolvedValue(undefined);
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 't1',
			name: 'Acme',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'UTC',
			host: 'https://acme.runtara.com',
			me: { id: 'u1', name: 'Ada', initials: 'AD', teamIds: [] }
		};
	});

	afterEach(() => {
		vi.useRealTimers();
		clearPendingBulk();
	});

	it('chunks >200 selected rows into <=200 slices with indexed operationIds and aggregates results', async () => {
		vi.useFakeTimers();
		const items = Array.from({ length: 205 }, (_, i) => makeDecision(i + 1));

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion(205)] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items, counts: { me: 205, team: 0 } },
			cursor: '1'
		});

		const answerManySpy = vi.spyOn(core, 'answerMany').mockImplementation((req) => {
			const answered = req.answers.map((a) => ({
				...items.find((d) => d.id === a.decisionId)!,
				status: 'answered' as const,
				answered: {
					value: 'split',
					label: 'Split it',
					note: null,
					by: 'u1',
					at: '2026-11-27T12:00:00Z'
				}
			}));
			return Promise.resolve({
				data: { answered, alreadyAnswered: [], invalid: [] },
				cursor: '2'
			});
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		await vi.advanceTimersByTimeAsync(5000);
		await expect.poll(() => answerManySpy.mock.calls.length).toBe(2);

		const firstCall = answerManySpy.mock.calls[0][0];
		const secondCall = answerManySpy.mock.calls[1][0];
		expect(firstCall.answers).toHaveLength(200);
		expect(secondCall.answers).toHaveLength(5);
		expect(firstCall.operationId).toMatch(/:0$/);
		expect(secondCall.operationId).toBe(firstCall.operationId.replace(/:0$/, ':1'));

		await expect
			.element(screen.getByTestId('bulk-bar'))
			.toMatchTextContent(/Split it for 205 runs\./);
		await screen.unmount();
	});

	it('stops early on fatal chunk error while preserving completed chunk progress in resolvedRows', async () => {
		vi.useFakeTimers();
		const items = Array.from({ length: 205 }, (_, i) => makeDecision(i + 1));

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion(205)] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items, counts: { me: 205, team: 0 } },
			cursor: '1'
		});

		const answerManySpy = vi
			.spyOn(core, 'answerMany')
			.mockImplementationOnce((req) =>
				Promise.resolve({
					data: {
						answered: req.answers.map((a) => ({
							...items.find((d) => d.id === a.decisionId)!,
							status: 'answered' as const,
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						})),
						alreadyAnswered: [],
						invalid: []
					},
					cursor: '2'
				})
			)
			.mockRejectedValueOnce(new ApiRequestError(400, 'BAD_REQUEST', 'Batch chunk rejected.'));

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		await vi.advanceTimersByTimeAsync(5000);
		await expect.poll(() => answerManySpy.mock.calls.length).toBe(2);

		await expect
			.element(screen.getByTestId('question-error'))
			.toMatchTextContent(/Batch chunk rejected\. \(200 runs already sent\.\)/);
		// Chunk 1 row stays answered; chunk 2 row rolls back to open.
		const rows = screen.getByTestId('question-decision-row');
		await expect.element(rows.nth(0)).toHaveAttribute('data-status', 'answered');
		await expect.element(rows.nth(200)).toHaveAttribute('data-status', 'open');
		await screen.unmount();
	});

	it('surfaces inv.reason for invalid items including duplicate_decision_id', async () => {
		vi.useFakeTimers();
		const d1 = makeDecision(1);
		const d2 = makeDecision(2);

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion(2)] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: {
				answered: [],
				alreadyAnswered: [],
				invalid: [
					{
						decisionId: 'dec_1',
						code: 'duplicate_decision_id',
						reason: 'Duplicate decision id in request'
					} as never,
					{
						decisionId: 'dec_2',
						code: 'INPUT_INVALID_PAYLOAD',
						reason: 'Missing approval reason'
					} as never
				]
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		await vi.advanceTimersByTimeAsync(5000);
		await expect
			.element(screen.getByTestId('question-error'))
			.toMatchTextContent(/#1001 \(Duplicate decision id in request\)/);
		await expect
			.element(screen.getByTestId('question-error'))
			.toMatchTextContent(/#1002 \(Missing approval reason\)/);
		await screen.unmount();
	});

	it('persists >200 items as <=200 chunked entries, preserves remaining chunks on mid-batch 503, and replays via replayPendingBulkAnswers', async () => {
		vi.useFakeTimers();
		const items = Array.from({ length: 401 }, (_, i) => makeDecision(i + 1));

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion(401)] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items, counts: { me: 401, team: 0 } },
			cursor: '1'
		});

		const answerManySpy = vi
			.spyOn(core, 'answerMany')
			// Chunk 0 succeeds (200 items)
			.mockImplementationOnce((req) =>
				Promise.resolve({
					data: {
						answered: req.answers.map((a) => ({
							...items.find((d) => d.id === a.decisionId)!,
							status: 'answered' as const,
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						})),
						alreadyAnswered: [],
						invalid: []
					},
					cursor: '2'
				})
			)
			// Chunk 1 hits 503 maintenance
			.mockRejectedValueOnce(new ApiRequestError(503, 'unavailable', 'Runtara is updating.'))
			// Replay sends Chunk 1 (200 items) and Chunk 2 (1 item)
			.mockImplementation((req) =>
				Promise.resolve({
					data: {
						answered: req.answers.map((a) => ({
							...items.find((d) => d.id === a.decisionId)!,
							status: 'answered' as const,
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:01:00Z'
							}
						})),
						alreadyAnswered: [],
						invalid: []
					},
					cursor: '3'
				})
			);

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		// Immediately after confirmBulk, outbox has 3 chunked entries (200, 200, 1) with :0, :1, :2
		const initialOutbox = JSON.parse(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!) as Array<{
			req: { operationId: string; answers: unknown[] };
		}>;
		expect(initialOutbox).toHaveLength(3);
		expect(initialOutbox.map((e) => e.req.answers.length)).toEqual([200, 200, 1]);
		expect(initialOutbox[0].req.operationId).toMatch(/:0$/);
		expect(initialOutbox[1].req.operationId).toMatch(/:1$/);
		expect(initialOutbox[2].req.operationId).toMatch(/:2$/);
		const baseOpId = initialOutbox[0].req.operationId.replace(/:0$/, '');

		// Flush fires -> Chunk 0 succeeds (removed from outbox), Chunk 1 throws 503 -> :1 and :2 remain
		await vi.advanceTimersByTimeAsync(5000);
		await expect.poll(() => answerManySpy.mock.calls.length).toBe(2);

		const after503Outbox = JSON.parse(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!) as Array<{
			req: { operationId: string; answers: unknown[] };
		}>;
		expect(after503Outbox).toHaveLength(2);
		expect(after503Outbox.map((e) => e.req.operationId)).toEqual([
			`${baseOpId}:1`,
			`${baseOpId}:2`
		]);
		expect(after503Outbox.map((e) => e.req.answers.length)).toEqual([200, 1]);

		// Replay sends only the 2 remaining <=200 chunks with exact original operationIds and clears outbox
		await replayPendingBulkAnswers();
		expect(answerManySpy).toHaveBeenCalledTimes(4);
		expect(answerManySpy.mock.calls[2][0].operationId).toBe(`${baseOpId}:1`);
		expect(answerManySpy.mock.calls[2][0].answers).toHaveLength(200);
		expect(answerManySpy.mock.calls[3][0].operationId).toBe(`${baseOpId}:2`);
		expect(answerManySpy.mock.calls[3][0].answers).toHaveLength(1);
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeNull();

		await screen.unmount();
	});

	it('keeps rows and headers compact single-line with max-width truncation when many facts include long text or URLs', async () => {
		const longLinkedin =
			'https://www.linkedin.com/in/john-white-executive-officer-avb-inc-scottsdale-arizona-1234567890';
		const longRationale = Array.from(
			{ length: 20 },
			(_, i) =>
				`Paragraph ${i + 1}: Strong buying signal across multi-entity GPO procurement with recent executive sponsorship and ERP modernization.`
		).join('\n\n');
		const blobFact = JSON.stringify({
			$runtaraBlob: 'blob_prospect_brief_12345678',
			filename: 'prospect-brief.pdf',
			contentType: 'application/pdf',
			sizeBytes: 42000
		});

		const factsMeta: DecisionQuestion['facts'] = [
			{ key: 'company', label: 'Company', type: 'text' },
			{ key: 'domain', label: 'Domain', type: 'text' },
			{ key: 'full_name', label: 'Full name', type: 'text' },
			{ key: 'role', label: 'Role', type: 'text' },
			{ key: 'email', label: 'Email', type: 'text' },
			{ key: 'location', label: 'Location', type: 'text' },
			{ key: 'wedge', label: 'Wedge', type: 'text' },
			{ key: 'fit_score', label: 'Fit score', type: 'number' },
			{ key: 'pe_backed', label: 'Pe backed', type: 'text' },
			{ key: 'linkedin', label: 'Linkedin', type: 'text' },
			{ key: 'rationale', label: 'Fit rationale', type: 'text' },
			{ key: 'brief', label: 'Brief', type: 'text' }
		];

		const question: DecisionQuestion = {
			...makeQuestion(1),
			question: 'Gtm prospect review',
			workflowName: 'GTM Prospect Review Card',
			facts: factsMeta,
			answers: []
		};

		const decision: Decision = {
			...makeDecision(1),
			question: 'Gtm prospect review',
			workflowName: 'GTM Prospect Review Card',
			answer: {
				kind: 'form',
				schema: { notes: { type: 'string', label: 'Notes' } }
			},
			bulk: false,
			facts: [
				{ label: 'Company', value: 'AVB Inc.' },
				{ label: 'Domain', value: 'avb.net' },
				{ label: 'Full name', value: 'John White' },
				{ label: 'Role', value: 'CO - Chief Executive Officer' },
				{ label: 'Email', value: 'john.white@avb.net' },
				{ label: 'Location', value: 'Scottsdale, United States' },
				{ label: 'Wedge', value: 'us_gpo' },
				{ label: 'Fit score', value: '10' },
				{ label: 'Pe backed', value: 'No' },
				{ label: 'Linkedin', value: longLinkedin },
				{ label: 'Fit rationale', value: longRationale },
				{ label: 'Brief', value: blobFact }
			],
			factValues: {
				company: 'AVB Inc.',
				domain: 'avb.net',
				full_name: 'John White',
				role: 'CO - Chief Executive Officer',
				email: 'john.white@avb.net',
				location: 'Scottsdale, United States',
				wedge: 'us_gpo',
				fit_score: 10,
				pe_backed: 'No',
				linkedin: longLinkedin,
				rationale: longRationale,
				brief: blobFact
			}
		};

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [question] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [decision], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByText('AVB Inc.')).toBeVisible();

		const headerRow = screen.container.querySelector('thead tr')!;
		const bodyRow = screen.container.querySelector('[data-testid="question-decision-row"]')!;
		expect(headerRow.getBoundingClientRect().height).toBeLessThan(48);
		expect(bodyRow.getBoundingClientRect().height).toBeLessThan(56);

		// Long URL & long multi-paragraph text are visually capped to max-w-60 (240px) with full DOM text & title
		const cells = Array.from(bodyRow.querySelectorAll('td'));
		const linkedinCell = cells[9].querySelector('span')!;
		const rationaleCell = cells[10].querySelector('span')!;
		const briefCell = cells[11].querySelector('span')!;

		expect(linkedinCell.textContent).toBe(longLinkedin);
		expect(linkedinCell.getAttribute('title')).toBe(longLinkedin);
		expect(linkedinCell.getBoundingClientRect().width).toBeLessThanOrEqual(241);
		expect(getComputedStyle(linkedinCell).textOverflow).toBe('ellipsis');
		expect(getComputedStyle(linkedinCell).whiteSpace).toBe('nowrap');

		expect(rationaleCell.textContent).toBe(longRationale);
		expect(rationaleCell.getAttribute('title')).toBe(longRationale);
		expect(rationaleCell.getBoundingClientRect().width).toBeLessThanOrEqual(241);
		expect(rationaleCell.getBoundingClientRect().height).toBeLessThan(30);

		// Serialized blob ref facts display their filename rather than raw JSON
		expect(briefCell.textContent).toBe('prospect-brief.pdf');

		// Table stays horizontally scrollable inside its region rather than squeezing columns
		const region = screen.container.querySelector(
			'[role="region"][aria-label="Waiting decisions"]'
		)!;
		expect(region.scrollWidth).toBeGreaterThan(region.clientWidth);

		await screen.unmount();
	});
});
