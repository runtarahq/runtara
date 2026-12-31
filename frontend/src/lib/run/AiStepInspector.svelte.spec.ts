import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { RunStep, RunSummary } from '#lib/api/types.js';
import { aiStepView } from '#lib/domain/ai-step.js';
import AiStepInspector from './AiStepInspector.svelte';

describe('AiStepInspector', () => {
	it('renders cache breakdown, correlated tool call with waiting child decision, error tool result, and streaming text', async () => {
		const step: RunStep = {
			stepId: 'turn',
			number: 4,
			stepName: 'turn',
			stepType: 'Agent',
			kindLabel: 'Ai Tools',
			effect: 'ai-tools/chat-turn',
			status: 'running',
			startedAt: '2026-12-01T10:00:00Z',
			durationMs: 11500,
			scopeId: 'turns~4',
			iterationIndex: 4,
			connection: { id: 'cn_llm', title: 'Local Llama' },
			attempts: [],
			named: true,
			inputs: {
				follow_up: 'Provide valid JSON.',
				pending_tool_results: [
					{ tool_call_id: 'tc_prev', content: 'Permission denied', is_error: true }
				]
			},
			outputs: {
				model: 'AtomicChat/Qwen4',
				stop_reason: 'invalid',
				validation_errors: ['Missing required field "summary"'],
				usage: {
					prompt_tokens: 35_042,
					completion_tokens: 418,
					total_tokens: 35_460,
					cache_read_tokens: 33_000
				},
				tool_calls: [
					{
						tool_call_id: 'tc_wf',
						name: 'wf_approve_order',
						arguments: { order_id: 'ORD-42' }
					}
				]
			},
			error: null
		};

		const childRun: RunSummary = {
			id: 'run_child_1',
			workflowId: 'wf_approve',
			workflowName: 'Approve order',
			spaceId: 'sp_1',
			spacePath: '',
			startedBy: 'child_run',
			startedAt: '2026-12-01T10:00:02Z',
			durationMs: null,
			status: 'suspended',
			statusText: 'Waiting',
			decisionId: 'dec_77',
			runLabel: 'turn-4-tc_wf'
		};

		const ai = aiStepView(step)!;
		const screen = await render(AiStepInspector, {
			step,
			ai,
			allSteps: [step],
			children: [childRun],
			stream: {
				4: { turn: 4, text: 'Drafting response...', done: false }
			},
			shownStatus: 'running'
		});

		await expect.element(screen.getByTestId('ai-step-model')).toHaveTextContent('AtomicChat/Qwen4');
		await expect
			.element(screen.getByTestId('ai-step-tokens'))
			.toHaveTextContent('35,460 total (35,042 in · 418 out)');
		await expect
			.element(screen.getByTestId('ai-step-cached'))
			.toHaveTextContent('33,000 read (94% of prompt)');
		await expect
			.element(screen.getByTestId('ai-step-streaming'))
			.toMatchTextContent(/Drafting response\.\.\./);
		await expect
			.element(screen.getByTestId('ai-step-validation-errors'))
			.toMatchTextContent(/Missing required field "summary"/);
		await expect
			.element(screen.getByTestId('ai-tool-result-card'))
			.toHaveAttribute('data-error', 'true');
		await expect
			.element(screen.getByTestId('ai-tool-call-child-run'))
			.toHaveAttribute('href', '/runs/run_child_1');
		await expect
			.element(screen.getByTestId('ai-tool-call-waiting-decision'))
			.toMatchTextContent(/Answer it →/);

		await screen.unmount();
	});
});
