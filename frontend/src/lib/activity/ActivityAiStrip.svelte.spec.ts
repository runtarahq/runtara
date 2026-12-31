import '../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type {
	AiUsageRollupResponse,
	Page,
	RunDetail,
	RunSummary,
	Space,
	WorkflowSummary
} from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import ActivityAiStrip from './ActivityAiStrip.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

const SPACES: Space[] = [
	{
		id: 'sp_top',
		name: 'Runtara Demo',
		slug: 'runtara-demo',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function makeWorkflow(overrides: Partial<WorkflowSummary> = {}): WorkflowSummary {
	return {
		id: 'wf_eval',
		name: 'slugify-2',
		slug: 'document-extraction-eval',
		spaceId: 'sp_top',
		spacePath: 'Runtara Demo',
		tags: [],
		shares: [],
		owner: null,
		start: null,
		stepCount: 3,
		needsConnection: null,
		samplesReceived: 0,
		lastRun: null,
		latestFailedRunId: null,
		status: { tone: 'ok', text: 'Healthy' },
		needsAttention: false,
		runsToday: 1,
		updated: '2026-12-19T12:00:00Z',
		...overrides
	};
}

describe('ActivityAiStrip (F11 + F14)', () => {
	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		session.me = {
			org_id: 'org_1',
			user_id: 'u1',
			email: 'u1@example.com',
			name: 'Local User',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 'org_1',
			name: 'Runtara Demo',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'UTC',
			host: 'http://localhost',
			me: { id: 'u1', name: 'Local User', initials: 'LU', teamIds: [] }
		};
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: [] },
			cursor: '1'
		});
		await reloadSpaces();
	});

	it('renders AI Usage & Latest Evaluation cards, opens Breakdown dialog, and launches Run evals', async () => {
		const usage: AiUsageRollupResponse = {
			spaceId: 'sp_top',
			cut: null,
			since: '2026-12-13T00:00:00Z',
			until: '2026-12-20T00:00:00Z',
			totals: {
				runsCount: 47,
				calls: 192,
				promptTokens: 4_000_000,
				completionTokens: 820_000,
				cacheReadTokens: 3_280_000,
				cacheWriteTokens: 0,
				totalTokens: 4_820_000,
				estimatedCostUsd: 12.48
			},
			byModel: [
				{
					model: 'claude-sonnet-4-6',
					runsCount: 47,
					calls: 192,
					promptTokens: 4_000_000,
					completionTokens: 820_000,
					cacheReadTokens: 3_280_000,
					cacheWriteTokens: 0,
					totalTokens: 4_820_000,
					estimatedCostUsd: 12.48
				}
			],
			byWorkflow: [
				{
					workflowId: 'wf_agent',
					workflowName: 'AI agent',
					runsCount: 47,
					calls: 192,
					promptTokens: 4_000_000,
					completionTokens: 820_000,
					cacheReadTokens: 3_280_000,
					cacheWriteTokens: 0,
					totalTokens: 4_820_000,
					estimatedCostUsd: 12.48,
					byModel: []
				}
			]
		};

		const evalSummaryRun: RunSummary = {
			id: 'run_eval_1',
			workflowId: 'wf_eval',
			workflowName: 'slugify-2',
			spaceId: 'sp_top',
			spacePath: 'Runtara Demo',
			startedBy: 'manual',
			startedAt: '2026-12-19T12:00:00Z',
			durationMs: 1200,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null
		};
		const evalDetail: RunDetail = {
			...evalSummaryRun,
			version: 5,
			usedVersion: 5,
			startedByAt: '2026-12-19T12:00:00Z',
			failedStep: null,
			retriedAt: null,
			retriedFromStep: null,
			terminationType: 'normal_completion',
			executionPhase: null,
			queueDurationSeconds: 0,
			maxMemoryMb: 64,
			outputs: {
				cases: 3,
				fields: 12,
				correct: 12,
				accuracy: 1,
				failed: 0,
				results: [
					{ fields: 4, wrong: [], failure: null },
					{ fields: 4, wrong: [], failure: null },
					{ fields: 4, wrong: [], failure: null }
				]
			}
		};
		const runsPage: Page<RunSummary> = {
			content: [evalSummaryRun],
			number: 0,
			size: 20,
			totalElements: 1,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: 1
		};

		vi.spyOn(core, 'spaceAiUsage').mockResolvedValue(usage);
		vi.spyOn(core, 'runs').mockResolvedValue({ data: runsPage, cursor: '1' });
		vi.spyOn(core, 'run').mockResolvedValue({ data: evalDetail, cursor: '1' });
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_eval',
			name: 'slugify-2',
			description: '',
			created: '2026-01-01T00:00:00Z',
			updated: '2026-12-19T12:00:00Z',
			currentVersionNumber: 5,
			lastVersionNumber: 5,
			inputSchema: {}
		});
		vi.spyOn(core, 'workflowVersions').mockResolvedValue({ data: [], cursor: '1' });
		const execSpy = vi
			.spyOn(core, 'executeWorkflow')
			.mockResolvedValue({ instanceId: 'run_new_eval', status: 'running' });

		const screen = await render(ActivityAiStrip, {
			scope: { spaceId: 'sp_top' },
			workflows: [makeWorkflow()]
		});

		await expect
			.element(screen.getByTestId('activity-ai-usage-line'))
			.toHaveTextContent('47 agent runs · 4.82M tokens · 82% cached');
		await expect
			.element(screen.getByTestId('activity-latest-eval-line'))
			.toHaveTextContent('slugify-2 12 / 12 passed · v5');

		// Open Breakdown dialog
		await screen.getByTestId('activity-ai-breakdown-btn').click();
		await expect.element(screen.getByTestId('ai-usage-breakdown-dialog')).toBeVisible();
		await expect
			.element(screen.getByTestId('ai-usage-by-model'))
			.toMatchTextContent(/claude-sonnet-4-6/);
		await expect.element(screen.getByTestId('ai-usage-by-workflow')).toMatchTextContent(/AI agent/);
		await screen.getByRole('button', { name: 'Close' }).click();

		// Run evals launches workflow when no inputs are needed
		await screen.getByTestId('activity-run-evals-btn').click();
		await expect.poll(() => execSpy.mock.calls.length).toBe(1);
		expect(mockGoto).toHaveBeenCalledWith('/runs/run_new_eval');

		await screen.unmount();
	});

	it('renders clean empty states when there is no AI usage or eval runs', async () => {
		vi.spyOn(core, 'spaceAiUsage').mockResolvedValue({
			spaceId: 'sp_top',
			cut: null,
			since: '2026-12-13T00:00:00Z',
			until: '2026-12-20T00:00:00Z',
			totals: {
				runsCount: 0,
				calls: 0,
				promptTokens: 0,
				completionTokens: 0,
				cacheReadTokens: 0,
				cacheWriteTokens: 0,
				totalTokens: 0,
				estimatedCostUsd: null
			},
			byModel: [],
			byWorkflow: []
		});
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 20,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ActivityAiStrip, {
			scope: { spaceId: 'sp_top' },
			workflows: []
		});

		await expect
			.element(screen.getByTestId('activity-ai-usage-line'))
			.toHaveTextContent('No AI usage in the last 7 days');
		await expect
			.element(screen.getByTestId('activity-latest-eval-line'))
			.toHaveTextContent('No evaluation runs in the last 7 days');
		expect(screen.getByTestId('activity-ai-breakdown-btn').query()).toBeNull();

		await screen.unmount();
	});

	it('forwards range since/until and workflowId to spaceAiUsage and runs, and updates copy for non-7d ranges (R2-5)', async () => {
		const usageSpy = vi.spyOn(core, 'spaceAiUsage').mockResolvedValue({
			spaceId: 'sp_top',
			cut: null,
			since: '2026-12-01T00:00:00.000Z',
			until: '2026-12-04T00:00:00.000Z',
			totals: {
				runsCount: 0,
				calls: 0,
				promptTokens: 0,
				completionTokens: 0,
				cacheReadTokens: 0,
				cacheWriteTokens: 0,
				totalTokens: 0,
				estimatedCostUsd: null
			},
			byModel: [],
			byWorkflow: []
		});
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 20,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ActivityAiStrip, {
			scope: { spaceId: 'sp_top', cut: 'sp_eu' },
			range: 'custom',
			from: '2026-12-01',
			to: '2026-12-03',
			timeZone: 'UTC',
			workflowId: 'wf_eval',
			workflows: [makeWorkflow({ id: 'wf_eval', name: 'Invoice Eval' })]
		});

		await expect.poll(() => usageSpy.mock.calls.length).toBe(1);
		expect(usageSpy).toHaveBeenCalledWith('sp_top', {
			cut: 'sp_eu',
			since: '2026-12-01T00:00:00.000Z',
			until: '2026-12-04T00:00:00.000Z',
			workflowId: 'wf_eval'
		});
		expect(runsSpy).toHaveBeenCalledWith({
			spaceId: 'sp_top',
			cut: 'sp_eu',
			range: 'custom',
			createdFrom: '2026-12-01T00:00:00.000Z',
			createdTo: '2026-12-04T00:00:00.000Z',
			show: 'completed',
			size: 20,
			workflowId: 'wf_eval'
		});
		await expect
			.element(screen.getByTestId('activity-ai-usage-card'))
			.toMatchTextContent(/AI USAGE · SELECTED DATES · INVOICE EVAL/);
		await expect
			.element(screen.getByTestId('activity-ai-usage-line'))
			.toHaveTextContent('No AI usage in these dates');
		await expect
			.element(screen.getByTestId('activity-latest-eval-line'))
			.toHaveTextContent('No evaluation runs in these dates');
		await screen.unmount();
	});
});
