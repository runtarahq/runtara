import { describe, expect, it } from 'vitest';
import type { RunDetail, RunStep } from '#lib/api/types.js';
import {
	aiRunSummary,
	aiStepView,
	cacheHitPercentage,
	formatAiTokens,
	formatAiTokensSplit,
	isAiStep,
	stopReasonInfo
} from './ai-step';

function makeRun(over: Partial<RunDetail> = {}): RunDetail {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'AI agent',
		spaceId: 'sp_1',
		spacePath: '',
		startedBy: 'child_run',
		startedByAt: 'child_run',
		startedAt: '2026-12-01T10:00:00Z',
		durationMs: 98_000,
		status: 'completed',
		statusText: 'Finished',
		decisionId: null,
		version: 1,
		failedStep: null,
		retriedAt: null,
		retriedFromStep: null,
		executionPhase: null,
		terminationType: 'normal_completion',
		queueDurationSeconds: 0.1,
		maxMemoryMb: 64,
		...over
	};
}

function makeStep(over: Partial<RunStep> = {}): RunStep {
	return {
		stepId: 'turn',
		number: 4,
		stepName: 'Turn',
		stepType: 'Agent',
		kindLabel: 'Ai Tools',
		effect: 'ai-tools/chat-turn',
		status: 'completed',
		startedAt: '2026-12-01T10:00:00Z',
		durationMs: 11_500,
		inputs: null,
		outputs: null,
		error: null,
		connection: { id: 'cn_llm', title: 'Local Llama' },
		attempts: [],
		named: true,
		...over
	};
}

describe('aiStepView', () => {
	it('detects ai-tools steps by effect and extracts model, camelCase usage, prompt, and structured output', () => {
		const step = {
			effect: 'ai-tools/text-completion',
			kindLabel: 'Ai Tools',
			inputs: {
				system_prompt: 'Extract invoice fields.',
				prompt: 'Invoice #42 total $199.00',
				model: 'mistral-small-latest',
				connectionId: 'conn-1'
			},
			outputs: {
				text: '{"invoice":"42","total":199}',
				model: 'mistral-small-2503',
				usage: { promptTokens: 890, completionTokens: 350, totalTokens: 1240 },
				structured_output: { invoice: '42', total: 199 }
			}
		};

		expect(isAiStep(step)).toBe(true);
		const view = aiStepView(step);
		expect(view).toEqual({
			capabilityLabel: 'Text completion',
			model: 'mistral-small-2503',
			usage: {
				promptTokens: 890,
				completionTokens: 350,
				totalTokens: 1240,
				cacheReadTokens: null,
				cacheWriteTokens: null
			},
			stopReason: null,
			stopReasonInfo: null,
			action: null,
			validationErrors: [],
			reasoning: null,
			cacheEnabled: null,
			streamed: false,
			followUp: null,
			thinking: null,
			documents: [],
			systemPrompt: 'Extract invoice fields.',
			prompt: 'Invoice #42 total $199.00',
			messages: [],
			outputText: '{"invoice":"42","total":199}',
			structuredOutput: { invoice: '42', total: 199 },
			hasStructuredOutput: true,
			toolCalls: [],
			pendingToolResults: []
		});
		expect(formatAiTokens(view!.usage!)).toBe('1,240 tokens (890 in · 350 out)');
	});

	it('parses cache tokens, stopReason, validationErrors, reasoning, followUp, and pendingToolResults', () => {
		const doc = {
			$runtaraBlob: 'blob_12345678',
			filename: 'invoice.pdf',
			contentType: 'application/pdf',
			sizeBytes: 12000
		};
		const view = aiStepView({
			effect: 'ai-tools/chat-turn',
			kindLabel: 'Ai Tools',
			inputs: {
				system_prompt: 'Be concise.',
				user_prompt: 'Inspect invoice.',
				documents: [doc],
				reasoning: 'high',
				cache: true,
				stream: true,
				follow_up: 'Your answer did not match the schema: missing total.',
				pending_tool_results: [
					{ tool_call_id: 'tc_0', content: { failed: 'Connection refused' }, is_error: true }
				],
				chat_history: [
					{
						role: 'assistant',
						content: [
							{ type: 'thinking', thinking: 'Checking fields carefully.' },
							{ type: 'tool_use', id: 'tc_0', name: 'fetch_invoice', input: { id: 42 } }
						]
					},
					{
						role: 'user',
						content: [
							{ type: 'tool_result', tool_call_id: 'tc_0', content: 'oops', is_error: true },
							doc
						]
					}
				]
			},
			outputs: {
				action: 'invalid',
				stop_reason: 'invalid',
				validation_errors: ['missing required property "total"'],
				thinking: 'Retrying with numeric total.',
				model: 'claude-sonnet-4-5',
				usage: {
					prompt_tokens: 10_000,
					completion_tokens: 500,
					total_tokens: 10_500,
					cache_read_tokens: 8_000,
					cache_write_tokens: 1_200
				},
				tool_calls: [
					{ tool_call_id: 'tc_1', name: 'write_source', arguments: { workflow_id: 'wf_2' } }
				]
			}
		});

		expect(view?.usage).toEqual({
			promptTokens: 10_000,
			completionTokens: 500,
			totalTokens: 10_500,
			cacheReadTokens: 8_000,
			cacheWriteTokens: 1_200
		});
		expect(formatAiTokens(view!.usage!)).toBe(
			'10,500 tokens (8,000 cached · 10,000 in · 500 out · 1,200 cache write)'
		);
		expect(formatAiTokensSplit(view!.usage!)).toBe('10,500 total (10,000 in · 500 out)');
		expect(cacheHitPercentage(view!.usage)).toBe(80);
		expect(view?.stopReason).toBe('invalid');
		expect(view?.stopReasonInfo).toEqual({
			raw: 'invalid',
			label: 'Schema validation failed',
			tone: 'failed'
		});
		expect(view?.action).toBe('invalid');
		expect(view?.validationErrors).toEqual(['missing required property "total"']);
		expect(view?.reasoning).toBe('high');
		expect(view?.cacheEnabled).toBe(true);
		expect(view?.streamed).toBe(true);
		expect(view?.followUp).toBe('Your answer did not match the schema: missing total.');
		expect(view?.thinking).toBe('Retrying with numeric total.');
		expect(view?.documents).toEqual([doc]);
		expect(view?.prompt).toBe('Inspect invoice.');
		expect(view?.pendingToolResults).toEqual([
			{ toolCallId: 'tc_0', content: { failed: 'Connection refused' }, isError: true }
		]);
		expect(view?.toolCalls).toEqual([
			{ toolCallId: 'tc_1', name: 'write_source', arguments: { workflow_id: 'wf_2' } }
		]);
		expect(view?.messages[0].parts).toEqual([
			{ kind: 'thinking', text: 'Checking fields carefully.' },
			{ kind: 'tool_use', id: 'tc_0', name: 'fetch_invoice', input: { id: 42 } }
		]);
		expect(view?.messages[1].parts).toEqual([
			{ kind: 'tool_result', toolCallId: 'tc_0', content: 'oops', isError: true },
			{ kind: 'blob', blob: doc }
		]);
	});

	it('falls back to kindLabel for legacy runs without effect and ignores non-AI steps', () => {
		const legacy = aiStepView({
			effect: null,
			kindLabel: 'Ai Tools',
			inputs: { prompt: 'Summarize this' },
			outputs: { text: 'Summary.', model: 'gpt-4o-mini' }
		});
		expect(legacy?.model).toBe('gpt-4o-mini');
		expect(legacy?.prompt).toBe('Summarize this');

		expect(
			aiStepView({
				effect: 'http/http-request',
				kindLabel: 'Http',
				inputs: { url: 'https://example.com' },
				outputs: { status: 200 }
			})
		).toBeNull();
	});

	it('maps all stopReason variants to human labels and tones', () => {
		expect(stopReasonInfo('end')).toEqual({ raw: 'end', label: 'Ended normally', tone: 'ok' });
		expect(stopReasonInfo('budget')).toEqual({
			raw: 'budget',
			label: 'Hit token budget',
			tone: 'waiting'
		});
		expect(stopReasonInfo('max_iterations')).toEqual({
			raw: 'max_iterations',
			label: 'Hit turn limit',
			tone: 'waiting'
		});
		expect(stopReasonInfo('refusal')).toEqual({
			raw: 'refusal',
			label: 'Model refused',
			tone: 'failed'
		});
	});
});

describe('aiRunSummary', () => {
	it('aggregates multi-turn steps and agent outputs into a run summary', () => {
		const run = makeRun({
			inputs: { data: { tokenBudget: 300_000 } },
			outputs: {
				response: 'Updated slugify-2 to version 5',
				iterations: 2,
				toolCalls: [{ name: 'write_source' }],
				memorySaved: false,
				stopReason: 'end',
				usage: {
					prompt_tokens: 250_000,
					completion_tokens: 2_624,
					total_tokens: 252_624,
					cache_read_tokens: 209_894
				},
				validationErrors: []
			}
		});
		const steps: RunStep[] = [
			makeStep({
				stepId: 'turns',
				stepType: 'While',
				kindLabel: 'While',
				effect: null,
				iterationStats: { completed: 2, total: 2, failed: 0 }
			}),
			makeStep({
				scopeId: 'turns~0',
				iterationIndex: 0,
				inputs: { user_prompt: 'Fix slugify' },
				outputs: {
					action: 'invalid',
					stop_reason: 'invalid',
					validation_errors: ['bad field'],
					usage: { prompt_tokens: 100_000, completion_tokens: 1_000, total_tokens: 101_000 }
				}
			}),
			makeStep({
				scopeId: 'turns~1',
				iterationIndex: 1,
				inputs: { follow_up: 'Repair JSON' },
				outputs: {
					action: 'complete',
					stop_reason: 'end',
					response: 'Updated slugify-2 to version 5',
					usage: {
						prompt_tokens: 150_000,
						completion_tokens: 1_624,
						total_tokens: 151_624,
						cache_read_tokens: 209_894
					}
				}
			})
		];

		const summary = aiRunSummary(run, steps);
		expect(summary).toMatchObject({
			turns: 2,
			toolCallCount: 1,
			retriedCount: 2,
			cacheHitPct: 84,
			tokenBudget: 300_000,
			stopReason: 'end',
			memorySaved: false,
			hasAgentOutput: true,
			response: 'Updated slugify-2 to version 5'
		});
		expect(summary?.usage?.totalTokens).toBe(252_624);
	});

	it('returns null for non-AI runs', () => {
		const run = makeRun({ outputs: { ok: true } });
		const steps: RunStep[] = [
			makeStep({
				stepId: 'http-1',
				effect: 'http/http-request',
				kindLabel: 'HTTP',
				inputs: { url: 'https://example.com' },
				outputs: { status: 200 }
			})
		];
		expect(aiRunSummary(run, steps)).toBeNull();
	});
});
