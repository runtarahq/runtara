import '../../routes/layout.css';
import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, onboarding } from '#lib/api/client.js';
import type { Decision, DecisionQuestion } from '#lib/api/types.js';
import { app, loadApp } from '#lib/app/app.svelte.js';
import {
	clearPendingBulk,
	PENDING_BULK_STORAGE_KEY,
	replayPendingBulkAnswers
} from '#lib/app/pending-bulk.js';
import { session } from '#lib/app/session.svelte.js';
import {
	WAITING_OPTIMISTIC_EVENT,
	WAITING_OPTIMISTIC_SETTLED_EVENT
} from '#lib/domain/decisions.js';
import { SubscriptionManager } from '#lib/live/subscriptions.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import DecisionView from './DecisionView.svelte';
import QuestionDetailView from './QuestionDetailView.svelte';
import QuestionPreviewTable from './QuestionPreviewTable.svelte';
import QuestionsListView from './QuestionsListView.svelte';
import WaitingView from './WaitingView.svelte';

const { mockState, mockGoto, mockBeforeNavigateCallbacks } = vi.hoisted(() => ({
	mockState: {
		url: new URL('http://localhost/waiting'),
		getUrl: null as (() => URL) | null
	},
	mockGoto: vi.fn<(...args: unknown[]) => Promise<void>>(),
	mockBeforeNavigateCallbacks: [] as Array<(nav?: unknown) => void>
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockState.getUrl ? mockState.getUrl() : mockState.url;
		},
		params: {}
	}
}));

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: (cb: (nav?: unknown) => void) => {
		mockBeforeNavigateCallbacks.push(cb);
	}
}));

function makeDecision(overrides: Partial<Decision> = {}): Decision {
	return {
		id: 'dec_1',
		requestId: 'req_1',
		runId: 'run_1042',
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spaceId: 'sp_ops',
		spacePath: 'Operations › Fulfilment',
		question: 'Ship order #1042 in two parts?',
		why: 'One item is out of stock until Friday.',
		facts: [
			{ label: 'Order', value: '#1042' },
			{ label: 'Customer', value: 'Jana Weber' },
			{ label: 'Extra shipping', value: '€6.90' }
		],
		questionKey: 'wf_1/ask_split',
		factValues: { order: '#1042', customer: 'Jana Weber', extra_shipping: 6.9 },
		warning: null,
		answer: {
			kind: 'choice',
			field: 'decision',
			options: [
				{ value: 'split', label: 'Split it', effect: 'Ships today. €6.90 extra.' },
				{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' }
			],
			default: 'split'
		},
		bulk: true,
		assignee: { kind: 'person', personId: 'u1', name: 'Owner' },
		deadline: null,
		askedAt: '2026-11-27T11:00:00Z',
		status: 'open',
		answered: null,
		...overrides
	};
}

function makeQuestion(overrides: Partial<DecisionQuestion> = {}): DecisionQuestion {
	return {
		key: 'wf_1/ask_split',
		question: 'Ship order [Order] in two parts?',
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spacePath: 'Operations › Fulfilment',
		open: 2,
		oldestAt: '2026-11-27T11:00:00Z',
		facts: [
			{ key: 'order', label: 'Order', type: 'text' },
			{ key: 'customer', label: 'Customer', type: 'text' },
			{ key: 'extra_shipping', label: 'Extra shipping', type: 'money' }
		],
		answers: [
			{ value: 'split', label: 'Split it', effect: 'Ships today.' },
			{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' }
		],
		canEdit: true,
		...overrides
	};
}

function installTestLive() {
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
	return manager;
}

describe('Waiting on Me (M3.3 & M3.4)', () => {
	let manager: SubscriptionManager;

	beforeEach(() => {
		vi.restoreAllMocks();
		clearPendingBulk();
		mockGoto.mockReset();
		mockBeforeNavigateCallbacks.length = 0;
		mockState.getUrl = null;
		mockState.url = new URL('http://localhost/waiting');
		manager = installTestLive();
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'owner@acme.example',
			name: 'Owner',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 't1',
			name: 'Acme',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'https://acme.runtara.com',
			me: { id: 'u1', name: 'Owner', initials: 'OW', teamIds: ['t_ops'] }
		};
	});

	afterEach(() => {
		vi.useRealTimers();
	});

	it('DecisionForm & DecisionView initialize f.default, select placeholder, and validate required fields (P0-09)', async () => {
		const formDecision = makeDecision({
			id: 'dec_form',
			answer: {
				kind: 'form',
				schema: {
					mode: { type: 'string', required: true, enum: ['fast', 'slow'], default: 'fast' },
					priority: { type: 'string', required: true, enum: ['low', 'high'] },
					reason: { type: 'string', required: true, label: 'Reason' }
				}
			}
		});
		const onsubmit = vi.fn();
		const screen = await render(DecisionView, { decision: formDecision, onsubmit });

		const selects = screen.container.querySelectorAll('select');
		expect(selects[0].value).toBe('fast');
		await screen.getByTestId('send-answer').click();
		expect(onsubmit).not.toHaveBeenCalled();
		await expect.element(screen.getByText('Reason is required.')).toBeVisible();

		const reasonInput = screen.getByRole('textbox', { name: /reason/i });

		await screen.getByRole('combobox', { name: /priority/i }).selectOptions('high');
		await reasonInput.fill('Urgent shipment');
		await expect.element(screen.getByTestId('send-answer')).toBeEnabled();
		await screen.getByTestId('send-answer').click();
		expect(onsubmit).toHaveBeenCalledWith(
			{ mode: 'fast', priority: 'high', reason: 'Urgent shipment' },
			''
		);
	});

	it('DecisionView supports preview mode, radiogroup Arrow keys, and responsive stacking (P2-02, P2-05)', async () => {
		const d = makeDecision();
		const onsubmit = vi.fn();
		const screen = await render(DecisionView, {
			decision: d,
			preview: true,
			onsubmit
		});

		// Preview renders text rather than navigation links for workflow/run.
		expect(screen.container.querySelectorAll('a')).toHaveLength(0);
		const firstOpt = screen.getByTestId('option').first();
		await expect.element(firstOpt).toHaveAttribute('tabindex', '0');
		firstOpt.element().focus();
		await userEvent.keyboard('{ArrowRight}');
		const secondOpt = screen.getByTestId('option').nth(1);
		await expect.element(secondOpt).toHaveAttribute('aria-checked', 'true');
		await expect.element(secondOpt).toHaveAttribute('tabindex', '0');

		// Clicking submit in preview mode does not call onsubmit.
		await screen.getByTestId('send-answer').click();
		expect(onsubmit).not.toHaveBeenCalled();

		const rg = screen.getByRole('radiogroup', { name: 'Answers' }).element();
		expect(rg.classList.contains('grid-cols-1')).toBe(true);
	});

	it('DecisionView names the record the question is about by its run label', async () => {
		const screen = await render(DecisionView, {
			decision: makeDecision({ runLabel: 'SO-24103' }),
			preview: true,
			onsubmit: vi.fn()
		});
		await expect.element(screen.getByTestId('decision-label')).toBeVisible();
		expect(screen.getByTestId('decision-label').element().textContent).toContain('SO-24103');
		await screen.unmount();
	});

	it('QuestionPreviewTable renders first maxFacts columns and Waiting age', async () => {
		const screen = await render(QuestionPreviewTable, {
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'Jana' },
				{ label: 'Total', value: '€90' },
				{ label: 'Extra', value: 'Hidden' }
			],
			askedAt: null,
			maxFacts: 3
		});

		const headers = screen.container.querySelectorAll('th');
		expect(headers).toHaveLength(4);
		await expect.element(page.getByText('Hidden')).not.toBeInTheDocument();
		await expect.element(page.getByText('just now')).toBeVisible();
	});

	it('DecisionView renders fallback deadline wording and clickable http/https links in facts', async () => {
		const decision = makeDecision({
			facts: [
				{ label: 'Order', value: 'https://odoo.example/web#id=42' },
				{ label: 'Notes', value: 'Check https://shop.example/orders/42. Not javascript:alert(1)' }
			],
			deadline: { at: '2026-11-28T09:00:00Z', onTimeout: 'fallback' }
		});
		const screen = await render(DecisionView, {
			decision,
			timeZone: 'UTC',
			onsubmit: vi.fn()
		});

		await expect
			.element(screen.getByTestId('deadline').first())
			.toMatchTextContent(/the run carries on with its fallback\./);
		const links = screen.container.querySelectorAll('dl a');
		expect(links).toHaveLength(2);
		expect(links[0].getAttribute('href')).toBe('https://odoo.example/web#id=42');
		expect(links[0].getAttribute('target')).toBe('_blank');
		expect(links[0].getAttribute('rel')).toBe('noopener noreferrer');
		expect(links[1].getAttribute('href')).toBe('https://shop.example/orders/42');
		await screen.unmount();
	});

	it('WaitingView pins submitted decision without ?d= (P0-06), shows aria-current (P2-04), and handles My teams empty copy (P1-14)', async () => {
		const d1 = makeDecision({ id: 'dec_1', question: 'Ship order #1042?' });
		const d2 = makeDecision({ id: 'dec_2', question: 'Pay Nordlicht bill?' });
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'answer').mockResolvedValue({
			data: {
				acceptedAt: '2026-11-27T12:00:00Z',
				receiptId: 'rcpt_1',
				requestId: 'req_1',
				decision: {
					...d1,
					status: 'answered',
					answered: {
						value: 'split',
						label: 'Split it',
						note: null,
						by: 'u1',
						at: '2026-11-27T12:00:00Z'
					}
				}
			},
			cursor: '2'
		});

		const screen = await render(WaitingView);
		await expect
			.element(screen.getByTestId('inbox-row').first())
			.toHaveAttribute('aria-current', 'true');

		await screen.getByTestId('send-answer').click();
		await expect.element(screen.getByTestId('answered')).toBeVisible();
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('Ship order #1042?');

		// Empty My teams wording (P1-14).
		await screen.unmount();
		mockState.url = new URL('http://localhost/waiting?team=1');
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '3'
		});
		const teamScreen = await render(WaitingView);
		await expect
			.element(teamScreen.getByTestId('inbox-empty'))
			.toHaveTextContent('Nothing is waiting on your teams.');
	});

	it('WaitingView shows "Someone answered this already." on 409 (P0-07) and live SSE decision.answered (P0-08)', async () => {
		const d1 = makeDecision({ id: 'dec_1' });
		const answeredD1 = makeDecision({
			id: 'dec_1',
			status: 'answered',
			answered: { value: 'wait', label: 'Wait', note: null, by: 'u2', at: '2026-11-27T12:01:00Z' }
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'answer').mockRejectedValue(
			new ApiRequestError(409, 'INPUT_ALREADY_ANSWERED', 'Already answered')
		);
		vi.spyOn(core, 'decision').mockResolvedValue({ data: answeredD1, cursor: '2' });

		const screen = await render(WaitingView);
		await screen.getByTestId('send-answer').click();

		const err = screen.getByTestId('decision-error');
		await expect.element(err).toHaveTextContent('Someone answered this already.');
		expect(err.element().classList.contains('text-failed-text')).toBe(true);
		await expect.element(screen.getByTestId('answered')).toBeVisible();

		// P0-08: live SSE decision.answered updates an open decision immediately.
		await screen.unmount();
		const d2 = makeDecision({ id: 'dec_2', question: 'Live SSE question?' });
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d2], counts: { me: 1, team: 0 } },
			cursor: '10'
		});
		const liveScreen = await render(WaitingView);
		await expect
			.element(liveScreen.getByTestId('decision-question'))
			.toHaveTextContent('Live SSE question?');
		manager.handleEvent({
			cursor: '11',
			at: '2026-11-27T12:02:00Z',
			topics: ['decisions:me'],
			type: 'decision.answered',
			data: {
				decision: {
					...d2,
					status: 'answered',
					answered: {
						value: 'split',
						label: 'Split it',
						note: null,
						by: 'u2',
						at: '2026-11-27T12:02:00Z'
					}
				}
			}
		});
		await expect
			.element(liveScreen.getByTestId('decision-error'))
			.toHaveTextContent('Someone answered this already.');
		await expect.element(liveScreen.getByTestId('answered')).toBeVisible();
	});

	it('WaitingView shows a live decision.closed as closed, says why, and offers no answer', async () => {
		const d1 = makeDecision({ id: 'dec_1', question: 'Closes while open?' });
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '10'
		});
		const screen = await render(WaitingView);
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('Closes while open?');
		await expect.element(screen.getByTestId('send-answer')).toBeVisible();

		manager.handleEvent({
			cursor: '11',
			at: '2026-11-27T12:02:00Z',
			topics: ['decisions:me'],
			type: 'decision.closed',
			data: { decision: { ...d1, status: 'closed', closureReason: 'expired' } }
		});

		await expect
			.element(screen.getByTestId('closed-reason'))
			.toHaveTextContent('Nobody answered in time.');
		await expect.element(screen.getByTestId('send-answer')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('decision-error')).not.toBeInTheDocument();
		const row = screen.getByTestId('inbox-row');
		await expect.element(row).toHaveAttribute('data-status', 'closed');
		await expect.element(row).toMatchTextContent(/· Closed$/);
	});

	it('QuestionsListView renders QUESTIONS · N with masked template and segment-wise href', async () => {
		mockState.url = new URL('http://localhost/waiting/questions');
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion()] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [makeDecision()], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionsListView);
		await expect.element(screen.getByText('QUESTIONS · 1')).toBeVisible();
		const row = screen.getByTestId('question-row');
		await expect.element(row).toHaveAttribute('href', '/waiting/questions/wf_1/ask_split');
		await expect.element(screen.getByText('Ship order … in two parts?')).toBeVisible();
	});

	it('QuestionDetailView supports 5s Undo (no POST), flush after 5s with conflict banner, and flush on unmount', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€6.90' }
			],
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [
				{ label: 'Order', value: '#1047' },
				{ label: 'Customer', value: 'B' },
				{ label: 'Extra shipping', value: '€12.50' }
			],
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12.5 }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		const answerManySpy = vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [
					{
						...d2,
						status: 'answered',
						answered: {
							value: 'wait',
							label: 'Wait',
							note: null,
							by: 'u2',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				invalid: []
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect
			.element(screen.getByTestId('question-subtitle'))
			.toHaveTextContent('Ship split orders · Operations › Fulfilment · waits on you · 2 waiting');

		// Toggle Show-only chip calls goto with replace: true, reset: false.
		await screen.getByTestId('filter-chip').first().click();
		expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });

		// Select all and confirm bulk answer -> 5s Undo window.
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		await expect.element(screen.getByText('Split it for 2 runs.')).toBeVisible();
		await expect
			.element(screen.getByTestId('question-subtitle'))
			.toHaveTextContent('Ship split orders · Operations › Fulfilment · waits on you · 0 waiting');
		expect(answerManySpy).not.toHaveBeenCalled();

		// Undo within 5s cancels timer and restores open rows.
		await screen.getByTestId('bulk-undo').click();
		await vi.advanceTimersByTimeAsync(5000);
		expect(answerManySpy).not.toHaveBeenCalled();
		await expect
			.element(screen.getByTestId('question-subtitle'))
			.toHaveTextContent('Ship split orders · Operations › Fulfilment · waits on you · 2 waiting');

		// Confirm again and advance 5s -> flushes and shows partial conflict banner.
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		await vi.advanceTimersByTimeAsync(5000);

		expect(answerManySpy).toHaveBeenCalledTimes(1);
		await expect
			.element(screen.getByTestId('bulk-bar'))
			.toHaveTextContent('Split it for 1 run. #1047 was already answered. ×');

		// Start another batch on a fresh render and unmount before 5s -> flushes immediately on destroy.
		await screen.unmount();
		answerManySpy.mockClear();
		const screen2 = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen2.getByTestId('select-all').click();
		await screen2.getByTestId('bulk-answer-btn').first().click();
		await screen2.getByTestId('bulk-confirm-submit').click();
		expect(answerManySpy).not.toHaveBeenCalled();
		await screen2.unmount();
		expect(answerManySpy).toHaveBeenCalledTimes(1);
	});

	it('QuestionDetailView keeps 0 waiting after last-item bulk flush when decisionQuestions omits question', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12.5 }
		});

		const qSpy = vi
			.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({ data: { items: [makeQuestion({ open: 2 })] }, cursor: '1' })
			.mockResolvedValue({ data: { items: [] }, cursor: '2' });
		const dSpy = vi
			.spyOn(core, 'decisions')
			.mockResolvedValueOnce({ data: { items: [d1, d2], counts: { me: 2, team: 0 } }, cursor: '1' })
			.mockResolvedValue({ data: { items: [], counts: { me: 0, team: 0 } }, cursor: '2' });
		vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					},
					{
						...d2,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);
		await vi.advanceTimersByTimeAsync(5000);

		expect(qSpy).toHaveBeenCalledTimes(2);
		expect(dSpy).toHaveBeenCalledTimes(2);
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);
		await expect
			.element(screen.getByTestId('bulk-bar'))
			.toMatchTextContent(/Split it for 2 runs\./);
	});

	it('QuestionDetailView row-answer-btn + SSE decision.answered decrements once and keeps answered row in place', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€6.90' }
			],
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [
				{ label: 'Order', value: '#1047' },
				{ label: 'Customer', value: 'B' },
				{ label: 'Extra shipping', value: '€12.50' }
			],
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12.5 }
		});
		const answeredD1: Decision = {
			...d1,
			status: 'answered',
			answered: {
				value: 'split',
				label: 'Split it',
				note: null,
				by: 'u1',
				at: '2026-11-27T12:00:00Z'
			}
		};

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'answer').mockResolvedValue({
			data: {
				acceptedAt: '2026-11-27T12:00:00Z',
				receiptId: 'rcpt_1',
				requestId: 'req_1',
				decision: answeredD1
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);

		await screen.getByTestId('row-answer-btn').first().click();
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);

		manager.handleEvent({
			cursor: '3',
			at: '2026-11-27T12:00:01Z',
			topics: ['decisions:me'],
			type: 'decision.answered',
			data: { decision: answeredD1 }
		});

		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		const rows = screen.getByTestId('question-decision-row');
		await expect.element(rows.nth(0)).toHaveAttribute('data-status', 'answered');
		await expect.element(rows.nth(0)).toMatchTextContent(/#1042/);
		await expect.element(rows.nth(1)).toHaveAttribute('data-status', 'open');
		await expect.element(rows.nth(1)).toMatchTextContent(/#1047/);
	});

	it('QuestionDetailView drops a decision on SSE decision.closed and lowers the waiting count', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [{ label: 'Order', value: '#1042' }],
			factValues: { order: '#1042' }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [{ label: 'Order', value: '#1047' }],
			factValues: { order: '#1047' }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);

		manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T12:00:01Z',
			topics: ['decisions:me'],
			type: 'decision.closed',
			data: { decision: { ...d1, status: 'closed', closureReason: 'instance_terminated' } }
		});

		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		const rows = screen.getByTestId('question-decision-row');
		await expect.poll(() => rows.elements().length).toBe(1);
		await expect.element(rows.nth(0)).toMatchTextContent(/#1047/);
	});

	it('QuestionDetailView handles double confirmation while prior answerMany flush is pending without crashing', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12.5 }
		});

		vi.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({
				data: { items: [makeQuestion({ open: 2 })] },
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: { items: [makeQuestion({ open: 1 })] },
				cursor: '2'
			})
			.mockResolvedValue({
				data: { items: [] },
				cursor: '3'
			});
		vi.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [d1, d2], counts: { me: 2, team: 0 } },
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: { items: [d2], counts: { me: 1, team: 0 } },
				cursor: '2'
			})
			.mockResolvedValue({
				data: { items: [], counts: { me: 0, team: 0 } },
				cursor: '3'
			});

		let resolveFlush!: (val: Awaited<ReturnType<typeof core.answerMany>>) => void;
		const answerManySpy = vi
			.spyOn(core, 'answerMany')
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveFlush = resolve;
					})
			)
			.mockResolvedValue({
				data: {
					answered: [
						{
							...d2,
							status: 'answered',
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						}
					],
					alreadyAnswered: [],
					invalid: []
				},
				cursor: '3'
			});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });

		// Start first 5s batch for row 0.
		await screen.getByTestId('row-checkbox').first().click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		// Open confirm dialog for row 1 and trigger submit twice before flush settles.
		await screen.getByTestId('row-checkbox').first().click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		const submitBtn = screen.getByTestId('bulk-confirm-submit').element() as HTMLButtonElement;
		submitBtn.click();
		submitBtn.click();

		expect(answerManySpy).toHaveBeenCalledTimes(1);
		resolveFlush({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '2'
		});

		await expect.element(screen.getByTestId('bulk-bar')).toMatchTextContent(/Split it for 1 run\./);
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);
		await vi.advanceTimersByTimeAsync(5000);
		expect(answerManySpy).toHaveBeenCalledTimes(2);
	});

	it('QuestionDetailView resets state cleanly when questionKey prop changes', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_a');
		const dA = makeDecision({
			id: 'dec_a1',
			questionKey: 'wf_1/ask_a',
			facts: [{ label: 'Order', value: '#A1' }],
			factValues: { order: '#A1' }
		});
		const dB = makeDecision({
			id: 'dec_b1',
			workflowId: 'wf_2',
			questionKey: 'wf_2/ask_b',
			facts: [{ label: 'Order', value: '#B1' }],
			factValues: { order: '#B1' }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: {
				items: [
					makeQuestion({ key: 'wf_1/ask_a', question: 'Question A?', open: 1 }),
					makeQuestion({ key: 'wf_2/ask_b', workflowId: 'wf_2', question: 'Question B?', open: 1 })
				]
			},
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockImplementation((_who, _status, opts) =>
			Promise.resolve({
				data: {
					items: opts?.question === 'wf_2/ask_b' ? [dB] : [dA],
					counts: { me: 2, team: 0 }
				},
				cursor: '1'
			})
		);
		vi.spyOn(core, 'answer').mockResolvedValue({
			data: {
				acceptedAt: '2026-11-27T12:00:00Z',
				receiptId: 'rcpt_1',
				requestId: 'req_1',
				decision: {
					...dA,
					status: 'answered',
					answered: {
						value: 'split',
						label: 'Split it',
						note: null,
						by: 'u1',
						at: '2026-11-27T12:00:00Z'
					}
				}
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_a' });
		await expect.element(screen.getByText('#A1')).toBeVisible();
		await screen.getByTestId('row-answer-btn').first().click();

		mockState.url = new URL('http://localhost/waiting/questions/wf_2/ask_b');
		await screen.rerender({ questionKey: 'wf_2/ask_b' });

		await expect.element(screen.getByTestId('question-title')).toHaveTextContent('Question B?');
		await expect.element(screen.getByText('#B1')).toBeVisible();
		expect(screen.container.querySelectorAll('[data-testid="question-decision-row"]')).toHaveLength(
			1
		);
		await expect.element(screen.getByText('#A1')).not.toBeInTheDocument();
	});

	it('QuestionDetailView preserves external SSE conflict row and accurate count when Undo is clicked during 5s window', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [{ label: 'Order', value: '#1042' }],
			factValues: { order: '#1042' }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [{ label: 'Order', value: '#1047' }],
			factValues: { order: '#1047' }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);

		// External user answers d2 while 5s Undo is active.
		manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T12:00:01Z',
			topics: ['decisions:me'],
			type: 'decision.answered',
			data: {
				decision: {
					...d2,
					status: 'answered',
					answered: {
						value: 'wait',
						label: 'Wait',
						note: null,
						by: 'u2',
						at: '2026-11-27T12:00:01Z'
					}
				}
			}
		});
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);

		// Click Undo: d1 returns to open, d2 stays visible with external Wait answer, subtitle shows 1 waiting.
		await screen.getByTestId('bulk-undo').click();
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		const rows = screen.getByTestId('question-decision-row');
		await expect.element(rows.nth(0)).toHaveAttribute('data-status', 'open');
		await expect.element(rows.nth(1)).toHaveAttribute('data-status', 'answered');
		await expect.element(rows.nth(1)).toMatchTextContent(/Wait/);
	});

	it('QuestionDetailView keeps active f.<fact>.max URL filter chip visible and toggleable when remaining rows shift median', async () => {
		mockState.url = new URL(
			'http://localhost/waiting/questions/wf_1/ask_split?f.extra_shipping.max=6'
		);
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€10.00' }
			],
			factValues: { order: '#1042', customer: 'A', extra_shipping: 10 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [
				{ label: 'Order', value: '#1047' },
				{ label: 'Customer', value: 'B' },
				{ label: 'Extra shipping', value: '€12.00' }
			],
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12 }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockImplementation((_who, _status, opts) =>
			Promise.resolve({
				data: {
					items: opts?.filters && Object.keys(opts.filters).length > 0 ? [] : [d1, d2],
					counts: { me: 2, team: 0 }
				},
				cursor: '1'
			})
		);

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByTestId('question-filtered-empty')).toBeVisible();
		const activeChip = screen.container.querySelector<HTMLButtonElement>(
			'[data-testid="filter-chip"][aria-pressed="true"]'
		);
		expect(activeChip).not.toBeNull();
		activeChip!.click();
		expect(mockGoto).toHaveBeenCalledTimes(1);
		const targetUrl = mockGoto.mock.calls[0][0] as URL;
		expect(targetUrl.searchParams.has('f.extra_shipping.max')).toBe(false);
	});

	it('DecisionView renders two facts with identical labels without crashing', async () => {
		const dupDecision = makeDecision({
			id: 'dec_dup',
			facts: [
				{ label: 'Item', value: 'Jacket' },
				{ label: 'Item', value: 'Boots' }
			]
		});
		const screen = await render(DecisionView, { decision: dupDecision, preview: true });
		await expect.element(screen.getByText('Jacket')).toBeVisible();
		await expect.element(screen.getByText('Boots')).toBeVisible();
	});

	it('WaitingView ignores stale out-of-order core.decision response when ?d= switches', async () => {
		const d1 = makeDecision({ id: 'dec_1', question: 'First question?' });
		const d2 = makeDecision({ id: 'dec_2', question: 'Second question?' });
		const urlBox = $state({ current: new URL('http://localhost/waiting?d=dec_1') });
		mockState.getUrl = () => urlBox.current;

		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		let resolveFirst!: (val: Awaited<ReturnType<typeof core.decision>>) => void;
		let resolveSecond!: (val: Awaited<ReturnType<typeof core.decision>>) => void;
		vi.spyOn(core, 'decision').mockImplementation((id) => {
			if (id === 'dec_1') {
				return new Promise((resolve) => {
					resolveFirst = resolve;
				});
			}
			return new Promise((resolve) => {
				resolveSecond = resolve;
			});
		});

		const screen = await render(WaitingView);
		urlBox.current = new URL('http://localhost/waiting?d=dec_2');
		await vi.waitFor(() => expect(resolveSecond).toBeDefined());

		resolveSecond({ data: d2, cursor: '2' });
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('Second question?');

		// Now stale first response resolves late — must NOT overwrite d2.
		resolveFirst({ data: d1, cursor: '1' });
		await Promise.resolve();
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('Second question?');
	});

	it('QuestionsListView switches Who using goto replace: true, reset: false (not deprecated replaceState)', async () => {
		mockState.url = new URL('http://localhost/waiting/questions');
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion()] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [makeDecision()], counts: { me: 2, team: 1 } },
			cursor: '1'
		});

		const screen = await render(QuestionsListView);
		await screen.getByRole('radio', { name: /My teams/ }).click();
		expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });
	});

	it('QuestionDetailView keeps row in place when SSE decision.answered arrives before core.answer resolves (Probe 3c)', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€6.90' }
			],
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [
				{ label: 'Order', value: '#1047' },
				{ label: 'Customer', value: 'B' },
				{ label: 'Extra shipping', value: '€12.50' }
			],
			factValues: { order: '#1047', customer: 'B', extra_shipping: 12.5 }
		});
		const answeredD1: Decision = {
			...d1,
			status: 'answered',
			answered: {
				value: 'split',
				label: 'Split it',
				note: null,
				by: 'u1',
				at: '2026-11-27T12:00:00Z'
			}
		};

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		let resolveAnswer!: (val: Awaited<ReturnType<typeof core.answer>>) => void;
		vi.spyOn(core, 'answer').mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveAnswer = resolve;
				})
		);

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);

		await screen.getByTestId('row-answer-btn').first().click();
		await vi.waitFor(() => expect(resolveAnswer).toBeDefined());

		// SSE decision.answered arrives BEFORE core.answer() HTTP resolves.
		manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T12:00:00Z',
			topics: ['decisions:me'],
			type: 'decision.answered',
			data: { decision: answeredD1 }
		});

		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		const rows = screen.getByTestId('question-decision-row');
		await expect.element(rows.nth(0)).toHaveAttribute('data-status', 'answered');
		await expect.element(rows.nth(0)).toMatchTextContent(/#1042/);
		await expect.element(rows.nth(0)).toMatchTextContent(/Answered/);

		// Now HTTP core.answer() resolves -> row #1042 stays visible in place and count stays 1 waiting.
		resolveAnswer({
			data: {
				acceptedAt: '2026-11-27T12:00:00Z',
				receiptId: 'rcpt_1',
				requestId: 'req_1',
				decision: answeredD1
			},
			cursor: '3'
		});
		await Promise.resolve();

		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		await expect.element(rows.nth(0)).toHaveAttribute('data-status', 'answered');
		await expect.element(rows.nth(0)).toMatchTextContent(/#1042/);
		await expect.element(rows.nth(0)).toMatchTextContent(/Answered/);
		await expect.element(rows.nth(1)).toHaveAttribute('data-status', 'open');
		await expect.element(rows.nth(1)).toMatchTextContent(/#1047/);
	});

	it('QuestionDetailView re-filters stale bulk rows after awaiting flushPendingBatch when SSE answers one row (Probe 1b)', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [{ label: 'Order', value: '#1042' }],
			factValues: { order: '#1042' }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [{ label: 'Order', value: '#1047' }],
			factValues: { order: '#1047' }
		});
		const d3 = makeDecision({
			id: 'dec_3',
			runId: 'run_1050',
			facts: [{ label: 'Order', value: '#1050' }],
			factValues: { order: '#1050' }
		});
		const answeredD1: Decision = {
			...d1,
			status: 'answered',
			answered: {
				value: 'split',
				label: 'Split it',
				note: null,
				by: 'u1',
				at: '2026-11-27T12:00:00Z'
			}
		};
		const externalD2: Decision = {
			...d2,
			status: 'answered',
			answered: {
				value: 'wait',
				label: 'Wait',
				note: null,
				by: 'u2',
				at: '2026-11-27T12:00:01Z'
			}
		};
		const answeredD3: Decision = {
			...d3,
			status: 'answered',
			answered: {
				value: 'split',
				label: 'Split it',
				note: null,
				by: 'u1',
				at: '2026-11-27T12:00:02Z'
			}
		};

		vi.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({
				data: { items: [makeQuestion({ open: 3 })] },
				cursor: '1'
			})
			.mockResolvedValue({
				data: { items: [makeQuestion({ open: 1 })] },
				cursor: '3'
			});
		vi.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [d1, d2, d3], counts: { me: 3, team: 0 } },
				cursor: '1'
			})
			.mockResolvedValue({
				data: { items: [d3], counts: { me: 1, team: 0 } },
				cursor: '3'
			});

		let resolveFlush1!: (val: Awaited<ReturnType<typeof core.answerMany>>) => void;
		const answerManySpy = vi
			.spyOn(core, 'answerMany')
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveFlush1 = resolve;
					})
			)
			.mockResolvedValue({
				data: { answered: [answeredD3], alreadyAnswered: [], invalid: [] },
				cursor: '4'
			});

		const optimisticEvents: Array<{ meDelta: number; teamDelta: number }> = [];
		const onOpt = (ev: Event) => {
			optimisticEvents.push((ev as CustomEvent<{ meDelta: number; teamDelta: number }>).detail);
		};
		window.addEventListener(WAITING_OPTIMISTIC_EVENT, onOpt);

		try {
			const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });

			// Batch 1 for row 0 (#1042).
			await screen.getByTestId('row-checkbox').first().click();
			await screen.getByTestId('bulk-answer-btn').first().click();
			await screen.getByTestId('bulk-confirm-submit').click();
			await expect
				.element(screen.getByTestId('bulk-bar'))
				.toMatchTextContent(/Split it for 1 run\./);

			// Select rows #1047 and #1050 and confirm Batch 2 (awaits Batch 1 flush).
			await screen.getByTestId('row-checkbox').nth(0).click();
			await screen.getByTestId('row-checkbox').nth(1).click();
			await screen.getByTestId('bulk-answer-btn').first().click();
			await screen.getByTestId('bulk-confirm-submit').click();
			await vi.waitFor(() => expect(resolveFlush1).toBeDefined());

			// While Batch 1 flush is in flight, external SSE answers #1047 with "Wait".
			manager.handleEvent({
				cursor: '2',
				at: '2026-11-27T12:00:01Z',
				topics: ['decisions:me'],
				type: 'decision.answered',
				data: { decision: externalD2 }
			});

			resolveFlush1({
				data: { answered: [answeredD1], alreadyAnswered: [], invalid: [] },
				cursor: '3'
			});

			// Only #1050 enters Batch 2; #1047 keeps "Wait" and is NOT overwritten with "Split it".
			await expect
				.element(screen.getByTestId('bulk-bar'))
				.toMatchTextContent(/Split it for 1 run\./);
			await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/0 waiting/);
			const rows = screen.getByTestId('question-decision-row');
			await expect.element(rows.nth(1)).toMatchTextContent(/#1047/);
			await expect.element(rows.nth(1)).toMatchTextContent(/Wait/);
			await expect.element(rows.nth(1)).not.toMatchTextContent(/Split it/);
			await expect.element(rows.nth(2)).toMatchTextContent(/#1050/);
			await expect.element(rows.nth(2)).toMatchTextContent(/Split it/);

			expect(optimisticEvents).toEqual([
				{ meDelta: -1, teamDelta: 0 },
				{ meDelta: -1, teamDelta: 0 }
			]);

			// Flushing Batch 2 only submits dec_3 (never dec_2).
			await vi.advanceTimersByTimeAsync(5000);
			expect(answerManySpy).toHaveBeenCalledTimes(2);
			expect(answerManySpy.mock.calls[1][0].answers).toEqual([
				{ decisionId: 'dec_3', value: 'split' }
			]);
		} finally {
			window.removeEventListener(WAITING_OPTIMISTIC_EVENT, onOpt);
		}
	});

	it('QuestionDetailView guards in-flight flushPendingBatch against direct questionKey prop switch (Probe 4b)', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_a');
		const dA = makeDecision({
			id: 'dec_a1',
			questionKey: 'wf_1/ask_a',
			facts: [{ label: 'Order', value: '#A1' }],
			factValues: { order: '#A1' }
		});
		const dB = makeDecision({
			id: 'dec_b1',
			workflowId: 'wf_2',
			questionKey: 'wf_2/ask_b',
			facts: [{ label: 'Order', value: '#B1' }],
			factValues: { order: '#B1' }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: {
				items: [
					makeQuestion({ key: 'wf_1/ask_a', question: 'Question A?', open: 1 }),
					makeQuestion({ key: 'wf_2/ask_b', workflowId: 'wf_2', question: 'Question B?', open: 1 })
				]
			},
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockImplementation((_who, _status, opts) =>
			Promise.resolve({
				data: {
					items: opts?.question === 'wf_2/ask_b' ? [dB] : [dA],
					counts: { me: 2, team: 0 }
				},
				cursor: '1'
			})
		);

		let resolveFlushA!: (val: Awaited<ReturnType<typeof core.answerMany>>) => void;
		let rejectFlushB!: (err: unknown) => void;
		vi.spyOn(core, 'answerMany')
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveFlushA = resolve;
					})
			)
			.mockImplementationOnce(
				() =>
					new Promise((_resolve, reject) => {
						rejectFlushB = reject;
					})
			);

		let settledCount = 0;
		const onSettled = () => {
			settledCount += 1;
		};
		window.addEventListener(WAITING_OPTIMISTIC_SETTLED_EVENT, onSettled);

		try {
			const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_a' });
			await screen.getByTestId('select-all').click();
			await screen.getByTestId('bulk-answer-btn').first().click();
			await screen.getByTestId('bulk-confirm-submit').click();

			// Advance 5s so Question A's flushPendingBatch is status === 'flushing'.
			await vi.advanceTimersByTimeAsync(5000);
			await vi.waitFor(() => expect(resolveFlushA).toBeDefined());

			// Switch questionKey directly to Question B while Question A's answerMany is in flight.
			mockState.url = new URL('http://localhost/waiting/questions/wf_2/ask_b');
			await screen.rerender({ questionKey: 'wf_2/ask_b' });
			await expect.element(screen.getByTestId('question-title')).toHaveTextContent('Question B?');
			await expect.element(screen.getByText('#B1')).toBeVisible();

			// Settle Question A's answerMany -> must NOT leak flushedBanner or resolvedRows into Question B.
			resolveFlushA({
				data: {
					answered: [
						{
							...dA,
							status: 'answered',
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						}
					],
					alreadyAnswered: [],
					invalid: []
				},
				cursor: '2'
			});
			await Promise.resolve();
			await Promise.resolve();

			expect(settledCount).toBe(1);
			await expect.element(screen.getByTestId('bulk-bar')).not.toBeInTheDocument();
			await expect.element(screen.getByText('#A1')).not.toBeInTheDocument();
			await expect.element(screen.getByText('#B1')).toBeVisible();

			// Also verify rejected flush from Question B does not leak error after switching back to Question A.
			await screen.getByTestId('select-all').click();
			await screen.getByTestId('bulk-answer-btn').first().click();
			await screen.getByTestId('bulk-confirm-submit').click();
			await vi.advanceTimersByTimeAsync(5000);
			await vi.waitFor(() => expect(rejectFlushB).toBeDefined());

			mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_a');
			await screen.rerender({ questionKey: 'wf_1/ask_a' });
			await expect.element(screen.getByTestId('question-title')).toHaveTextContent('Question A?');

			rejectFlushB(new ApiRequestError(500, 'INTERNAL', 'Boom'));
			await Promise.resolve();
			await Promise.resolve();

			expect(settledCount).toBe(2);
			await expect.element(screen.getByTestId('question-error')).not.toBeInTheDocument();
			await expect.element(screen.getByText('#A1')).toBeVisible();
		} finally {
			window.removeEventListener(WAITING_OPTIMISTIC_SETTLED_EVENT, onSettled);
		}
	});

	it('WaitingView select() and setWho() preserve scroll via goto replace: true, reset: false (A4)', async () => {
		mockState.url = new URL('http://localhost/waiting');
		const d1 = makeDecision({ id: 'dec_1', question: 'First decision?' });
		const d2 = makeDecision({ id: 'dec_2', question: 'Second decision?' });
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 1 } },
			cursor: '1'
		});

		const screen = await render(WaitingView);
		await expect.element(screen.getByText('Second decision?')).toBeVisible();

		await screen.getByTestId('inbox-row').nth(1).click();
		expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });
		const selectedUrl = mockGoto.mock.calls[0][0] as URL;
		expect(selectedUrl.searchParams.get('d')).toBe('dec_2');

		await screen.getByRole('radio', { name: /My teams/ }).click();
		expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });
		const teamUrl = mockGoto.mock.calls[1][0] as URL;
		expect(teamUrl.searchParams.get('team')).toBe('1');
		expect(teamUrl.searchParams.has('d')).toBe(false);
	});

	it('WaitingView select() scrolls detail into view with behavior: auto on mobile (< 1024px)', async () => {
		mockState.url = new URL('http://localhost/waiting');
		const d1 = makeDecision({ id: 'dec_1', question: 'First decision?' });
		const d2 = makeDecision({ id: 'dec_2', question: 'Second decision?' });
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		const origInnerWidth = window.innerWidth;
		Object.defineProperty(window, 'innerWidth', { value: 390, configurable: true });
		try {
			const screen = await render(WaitingView);
			await expect.element(screen.getByText('Second decision?')).toBeVisible();
			const detail = screen.getByTestId('decision').element() as HTMLElement;
			expect(detail.classList.contains('scroll-mt-4')).toBe(true);
			const scrollSpy = vi.spyOn(detail, 'scrollIntoView').mockImplementation(() => {});

			await screen.getByTestId('inbox-row').nth(1).click();
			await vi.waitFor(() =>
				expect(scrollSpy).toHaveBeenCalledWith({ block: 'start', behavior: 'auto' })
			);
		} finally {
			Object.defineProperty(window, 'innerWidth', { value: origInnerWidth, configurable: true });
		}
	});

	it('QuestionDetailView toggles Show only filter chip (aria-pressed), renders question-filtered-empty, and toggles back off', async () => {
		const urlBox = $state({
			current: new URL('http://localhost/waiting/questions/wf_1/ask_split')
		});
		mockState.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [
				{ label: 'Order', value: '#1042' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€6.90' }
			],
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1043',
			facts: [
				{ label: 'Order', value: '#1043' },
				{ label: 'Customer', value: 'A' },
				{ label: 'Extra shipping', value: '€8.00' }
			],
			factValues: { order: '#1043', customer: 'A', extra_shipping: 8.0 }
		});
		const d3 = makeDecision({
			id: 'dec_3',
			runId: 'run_1044',
			facts: [
				{ label: 'Order', value: '#1044' },
				{ label: 'Customer', value: 'B' },
				{ label: 'Extra shipping', value: '€12.50' }
			],
			factValues: { order: '#1044', customer: 'B', extra_shipping: 12.5 }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 3 })] },
			cursor: '1'
		});
		const dSpy = vi.spyOn(core, 'decisions').mockImplementation((_who, _status, opts) => {
			const hasFilters = Boolean(opts?.filters && Object.keys(opts.filters).length > 0);
			return Promise.resolve({
				data: {
					items: hasFilters ? [] : [d1, d2, d3],
					counts: { me: 3, team: 0 }
				},
				cursor: '1'
			});
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		const chip = screen.getByTestId('filter-chip').first();
		await expect.element(chip).toHaveAttribute('aria-pressed', 'false');

		await chip.click();
		await expect.element(chip).toHaveAttribute('aria-pressed', 'true');
		await expect.element(screen.getByTestId('question-filtered-empty')).toBeVisible();
		expect(
			dSpy.mock.calls.some(
				(c) =>
					c[0] === 'me' &&
					c[1] === 'open' &&
					c[2]?.filters !== undefined &&
					Object.keys(c[2].filters).length > 0
			)
		).toBe(true);

		await chip.click();
		await expect.element(chip).toHaveAttribute('aria-pressed', 'false');
		await expect.element(screen.getByTestId('question-filtered-empty')).not.toBeInTheDocument();
		await expect.element(screen.getByText('#1042')).toBeVisible();
	});

	it('QuestionDetailView cycles column aria-sort on fact and Waiting headers', async () => {
		const urlBox = $state({
			current: new URL('http://localhost/waiting/questions/wf_1/ask_split')
		});
		mockState.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		const dSpy = vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		const extraBtn = screen.getByRole('button', { name: /Extra shipping/i });
		const waitingBtn = screen.getByRole('button', { name: /Waiting/i });
		await expect.element(extraBtn).toBeVisible();

		const extraTh = extraBtn.element().closest('th')!;
		const waitingTh = waitingBtn.element().closest('th')!;
		expect(extraTh.getAttribute('aria-sort')).toBe('none');
		expect(waitingTh.getAttribute('aria-sort')).toBe('ascending');

		await extraBtn.click();
		await expect.poll(() => extraTh.getAttribute('aria-sort')).toBe('ascending');
		expect(urlBox.current.searchParams.get('sort')).toBe('f.extra_shipping');
		await expect
			.poll(() => dSpy.mock.calls.some((c) => c[2]?.sort === 'f.extra_shipping'))
			.toBe(true);

		await extraBtn.click();
		await expect.poll(() => extraTh.getAttribute('aria-sort')).toBe('descending');
		expect(urlBox.current.searchParams.get('sort')).toBe('-f.extra_shipping');

		await extraBtn.click();
		await expect.poll(() => extraTh.getAttribute('aria-sort')).toBe('none');
		expect(urlBox.current.searchParams.has('sort')).toBe(false);

		await waitingBtn.click();
		await expect.poll(() => waitingTh.getAttribute('aria-sort')).toBe('descending');
		expect(urlBox.current.searchParams.get('sort')).toBe('-asked');

		await waitingBtn.click();
		await expect.poll(() => waitingTh.getAttribute('aria-sort')).toBe('ascending');
		expect(urlBox.current.searchParams.has('sort')).toBe(false);
	});

	it('QuestionDetailView cancels bulk modal on Escape, resets note on reopen, and submits trimmed bulk note', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});
		const answerManySpy = vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: 'Approved by ops',
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('row-checkbox').first().click();
		await screen.getByTestId('bulk-answer-btn').first().click();

		const dialog = screen.container.querySelector('dialog')!;
		expect(dialog.open).toBe(true);
		await screen.getByTestId('bulk-note').fill('Draft note');
		await userEvent.keyboard('{Escape}');
		await expect.poll(() => dialog.open).toBe(false);
		await expect.element(screen.getByTestId('bulk-bar')).not.toBeInTheDocument();
		expect(answerManySpy).not.toHaveBeenCalled();

		// Reopen resets bulk-note
		await screen.getByTestId('bulk-answer-btn').first().click();
		await expect.poll(() => dialog.open).toBe(true);
		await expect.element(screen.getByTestId('bulk-note')).toHaveValue('');

		await screen.getByTestId('bulk-note').fill('  Approved by ops  ');
		await screen.getByTestId('bulk-confirm-submit').click();
		await vi.advanceTimersByTimeAsync(5000);

		expect(answerManySpy).toHaveBeenCalledTimes(1);
		expect(answerManySpy).toHaveBeenCalledWith(
			expect.objectContaining({
				note: 'Approved by ops',
				answers: [{ decisionId: 'dec_1', value: 'split' }]
			})
		);
	});

	it('QuestionDetailView flushes pending 5s bulk batch immediately on beforeNavigate without duplicate POST', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});
		const answerManySpy = vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		expect(answerManySpy).not.toHaveBeenCalled();

		expect(mockBeforeNavigateCallbacks.length).toBeGreaterThan(0);
		for (const cb of mockBeforeNavigateCallbacks) cb();

		await expect.poll(() => answerManySpy.mock.calls.length).toBe(1);
		await vi.advanceTimersByTimeAsync(5000);
		expect(answerManySpy).toHaveBeenCalledTimes(1);
	});

	it('gates QuestionDetailView and WaitingView/DecisionView controls for read-only viewer without workflow:execute', async () => {
		session.me = {
			...session.me!,
			role: 'viewer',
			permissions: { 'workflow:read': 'allow', 'invocation_history:read': 'allow' }
		};
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1, canEdit: false })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const qScreen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(qScreen.getByText('#1042')).toBeVisible();
		await expect.element(qScreen.getByTestId('select-all')).not.toBeInTheDocument();
		await expect.element(qScreen.getByTestId('row-checkbox')).not.toBeInTheDocument();
		await expect.element(qScreen.getByTestId('bulk-actions')).not.toBeInTheDocument();
		await expect.element(qScreen.getByTestId('row-answer-btn')).not.toBeInTheDocument();
		await expect.element(qScreen.getByTestId('edit-question')).not.toBeInTheDocument();
		await qScreen.unmount();

		mockState.url = new URL('http://localhost/waiting');
		const wScreen = await render(WaitingView);
		await expect
			.element(wScreen.getByTestId('read-only'))
			.toHaveTextContent('You can see this question but not answer it.');
		await expect.element(wScreen.getByTestId('option')).not.toBeInTheDocument();
		await expect.element(wScreen.getByTestId('send-answer')).not.toBeInTheDocument();
	});

	it('renders resolved question-decision-row without opacity-60 and with >= 4.5:1 WCAG AA contrast', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'Jana Weber', extra_shipping: 6.9 }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'answer').mockResolvedValue({
			data: {
				acceptedAt: '2026-11-27T12:00:00Z',
				receiptId: 'rcpt_1',
				requestId: 'req_1',
				decision: {
					...d1,
					status: 'answered',
					answered: {
						value: 'split',
						label: 'Split it',
						note: null,
						by: 'u1',
						at: '2026-11-27T12:00:00Z'
					}
				}
			},
			cursor: '2'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByText('#1042')).toBeVisible();
		await screen.getByTestId('row-answer-btn').first().click();

		const row = screen.getByTestId('question-decision-row').first();
		await expect.element(row).toHaveAttribute('data-status', 'answered');

		const tr = screen.container.querySelector(
			'[data-testid="question-decision-row"][data-status="answered"]'
		)!;
		expect(tr.classList.contains('opacity-60')).toBe(false);
		expect(Number(getComputedStyle(tr).opacity)).toBe(1);

		type Rgba = { r: number; g: number; b: number; a: number };
		const parseRgba = (css: string): Rgba => {
			const m = css.match(/rgba?\(([^)]+)\)/);
			if (!m) return { r: 0, g: 0, b: 0, a: 0 };
			const parts = m[1].split(',').map((s) => Number.parseFloat(s.trim()));
			return { r: parts[0], g: parts[1], b: parts[2], a: parts[3] ?? 1 };
		};
		const composite = (fg: Rgba, bg: Rgba): Rgba => {
			const a = fg.a + bg.a * (1 - fg.a);
			if (a === 0) return { r: 255, g: 255, b: 255, a: 1 };
			return {
				r: (fg.r * fg.a + bg.r * bg.a * (1 - fg.a)) / a,
				g: (fg.g * fg.a + bg.g * bg.a * (1 - fg.a)) / a,
				b: (fg.b * fg.a + bg.b * bg.a * (1 - fg.a)) / a,
				a
			};
		};
		const luminance = (c: Rgba): number => {
			const chan = (v: number) => {
				const s = v / 255;
				return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
			};
			return 0.2126 * chan(c.r) + 0.7152 * chan(c.g) + 0.0722 * chan(c.b);
		};
		const effectiveBgAndOpacity = (el: Element): { bg: Rgba; opacity: number } => {
			const chain: Element[] = [];
			for (let cur: Element | null = el; cur; cur = cur.parentElement) chain.unshift(cur);
			let bg: Rgba = { r: 255, g: 255, b: 255, a: 1 };
			let opacity = 1;
			for (const node of chain) {
				const style = getComputedStyle(node);
				const parsed = parseRgba(style.backgroundColor);
				if (parsed.a > 0) bg = composite({ ...parsed, a: parsed.a * opacity }, bg);
				opacity *= Number(style.opacity || '1');
			}
			return { bg, opacity };
		};
		const contrastRatio = (el: Element): number => {
			const { bg, opacity } = effectiveBgAndOpacity(el);
			const fg = parseRgba(getComputedStyle(el).color);
			const effFg = composite({ ...fg, a: fg.a * opacity }, bg);
			const l1 = luminance(effFg);
			const l2 = luminance(bg);
			return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
		};

		let checked = 0;
		const walker = document.createTreeWalker(tr, NodeFilter.SHOW_TEXT);
		let node = walker.nextNode();
		while (node) {
			if (node.textContent?.trim()) {
				checked += 1;
				expect(contrastRatio(node.parentElement!)).toBeGreaterThanOrEqual(4.5);
			}
			node = walker.nextNode();
		}
		expect(checked).toBeGreaterThanOrEqual(4);
	});

	it('QuestionDetailView disables incompatible mixed-version bulk buttons and keeps labels intact', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const dOld = makeDecision({
			id: 'dec_old',
			facts: [{ label: 'Order', value: '#1042' }],
			factValues: { order: '#1042' }
		});
		const dNew = makeDecision({
			id: 'dec_new',
			runId: 'run_1043',
			facts: [{ label: 'Order', value: '#1043' }],
			factValues: { order: '#1043' },
			answer: {
				kind: 'choice',
				field: 'decision',
				options: [
					{ value: 'split', label: 'Split it', effect: 'Ships today.' },
					{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' },
					{ value: 'new_ans', label: 'New answer', effect: null }
				],
				default: 'split'
			}
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: {
				items: [
					makeQuestion({
						open: 2,
						answers: [
							{ value: 'split', label: 'Split it', effect: 'Ships today.' },
							{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' },
							{ value: 'new_ans', label: 'New answer', effect: null }
						]
					})
				]
			},
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [dOld, dNew], counts: { me: 2, team: 0 } },
			cursor: '1'
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		const checkboxes = screen.getByTestId('row-checkbox');
		await checkboxes.nth(0).click();

		const bulkBtns = screen.getByTestId('bulk-answer-btn');
		await expect.element(bulkBtns.nth(0)).toHaveTextContent('Split it');
		await expect.element(bulkBtns.nth(0)).toBeEnabled();
		await expect.element(bulkBtns.nth(2)).toHaveTextContent('New answer');
		await expect.element(bulkBtns.nth(2)).toBeDisabled();
		await expect.element(screen.getByTestId('bulk-version-hint')).toBeVisible();

		await checkboxes.nth(1).click();
		await expect.element(bulkBtns.nth(2)).toBeDisabled();

		await checkboxes.nth(0).click();
		await expect.element(bulkBtns.nth(2)).toBeEnabled();
		await expect.element(screen.getByTestId('bulk-version-hint')).not.toBeInTheDocument();
	});

	it('QuestionDetailView surfaces res.data.invalid in question-error without a 0-run green banner', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1043',
			facts: [{ label: 'Order', value: '#1043' }],
			factValues: { order: '#1043', customer: 'B', extra_shipping: 8.5 }
		});

		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 2 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1, d2], counts: { me: 2, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'answerMany')
			.mockResolvedValueOnce({
				data: {
					answered: [],
					alreadyAnswered: [],
					invalid: [{ decisionId: 'dec_1', code: 'INPUT_INVALID_PAYLOAD' }]
				},
				cursor: '2'
			})
			.mockResolvedValueOnce({
				data: {
					answered: [
						{
							...d2,
							status: 'answered',
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						}
					],
					alreadyAnswered: [],
					invalid: [{ decisionId: 'dec_1', code: 'INPUT_INVALID_PAYLOAD' }]
				},
				cursor: '3'
			});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen.getByTestId('row-checkbox').nth(0).click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		await vi.advanceTimersByTimeAsync(5000);

		await expect.element(screen.getByTestId('bulk-bar')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('question-error')).toMatchTextContent(/#1042/);
		await expect
			.element(screen.getByTestId('question-decision-row').first())
			.toHaveAttribute('data-status', 'open');
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);

		// Partial invalid (1 answered, 1 invalid) shows both banner for 1 run and error for #1042.
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		await vi.advanceTimersByTimeAsync(5000);

		await expect.element(screen.getByTestId('bulk-bar')).toMatchTextContent(/Split it for 1 run\./);
		await expect.element(screen.getByTestId('question-error')).toMatchTextContent(/#1042/);
	});

	it('QuestionDetailView cancels and defers SPA beforeNavigate until waiting or flushing batch settles', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const resolvers: Array<(val: Awaited<ReturnType<typeof core.answerMany>>) => void> = [];
		vi.spyOn(core, 'answerMany').mockImplementation(
			() =>
				new Promise((resolve) => {
					resolvers.push(resolve);
				})
		);

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });

		// Case 1: status === 'waiting'
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		const cancel1 = vi.fn();
		const targetUrl = new URL('/waiting/questions', window.location.origin);
		for (const cb of mockBeforeNavigateCallbacks) {
			cb({ cancel: cancel1, to: { url: targetUrl }, type: 'link' });
		}
		expect(cancel1).toHaveBeenCalledTimes(1);
		expect(mockGoto).not.toHaveBeenCalled();

		resolvers[0]({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '2'
		});
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto.mock.calls[0][0]).toEqual(targetUrl);

		// Case 2: status === 'flushing' (timer already fired, request in-flight)
		await screen.unmount();
		mockGoto.mockReset();
		mockBeforeNavigateCallbacks.length = 0;

		const screen2 = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await screen2.getByTestId('select-all').click();
		await screen2.getByTestId('bulk-answer-btn').first().click();
		await screen2.getByTestId('bulk-confirm-submit').click();
		await vi.advanceTimersByTimeAsync(5000);
		expect(resolvers).toHaveLength(2);

		const cancel2 = vi.fn();
		for (const cb of mockBeforeNavigateCallbacks) {
			cb({ cancel: cancel2, to: { url: targetUrl }, type: 'link' });
		}
		expect(cancel2).toHaveBeenCalledTimes(1);
		expect(mockGoto).not.toHaveBeenCalled();

		resolvers[1]({
			data: {
				answered: [
					{
						...d1,
						status: 'answered',
						answered: {
							value: 'split',
							label: 'Split it',
							note: null,
							by: 'u1',
							at: '2026-11-27T12:00:00Z'
						}
					}
				],
				alreadyAnswered: [],
				invalid: []
			},
			cursor: '3'
		});
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto.mock.calls[0][0]).toEqual(targetUrl);
	});

	it('QuestionDetailView persists pending bulk batch across 503 maintenance, replays in loadApp with same operationId, and clears on Undo', async () => {
		vi.useFakeTimers();
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split');
		const d1 = makeDecision({
			id: 'dec_1',
			factValues: { order: '#1042', customer: 'A', extra_shipping: 6.9 }
		});
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [makeQuestion({ open: 1 })] },
			cursor: '1'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const answerManySpy = vi
			.spyOn(core, 'answerMany')
			.mockRejectedValueOnce(new ApiRequestError(503, 'unavailable', 'Runtara is being updated.'))
			.mockResolvedValueOnce({
				data: {
					answered: [
						{
							...d1,
							status: 'answered',
							answered: {
								value: 'split',
								label: 'Split it',
								note: null,
								by: 'u1',
								at: '2026-11-27T12:00:00Z'
							}
						}
					],
					alreadyAnswered: [],
					invalid: []
				},
				cursor: '2'
			});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });

		// Undo removes from sessionStorage so replayPendingBulkAnswers sends 0 requests.
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeTruthy();
		await screen.getByTestId('bulk-undo').click();
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeNull();
		await replayPendingBulkAnswers();
		expect(answerManySpy).not.toHaveBeenCalled();

		// Confirm again, then beforeNavigate hits 503 -> batch remains in sessionStorage and navigation proceeds.
		await screen.getByTestId('select-all').click();
		await screen.getByTestId('bulk-answer-btn').first().click();
		await screen.getByTestId('bulk-confirm-submit').click();

		const storedBefore = JSON.parse(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!) as Array<{
			req: { operationId: string };
		}>;
		expect(storedBefore).toHaveLength(1);
		const savedOpId = storedBefore[0].req.operationId;

		const cancel = vi.fn();
		const targetUrl = new URL('/waiting/questions', window.location.origin);
		for (const cb of mockBeforeNavigateCallbacks) {
			cb({ cancel, to: { url: targetUrl }, type: 'link' });
		}
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto.mock.calls[0][0]).toEqual(targetUrl);
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeTruthy();

		// Maintenance recovery runs loadApp() -> replays pending batch with exact operationId and clears storage.
		vi.spyOn(core, 'workspace').mockResolvedValue({ data: app.workspace!, cursor: '1' });
		vi.spyOn(onboarding, 'setup').mockResolvedValue({
			data: {
				page: 7,
				areas: [],
				somethingElse: '',
				company: { name: 'Acme', description: '' },
				structure: 'team',
				finished: true
			},
			cursor: '1'
		});
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					{
						id: 'sp_top',
						name: 'Acme',
						slug: 'acme',
						parentId: null,
						dimensionId: null,
						path: [],
						icon: null,
						createdAt: '2026-11-27T10:00:00Z'
					}
				],
				dimensions: []
			},
			cursor: '1'
		});

		await loadApp();
		expect(answerManySpy).toHaveBeenCalledTimes(2);
		expect(answerManySpy.mock.calls[1][0].operationId).toBe(savedOpId);
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeNull();
	});

	it('DecisionView preview preserves user option selection across non-default preview updates and syncs on default change', async () => {
		const base = makeDecision({
			id: 'preview_step_1_choice',
			answer: {
				kind: 'choice',
				field: 'decision',
				options: [
					{ value: 'approve', label: 'Approve', effect: 'Initial effect' },
					{ value: 'wait', label: 'Wait', effect: 'Hold order' }
				],
				default: null
			}
		});
		const screen = await render(DecisionView, { decision: base, preview: true });
		const firstOpt = screen.getByTestId('option').first();
		const secondOpt = screen.getByTestId('option').nth(1);
		const sendBtn = screen.getByTestId('send-answer');

		await firstOpt.click();
		await expect.element(firstOpt).toHaveAttribute('aria-checked', 'true');
		await expect.element(sendBtn).toBeEnabled();
		await expect.element(sendBtn).toHaveTextContent('Approve');

		// Rerender with same ID & default: null, but changed effect text -> selection preserved.
		await screen.rerender({
			decision: {
				...base,
				answer: {
					kind: 'choice',
					field: 'decision',
					options: [
						{ value: 'approve', label: 'Approve', effect: 'Updated server effect' },
						{ value: 'wait', label: 'Wait', effect: 'Hold order' }
					],
					default: null
				}
			},
			preview: true
		});
		await expect.element(firstOpt).toHaveAttribute('aria-checked', 'true');
		await expect.element(sendBtn).toBeEnabled();
		await expect.element(sendBtn).toHaveTextContent('Approve');

		// Rerender with changed default -> selection syncs to new default.
		await screen.rerender({
			decision: {
				...base,
				answer: {
					kind: 'choice',
					field: 'decision',
					options: [
						{ value: 'approve', label: 'Approve', effect: 'Updated server effect' },
						{ value: 'wait', label: 'Wait', effect: 'Hold order' }
					],
					default: 'wait'
				}
			},
			preview: true
		});
		await expect.element(secondOpt).toHaveAttribute('aria-checked', 'true');
		await expect.element(sendBtn).toHaveTextContent('Wait');
	});

	it('QuestionsListView uses minimum Live-Cursor across Promise.all so buffered decision.created triggers REFETCH', async () => {
		mockState.url = new URL('http://localhost/waiting/questions');
		let resolveDecisions!: (val: Awaited<ReturnType<typeof core.decisions>>) => void;

		const qSpy = vi
			.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({
				data: { items: [makeQuestion({ open: 2 })] },
				cursor: '000000000001'
			})
			.mockResolvedValue({
				data: { items: [makeQuestion({ open: 3 })] },
				cursor: '000000000004'
			});

		const dSpy = vi
			.spyOn(core, 'decisions')
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveDecisions = resolve;
					})
			)
			.mockResolvedValue({
				data: { items: [makeDecision()], counts: { me: 3, team: 0 } },
				cursor: '000000000004'
			});

		const screen = await render(QuestionsListView);
		await vi.waitFor(() => expect(resolveDecisions).toBeDefined());

		// SSE event emitted between qRes (0001) and dRes (0003) must not be skipped.
		manager.handleEvent({
			cursor: '000000000002',
			at: '2026-11-27T12:00:00Z',
			topics: ['decisions:me'],
			type: 'decision.created',
			data: { decision: makeDecision({ id: 'dec_3' }) }
		});

		resolveDecisions({
			data: { items: [makeDecision()], counts: { me: 3, team: 0 } },
			cursor: '000000000003'
		});

		await expect.poll(() => qSpy.mock.calls.length).toBe(2);
		await expect.poll(() => dSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('question-row')).toMatchTextContent(/3 waiting/);
	});

	it('QuestionDetailView uses minimum Live-Cursor across qRes, dRes, and filtered allRes', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1/ask_split?f.customer=A');
		const d1 = makeDecision({
			id: 'dec_1',
			facts: [{ label: 'Order', value: '#1042' }],
			factValues: { order: '#1042', customer: 'A' }
		});
		const d2 = makeDecision({
			id: 'dec_2',
			runId: 'run_1047',
			facts: [{ label: 'Order', value: '#1047' }],
			factValues: { order: '#1047', customer: 'A' }
		});

		let resolveAllRes!: (val: Awaited<ReturnType<typeof core.decisions>>) => void;

		const qSpy = vi
			.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({
				data: { items: [makeQuestion({ open: 1 })] },
				cursor: '000000000003'
			})
			.mockResolvedValue({
				data: { items: [makeQuestion({ open: 2 })] },
				cursor: '000000000004'
			});

		const dSpy = vi.spyOn(core, 'decisions').mockImplementation((_who, _status, opts) => {
			if (dSpy.mock.calls.length <= 2) {
				if (opts?.filters && Object.keys(opts.filters).length > 0) {
					return Promise.resolve({
						data: { items: [d1], counts: { me: 2, team: 0 } },
						cursor: '000000000003'
					});
				}
				return new Promise((resolve) => {
					resolveAllRes = resolve;
				});
			}
			return Promise.resolve({
				data: { items: [d1, d2], counts: { me: 2, team: 0 } },
				cursor: '000000000004'
			});
		});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await vi.waitFor(() => expect(resolveAllRes).toBeDefined());

		// SSE event emitted between allRes (0001) and qRes/dRes (0003) must trigger REFETCH.
		manager.handleEvent({
			cursor: '000000000002',
			at: '2026-11-27T12:00:00Z',
			topics: ['decisions:me'],
			type: 'decision.created',
			data: { decision: d2 }
		});

		resolveAllRes({
			data: { items: [d1], counts: { me: 1, team: 0 } },
			cursor: '000000000001'
		});

		await expect.poll(() => qSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);
		await expect.element(screen.getByText('#1047')).toBeVisible();
	});

	it('reflects the active whose filter in QuestionsListView heading and omits empty spacePath separators (SYN-987)', async () => {
		mockState.url = new URL('http://localhost/waiting/questions?everyone=1');
		const rootQuestion = makeQuestion({ spacePath: '', open: 1 });
		const rootDecision = makeDecision({ spacePath: '' });
		vi.spyOn(core, 'decisionQuestions').mockResolvedValue({
			data: { items: [rootQuestion] },
			cursor: '000000000001'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [rootDecision], counts: { me: 0, team: 0, all: 1 } },
			cursor: '000000000001'
		});

		const listScreen = await render(QuestionsListView);
		await expect
			.element(listScreen.getByRole('heading', { level: 1 }))
			.toHaveTextContent('Waiting on everyone');
		const rowText = listScreen.getByTestId('question-row').element().textContent ?? '';
		expect(rowText).toContain('Ship split orders');
		expect(rowText).not.toMatch(/Ship split orders\s*·\s*$/);
		expect(rowText).not.toContain('· ·');
		await listScreen.unmount();

		const detailScreen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		const subtitle = detailScreen.getByTestId('question-subtitle');
		await expect.element(subtitle).toBeVisible();
		expect(subtitle.element().textContent).toBe('Ship split orders · waits on someone · 1 waiting');
		await detailScreen.unmount();
	});

	it('WaitingView renders closed-decision banner on /waiting?d=<id> deep-link when core.decision returns status: closed (P1-16)', async () => {
		mockState.url = new URL('http://localhost/waiting?d=dec_closed');
		const closedDecision = makeDecision({
			id: 'dec_closed',
			requestId: 'req_closed',
			runId: 'run_closed',
			question: 'Approve closed purchase order?',
			status: 'closed',
			closureReason: 'instance_terminated'
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0, all: 0 } },
			cursor: '1'
		});
		const singleSpy = vi.spyOn(core, 'decision').mockResolvedValue({
			data: closedDecision,
			cursor: '1'
		});

		const screen = await render(WaitingView);
		await expect.poll(() => singleSpy.mock.calls.length).toBe(1);
		expect(singleSpy).toHaveBeenCalledWith('dec_closed');

		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('Approve closed purchase order?');
		await expect.element(screen.getByTestId('closed')).toBeVisible();
		await expect
			.element(screen.getByTestId('closed-reason'))
			.toHaveTextContent('The run ended before anyone answered.');
		await expect.element(screen.getByTestId('send-answer')).not.toBeInTheDocument();
		await expect
			.element(screen.getByRole('link', { name: 'Open the run' }))
			.toHaveAttribute('href', '/runs/run_closed');
		await screen.unmount();
	});

	it('WaitingView (?everyone=1) updates open decision immediately when decision.answered and waiting.count arrive back-to-back', async () => {
		const d1 = makeDecision({ id: 'dec_keep', runId: 'run_keep', question: 'Keep open?' });
		const d2 = makeDecision({ id: 'dec_ext', runId: 'run_ext', question: 'External Answer Co?' });
		const answeredD2: Decision = {
			...d2,
			status: 'answered',
			answered: {
				value: 'wait',
				label: 'Reject',
				note: null,
				by: 'u2',
				at: '2026-11-27T12:05:00Z'
			}
		};
		mockState.url = new URL('http://localhost/waiting?everyone=1&d=dec_ext');

		const listSpy = vi
			.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [d1, d2], counts: { me: 0, team: 0, all: 2 } },
				cursor: '10'
			})
			.mockResolvedValueOnce({
				data: { items: [d1], counts: { me: 0, team: 0, all: 1 } },
				cursor: '12'
			});
		vi.spyOn(core, 'decision')
			.mockResolvedValueOnce({ data: d2, cursor: '10' })
			.mockResolvedValueOnce({ data: answeredD2, cursor: '12' });

		const screen = await render(WaitingView);
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('External Answer Co?');
		await expect.poll(() => listSpy.mock.calls.length).toBe(1);

		// Simulate server emitting decision.answered immediately followed by waiting.count (which triggers REFETCH on who === 'all').
		manager.handleEvent({
			cursor: '11',
			at: '2026-11-27T12:05:00Z',
			topics: ['decisions:all'],
			type: 'decision.answered',
			data: { decision: answeredD2 }
		});
		manager.handleEvent({
			cursor: '12',
			at: '2026-11-27T12:05:00Z',
			topics: ['waiting-count'],
			type: 'waiting.count',
			data: { me: 0, team: 0, all: 1 }
		});

		await expect.poll(() => listSpy.mock.calls.length).toBe(2);
		await expect
			.element(screen.getByTestId('decision-error'))
			.toHaveTextContent('Someone answered this already.');
		await expect.element(screen.getByTestId('answered-label')).toHaveTextContent('Reject.');
		await expect.element(screen.getByTestId('send-answer')).not.toBeInTheDocument();
		await expect.element(screen.getByRole('radio', { name: 'Everyone · 1' })).toBeVisible();
		await expect
			.poll(() => screen.container.querySelectorAll('[data-testid="inbox-row"]').length)
			.toBe(1);
		await screen.unmount();
	});

	it('WaitingView (?everyone=1) reconciles open decision via core.decision if a refetch drops it from the open inbox', async () => {
		const d1 = makeDecision({ id: 'dec_keep', runId: 'run_keep', question: 'Keep open?' });
		const d2 = makeDecision({ id: 'dec_ext', runId: 'run_ext', question: 'External Answer Co?' });
		const answeredD2: Decision = {
			...d2,
			status: 'answered',
			answered: {
				value: 'wait',
				label: 'Reject',
				note: null,
				by: 'u2',
				at: '2026-11-27T12:05:00Z'
			}
		};
		mockState.url = new URL('http://localhost/waiting?everyone=1&d=dec_ext');

		vi.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [d1, d2], counts: { me: 0, team: 0, all: 2 } },
				cursor: '10'
			})
			.mockResolvedValueOnce({
				data: { items: [d1], counts: { me: 0, team: 0, all: 1 } },
				cursor: '12'
			});
		const singleSpy = vi
			.spyOn(core, 'decision')
			.mockResolvedValueOnce({ data: d2, cursor: '10' })
			.mockResolvedValueOnce({ data: answeredD2, cursor: '12' });

		const screen = await render(WaitingView);
		await expect
			.element(screen.getByTestId('decision-question'))
			.toHaveTextContent('External Answer Co?');
		await expect.element(screen.getByRole('radio', { name: 'Everyone · 2' })).toBeVisible();

		// Simulate an SSE resync/refetch that drops dec_ext from the open list without delivering decision.answered.
		manager.handleReady({ clientId: 'c1', cursor: '12', resumed: false, topics: [] });

		await expect.poll(() => singleSpy.mock.calls.length).toBeGreaterThanOrEqual(2);
		await expect
			.element(screen.getByTestId('decision-error'))
			.toHaveTextContent('Someone answered this already.');
		await expect.element(screen.getByTestId('answered-label')).toHaveTextContent('Reject.');
		await expect.element(screen.getByTestId('send-answer')).not.toBeInTheDocument();
		await screen.unmount();
	});
});
