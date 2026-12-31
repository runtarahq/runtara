import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { RunSummary } from '#lib/api/types.js';
import type { AiRunSummary } from '#lib/domain/ai-step.js';
import AiRunSummaryCard from './AiRunSummaryCard.svelte';

const SUMMARY: AiRunSummary = {
	turns: 9,
	toolCallCount: 9,
	retriedCount: 1,
	usage: {
		promptTokens: 250_000,
		completionTokens: 2_624,
		totalTokens: 252_624,
		cacheReadTokens: 209_894,
		cacheWriteTokens: null
	},
	cacheHitPct: 84,
	tokenBudget: 300_000,
	stopReason: 'end',
	stopReasonInfo: { raw: 'end', label: 'Ended normally', tone: 'ok' },
	validationErrors: [],
	memorySaved: true,
	hasAgentOutput: true,
	response: 'Updated slugify-2'
};

describe('AiRunSummaryCard', () => {
	it('renders the quiet hairline summary strip with parent, child count, and pending child decision link', async () => {
		const parentRun: RunSummary = {
			id: '11c8a36c-0000-0000-0000-000000000000',
			workflowId: 'wf_parent',
			workflowName: 'Workflow factory',
			spaceId: 'sp_1',
			spacePath: '',
			startedBy: 'manual',
			startedAt: '2026-12-01T10:00:00Z',
			durationMs: null,
			status: 'running',
			statusText: 'Running',
			decisionId: null
		};
		const pendingChild: RunSummary = {
			id: 'child_wait',
			workflowId: 'wf_approve',
			workflowName: 'Approve deployment',
			spaceId: 'sp_1',
			spacePath: '',
			startedBy: 'child_run',
			startedAt: '2026-12-01T10:01:00Z',
			durationMs: null,
			status: 'suspended',
			statusText: 'Waiting',
			decisionId: 'dec_99'
		};

		const screen = await render(AiRunSummaryCard, {
			summary: SUMMARY,
			parentInstanceId: parentRun.id,
			parentRun,
			childCount: 3,
			pendingDecisions: [pendingChild]
		});

		const strip = screen.getByTestId('ai-run-summary');
		await expect.element(strip).toBeVisible();
		await expect.element(strip).toMatchTextContent(/9\s*turns/);
		await expect.element(strip).toMatchTextContent(/9\s*tool calls\s*\(1 retried\)/);
		await expect.element(strip).toMatchTextContent(/252,624\s*tokens\s*\(209,894 cached · 84%\)/);
		await expect.element(strip).toMatchTextContent(/Ended normally\s*end/);
		await expect.element(strip).toMatchTextContent(/Part of Workflow factory 11c8a36c/);
		await expect.element(strip).toMatchTextContent(/3\s*child runs/);

		const answerLink = screen.getByTestId('ai-run-answer-child-decision');
		await expect.element(answerLink).toHaveAttribute('href', '/waiting?d=dec_99');
		await expect.element(answerLink).toHaveTextContent('Answer it →');
		await screen.unmount();
	});
});
