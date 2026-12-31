import { describe, expect, it } from 'vitest';
import type { RunStep, RunSummary } from '#lib/api/types.js';
import {
	buildStepTree,
	correlateToolCalls,
	parseScopeIterationIndex,
	pendingChildDecisions,
	toolDispatchLabel
} from './run-tree';

function makeStep(over: Partial<RunStep>): RunStep {
	return {
		stepId: 's',
		number: 1,
		stepName: 'Step',
		stepType: 'Agent',
		kindLabel: 'Ai Tools',
		status: 'completed',
		startedAt: '2026-12-01T10:00:00Z',
		durationMs: 100,
		inputs: null,
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		named: true,
		...over
	};
}

function makeChild(over: Partial<RunSummary>): RunSummary {
	return {
		id: 'child_1',
		workflowId: 'wf_child',
		workflowName: 'Approve Discount',
		spaceId: 'sp_1',
		spacePath: '',
		startedBy: 'child_run',
		startedAt: '2026-12-01T10:00:05Z',
		durationMs: null,
		status: 'completed',
		statusText: 'Finished',
		decisionId: null,
		runLabel: null,
		...over
	};
}

describe('run-tree', () => {
	it('parses iteration index from scopeId frames', () => {
		expect(parseScopeIterationIndex('turns~0')).toBe(0);
		expect(parseScopeIterationIndex('turns~4.dispatch~2')).toBe(2);
		expect(parseScopeIterationIndex(null)).toBeNull();
	});

	it('returns flat rootNodes when steps have no scopeId', () => {
		const tree = buildStepTree([
			makeStep({ stepId: 's1', number: 1 }),
			makeStep({ stepId: 's2', number: 2 })
		]);
		expect(tree.hasScopes).toBe(false);
		expect(tree.rootNodes).toHaveLength(2);
		expect(tree.rootNodes[0].isLoop).toBe(false);
	});

	it('groups multi-turn AI loop iterations with nested dispatch tool steps and unloaded scopes', () => {
		const steps: RunStep[] = [
			makeStep({
				stepId: 'tools',
				number: 1,
				stepName: 'List workflows',
				stepType: 'Control',
				kindLabel: 'Control',
				effect: 'control/list-workflows'
			}),
			makeStep({
				stepId: 'turns',
				number: 3,
				stepName: 'turns',
				stepType: 'While',
				kindLabel: 'While',
				childScopeIds: ['turns~0', 'turns~1', 'turns~2']
			}),
			makeStep({
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				effect: 'ai-tools/chat-turn',
				scopeId: 'turns~0',
				iterationIndex: 0,
				inputs: { user_prompt: 'Create slugify-2' },
				outputs: {
					action: 'invalid',
					validation_errors: ['bad syntax'],
					stop_reason: 'invalid'
				}
			}),
			makeStep({
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				effect: 'ai-tools/chat-turn',
				scopeId: 'turns~1',
				iterationIndex: 1,
				inputs: { follow_up: 'Repair syntax' },
				outputs: {
					action: 'tools',
					tool_calls: [
						{
							tool_call_id: 'tc_1',
							name: 'runtara_invoke',
							arguments: { tool_name: 'write_source', args: { slug: 'slugify-2' } }
						}
					]
				}
			}),
			makeStep({
				stepId: 'dispatch',
				number: 6,
				stepName: 'dispatch',
				stepType: 'Split',
				kindLabel: 'Split',
				scopeId: 'turns~1',
				iterationIndex: 1,
				childScopeIds: ['turns~1.dispatch~0']
			}),
			makeStep({
				stepId: 'mcp-invoke',
				number: 7,
				stepName: 'mcp-invoke',
				stepType: 'Agent',
				kindLabel: 'MCP',
				effect: 'mcp/mcp-tool-invoke',
				scopeId: 'turns~1.dispatch~0',
				parentScopeId: 'turns~1',
				iterationIndex: 0,
				durationMs: 42,
				connection: { id: 'cn_mcp', title: 'Runtara self (MCP)' },
				inputs: { tool_name: 'write_source' }
			})
		];

		const tree = buildStepTree(steps);
		expect(tree.hasScopes).toBe(true);
		expect(tree.rootNodes).toHaveLength(2);

		const loop = tree.rootNodes[1];
		expect(loop.isLoop).toBe(true);
		expect(loop.unloadedScopeIds).toEqual(['turns~2']);
		expect(loop.iterations).toHaveLength(2);

		expect(loop.iterations[0].label).toBe('Turn 1');
		expect(loop.iterations[0].subtitle).toBe('validation retry');
		expect(loop.iterations[0].status).toBe('suspended');
		expect(loop.iterations[0].primaryKey).toBe('turn@turns~0');

		expect(loop.iterations[1].label).toBe('Turn 2');
		expect(loop.iterations[1].subtitle).toBe('write_source · slugify-2');
		expect(loop.iterations[1].toolSteps.map((s) => s.stepId)).toEqual(['mcp-invoke']);
		expect(toolDispatchLabel(loop.iterations[1].toolSteps[0])).toBe('write_source');
	});

	it('correlates tool calls with child runs and surfaces pending child decisions', () => {
		const turnStep = makeStep({
			stepId: 'turn',
			scopeId: 'turns~1',
			iterationIndex: 1
		});
		const mcpStep = makeStep({
			stepId: 'mcp-invoke',
			effect: 'mcp/mcp-tool-invoke',
			scopeId: 'turns~1.dispatch~0',
			parentScopeId: 'turns~1',
			inputs: { tool_name: 'write_source' }
		});
		const toolStartStep = makeStep({
			stepId: 'tool-start',
			effect: 'control/start',
			scopeId: 'turns~1.dispatch~1',
			parentScopeId: 'turns~1',
			inputs: { workflowId: 'wf_child', runLabel: 'turn-1-tc_wf' },
			outputs: { instanceId: 'run_child_wait' }
		});

		const children: RunSummary[] = [
			makeChild({
				id: 'run_child_wait',
				status: 'suspended',
				decisionId: 'dec_42',
				runLabel: 'turn-1-tc_wf'
			})
		];

		const correlations = correlateToolCalls(
			turnStep,
			[
				{
					toolCallId: 'tc_mcp',
					name: 'runtara_invoke',
					arguments: { tool_name: 'write_source' }
				},
				{
					toolCallId: 'tc_wf',
					name: 'wf_approve_discount',
					arguments: { amount: 500 }
				}
			],
			[turnStep, mcpStep, toolStartStep],
			children
		);

		expect(correlations[0].dispatchStep?.stepId).toBe('mcp-invoke');
		expect(correlations[0].childRun).toBeNull();
		expect(correlations[1].childRun?.id).toBe('run_child_wait');
		expect(correlations[1].dispatchStep?.stepId).toBe('tool-start');

		expect(pendingChildDecisions(children).map((c) => c.decisionId)).toEqual(['dec_42']);
	});
});
