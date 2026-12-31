import '../../routes/layout.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi } from '#lib/api/client.js';
import type { Decision, DecisionQuestion } from '#lib/api/types.js';
import { app } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import QuestionDetailView from './QuestionDetailView.svelte';
import QuestionsListView from './QuestionsListView.svelte';
import { whoseTopic } from './whose';

const { mockState, mockGoto } = vi.hoisted(() => ({
	mockState: {
		url: new URL('http://localhost/waiting/questions?everyone=1')
	},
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

function makeQuestion(overrides: Partial<DecisionQuestion> = {}): DecisionQuestion {
	return {
		key: 'wf_1/ask_split',
		question: 'Ship order [Order] in two parts?',
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spacePath: 'Operations',
		open: 1,
		oldestAt: '2026-11-27T11:00:00Z',
		facts: [{ key: 'order', label: 'Order', type: 'text' }],
		answers: [
			{ value: 'split', label: 'Split it', effect: 'Ships today.' },
			{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' }
		],
		canEdit: false,
		...overrides
	};
}

function makeDecision(overrides: Partial<Decision> = {}): Decision {
	return {
		id: 'dec_1',
		requestId: 'req_1',
		runId: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Ship split orders',
		spaceId: 'sp_ops',
		spacePath: 'Operations',
		question: 'Ship order #1042 in two parts?',
		why: null,
		facts: [{ label: 'Order', value: '#1042' }],
		questionKey: 'wf_1/ask_split',
		factValues: { order: '#1042' },
		warning: null,
		answer: {
			kind: 'choice',
			field: 'decision',
			options: [
				{ value: 'split', label: 'Split it', effect: 'Ships today.' },
				{ value: 'wait', label: 'Wait', effect: 'Ships Friday.' }
			],
			default: 'split'
		},
		bulk: true,
		assignee: { kind: 'person', personId: 'u_other', name: 'Other' },
		deadline: null,
		askedAt: '2026-11-27T11:00:00Z',
		status: 'open',
		answered: null,
		...overrides
	};
}

describe('Questions live topics and waiting.count.all (P1-5)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(() => {
		vi.restoreAllMocks();
		mockGoto.mockReset();
		mockState.url = new URL('http://localhost/waiting/questions?everyone=1');
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		app.workspace = {
			tenantId: 'org_acme',
			name: 'Acme',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'runtara.local',
			me: { id: 'u1', name: 'Ada', initials: 'AD', teamIds: [] }
		};
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('whoseTopic maps all to all', () => {
		expect(whoseTopic('me')).toBe('me');
		expect(whoseTopic('team')).toBe('team');
		expect(whoseTopic('all')).toBe('all');
	});

	it('QuestionsListView with ?everyone=1 subscribes to decisions:all and refetches on waiting.count', async () => {
		const setTopicsSpy = vi.spyOn(liveApi, 'setTopics');
		const qSpy = vi
			.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({ data: { items: [makeQuestion({ open: 1 })] }, cursor: '1' })
			.mockResolvedValueOnce({ data: { items: [makeQuestion({ open: 2 })] }, cursor: '2' });
		vi.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [], counts: { me: 0, team: 0, all: 1 } },
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: { items: [], counts: { me: 0, team: 0, all: 2 } },
				cursor: '2'
			});

		const screen = await render(QuestionsListView);
		await expect.element(screen.getByText('1 waiting')).toBeVisible();
		await expect
			.poll(() => setTopicsSpy.mock.calls.some((c) => c[1].includes('decisions:all')))
			.toBe(true);

		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'waiting.count',
			at: '2026-11-27T11:01:00Z',
			topics: ['waiting-count'],
			data: { me: 0, team: 0, all: 2 }
		});

		await expect.poll(() => qSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByText('2 waiting')).toBeVisible();
		await expect.element(screen.getByRole('radio', { name: 'Everyone · 2' })).toBeVisible();
		await screen.unmount();
	});

	it('QuestionDetailView with ?everyone=1 subscribes to decisions:all and refetches on waiting.count', async () => {
		mockState.url = new URL('http://localhost/waiting/questions/wf_1%2Fask_split?everyone=1');
		const setTopicsSpy = vi.spyOn(liveApi, 'setTopics');
		vi.spyOn(core, 'decisionQuestions')
			.mockResolvedValueOnce({ data: { items: [makeQuestion({ open: 1 })] }, cursor: '1' })
			.mockResolvedValueOnce({ data: { items: [makeQuestion({ open: 2 })] }, cursor: '2' });
		const dSpy = vi
			.spyOn(core, 'decisions')
			.mockResolvedValueOnce({
				data: { items: [makeDecision({ id: 'dec_1' })], counts: { me: 0, team: 0, all: 1 } },
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: {
					items: [
						makeDecision({ id: 'dec_1' }),
						makeDecision({
							id: 'dec_2',
							runId: 'run_2',
							facts: [{ label: 'Order', value: '#1043' }]
						})
					],
					counts: { me: 0, team: 0, all: 2 }
				},
				cursor: '2'
			});

		const screen = await render(QuestionDetailView, { questionKey: 'wf_1/ask_split' });
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/1 waiting/);
		await expect
			.poll(() => setTopicsSpy.mock.calls.some((c) => c[1].includes('decisions:all')))
			.toBe(true);

		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'waiting.count',
			at: '2026-11-27T11:01:00Z',
			topics: ['waiting-count'],
			data: { me: 0, team: 0, all: 2 }
		});

		await expect.poll(() => dSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('question-subtitle')).toMatchTextContent(/2 waiting/);
		await screen.unmount();
	});
});
