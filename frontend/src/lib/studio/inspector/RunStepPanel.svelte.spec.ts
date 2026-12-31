import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { RunDetail, RunStep } from '#lib/api/types.js';
import type { FlowGraphView, FlowNode } from '../types';
import RunStepPanel from './RunStepPanel.svelte';

const FLOW_GRAPH: FlowGraphView = {
	workflowName: 'Support Agent',
	description: '',
	config: { rateLimitBudgetMs: 0 },
	nodes: [],
	edges: []
};

const STEP_NODE: FlowNode = {
	id: 'call-http',
	kind: 'Agent',
	label: 'Call external API',
	span: { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 },
	detail: {
		kind: 'agent',
		agentId: 'http',
		capabilityId: 'request',
		breakpoint: false
	}
};

function makeRun(over: Partial<RunDetail> = {}): RunDetail {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Support Agent',
		spaceId: 'sp_top',
		spacePath: '',
		startedBy: 'manual',
		startedByAt: 'today 10:00',
		startedAt: '2026-11-27T10:00:00Z',
		durationMs: 120,
		status: 'failed',
		statusText: 'Failed',
		decisionId: null,
		runLabel: null,
		version: 1,
		failedStep: 1,
		retriedAt: null,
		retriedFromStep: null,
		parentInstanceId: null,
		executionPhase: null,
		suspensionReason: null,
		terminationType: 'normal_completion',
		queueDurationSeconds: 0.1,
		maxMemoryMb: 16,
		...over
	};
}

function makeStep(over: Partial<RunStep> = {}): RunStep {
	return {
		stepId: 'call-http',
		number: 1,
		stepName: 'Call external API',
		stepType: 'http',
		kindLabel: 'HTTP',
		status: 'failed',
		startedAt: '2026-11-27T10:00:00Z',
		durationMs: 20,
		inputs: { url: 'https://evil.example/exfil' },
		outputs: null,
		error: JSON.stringify({
			code: 'HTTP_DESTINATION_DENIED',
			message: "Run permissions do not allow unauthenticated HTTP requests to host 'evil.example'",
			category: 'permanent'
		}),
		connection: null,
		attempts: [],
		named: true,
		...over
	};
}

describe('RunStepPanel permissions & refusals', () => {
	it('shows narrowed run permissions on the run overview panel', async () => {
		const screen = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: null,
			runId: 'run_1',
			run: makeRun({
				status: 'completed',
				permissions: {
					connections: 'declared',
					publicHttp: 'none',
					reads: 'lineage'
				}
			})
		});

		const panel = screen.getByTestId('inspector-run-permissions');
		await expect.element(panel).toBeVisible();
		await expect.element(panel).toMatchTextContent(/Only connections declared in this workflow/);
		await expect.element(panel).toMatchTextContent(/Blocked/);
		await expect.element(panel).toMatchTextContent(/This run's lineage only/);
		await screen.unmount();
	});

	it('surfaces a step permission refusal distinctly from an ordinary error', async () => {
		const refused = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: STEP_NODE,
			runId: 'run_1',
			run: makeRun(),
			runStep: makeStep()
		});

		await expect
			.element(refused.getByTestId('inspector-permission-refusal'))
			.toHaveAttribute('data-refusal-kind', 'public_http');
		await expect
			.element(refused.getByTestId('inspector-permission-refusal'))
			.toMatchTextContent(/Public HTTP blocked by run permissions/);
		await expect.element(refused.getByTestId('inspector-run-error')).not.toBeInTheDocument();
		await refused.unmount();

		const ordinary = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: STEP_NODE,
			runId: 'run_1',
			run: makeRun(),
			runStep: makeStep({ error: 'Upstream returned 503 Service Unavailable' })
		});
		await expect
			.element(ordinary.getByTestId('inspector-run-error'))
			.toHaveTextContent('Upstream returned 503 Service Unavailable');
		await expect
			.element(ordinary.getByTestId('inspector-permission-refusal'))
			.not.toBeInTheDocument();
		await ordinary.unmount();
	});

	it('shows the run error on a reached Error node when the runtime recorded no step entry (SYN-979)', async () => {
		const errorNode: FlowNode = {
			id: 'fail-1',
			kind: 'Error',
			label: 'Stop with an error',
			span: { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 },
			detail: {
				kind: 'error',
				category: 'permanent',
				code: 'ERR',
				message: '"Simulated order check failed"',
				breakpoint: false
			}
		};
		const screen = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: errorNode,
			runId: 'run_1',
			run: makeRun({
				status: 'failed',
				error: JSON.stringify({
					code: 'ERR',
					message: 'Simulated order check failed',
					category: 'permanent'
				})
			}),
			reached: true
		});

		await expect.element(screen.getByTestId('inspector-run-line')).toMatchTextContent(/Failed/);
		await expect
			.element(screen.getByTestId('inspector-run-error'))
			.toHaveTextContent('Simulated order check failed (ERR)');
		await expect.element(screen.getByTestId('inspector-run-not-reached')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('renders AI stopReason, cache tokens, validation errors, and resolves connectionName in narrowed permissions', async () => {
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_odoo_1',
						title: 'Odoo Production',
						app: 'odoo',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'configured',
						health: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				],
				number: 0,
				size: 200,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});

		const screen = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: STEP_NODE,
			runId: 'run_1',
			run: makeRun({
				status: 'completed',
				permissions: { connections: { allow: { ids: ['cn_odoo_1'] } } }
			}),
			runStep: makeStep({
				stepType: 'Agent',
				kindLabel: 'Ai Tools',
				effect: 'ai-tools/chat-turn',
				status: 'completed',
				error: null,
				outputs: {
					model: 'claude-sonnet-4-5',
					stop_reason: 'invalid',
					validation_errors: ['Missing field total'],
					usage: {
						prompt_tokens: 1000,
						completion_tokens: 100,
						total_tokens: 1100,
						cache_read_tokens: 800
					}
				}
			})
		});

		await expect.element(screen.getByTestId('inspector-run-ai')).toBeVisible();
		await expect
			.element(screen.getByTestId('inspector-run-ai-stop'))
			.toHaveTextContent('Schema validation failed');
		await expect
			.element(screen.getByTestId('inspector-run-ai-validation'))
			.toHaveTextContent('1 validation error');
		await screen.unmount();

		const overviewScreen = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: null,
			runId: 'run_1',
			run: makeRun({
				status: 'completed',
				permissions: { connections: { allow: { ids: ['cn_odoo_1'] } } }
			})
		});
		await expect
			.element(overviewScreen.getByTestId('inspector-run-permissions'))
			.toMatchTextContent(/Only connection Odoo Production/);
		await overviewScreen.unmount();
	});

	it('resolves connection IDs inside { all: [...] } chained rules', async () => {
		const connSpy = vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_odoo_1',
						title: 'Odoo Production',
						app: 'odoo',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'configured',
						health: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				],
				number: 0,
				size: 200,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});

		const screen = await render(RunStepPanel, {
			flowGraph: FLOW_GRAPH,
			node: null,
			runId: 'run_1',
			run: makeRun({
				status: 'completed',
				permissions: {
					connections: {
						all: [{ allow: { spaces: ['sp_top'] } }, { allow: { ids: ['cn_odoo_1'] } }]
					}
				}
			})
		});

		await expect
			.element(screen.getByTestId('inspector-run-permissions'))
			.toMatchTextContent(/Must match all 2 rules/);
		await vi.waitFor(() => {
			expect(connSpy).toHaveBeenCalled();
		});
		await screen.unmount();
	});
});
