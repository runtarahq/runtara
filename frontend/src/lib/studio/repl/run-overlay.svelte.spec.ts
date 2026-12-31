import '../../../routes/layout.css';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type { RunDetail, RunStep } from '#lib/api/types.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import StudioCanvas from '../canvas/StudioCanvas.svelte';
import { formatRunBadgeText } from '../canvas/run-badge';
import { ensureWasmLoaded, projectLispFlowGraph, setAgentCatalog } from '../wasm';
import { RunOverlayController } from './run-overlay.svelte';

function makeRunDetail(over: Partial<RunDetail> = {}): RunDetail {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Smoke',
		spaceId: 'sp_1',
		spacePath: 'Ops',
		startedBy: 'Manual',
		startedByAt: 'Manual · 10:00',
		startedAt: '2026-11-28T00:00:00Z',
		durationMs: null,
		status: 'running',
		statusText: 'Running',
		decisionId: null,
		runLabel: null,
		version: 1,
		inputs: { orderId: 'ord-1' },
		state: {},
		stateUpdatedAt: null,
		failedStep: null,
		retriedAt: null,
		retriedFromStep: null,
		parentInstanceId: null,
		executionPhase: 'running',
		terminationType: null,
		suspensionReason: null,
		queueDurationSeconds: 0,
		processingOverheadSeconds: 0,
		maxMemoryMb: 32,
		guestOutput: null,
		...over
	};
}

function makeStep(stepId: string, over: Partial<RunStep> = {}): RunStep {
	return {
		stepId,
		number: 1,
		stepName: stepId,
		stepType: 'Log',
		kindLabel: 'Log',
		status: 'running',
		startedAt: '2026-11-28T00:00:00Z',
		durationMs: null,
		inputs: { message: 'hello' },
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		named: true,
		...over
	};
}

describe('RunOverlayController (Chromium browser)', () => {
	let activeLiveClient: ReturnType<typeof createLiveClient> | null = null;

	beforeAll(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog([
			{
				id: 'http',
				name: 'HTTP',
				description: 'HTTP requests',
				hasSideEffects: true,
				supportsConnections: true,
				integrationIds: [],
				capabilities: [
					{
						id: 'http-request',
						name: 'HTTP Request',
						description: 'HTTP request',
						inputType: 'HttpRequestInput',
						inputs: [{ name: 'url', type: 'string', required: true }],
						output: { type: 'object' },
						hasSideEffects: true,
						isIdempotent: false,
						rateLimited: false
					}
				]
			}
		]);
	});

	afterEach(() => {
		activeLiveClient?.stop();
		activeLiveClient = null;
		vi.restoreAllMocks();
	});

	it('avoids duplicate reloads on identical runId in direct-fallback mode and handles undefined durationMs in formatRunBadgeText', async () => {
		const runSpy = vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_direct', status: 'completed' }),
			cursor: '1'
		});
		const stepsSpy = vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_direct',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 1,
				steps: [makeStep('s1', { status: 'completed', durationMs: 10 })]
			},
			cursor: '1'
		});

		const controller = new RunOverlayController();
		controller.setRunId('run_direct');
		await vi.waitFor(() => {
			expect(controller.stepsById?.['s1']?.status).toBe('completed');
		});
		expect(runSpy).toHaveBeenCalledTimes(1);
		expect(stepsSpy).toHaveBeenCalledTimes(1);

		// Calling setRunId with the same runId in direct mode must be a no-op
		controller.setRunId('run_direct');
		expect(runSpy).toHaveBeenCalledTimes(1);
		expect(controller.stepsById?.['s1']?.status).toBe('completed');

		controller.destroy();

		// formatRunBadgeText with undefined durationMs must not render "undefinedms"
		expect(
			formatRunBadgeText(
				makeStep('s_undef', {
					status: 'failed',
					durationMs: undefined as unknown as null
				})
			)
		).toBe('Failed');
		expect(
			formatRunBadgeText(
				makeStep('s_undef_w', {
					status: 'suspended',
					durationMs: undefined as unknown as null
				})
			)
		).toBe('Waiting');
		expect(
			formatRunBadgeText(
				makeStep('s_undef_f', {
					status: 'completed',
					durationMs: undefined as unknown as null
				})
			)
		).toBe('Finished');
	});

	it('regression (T2-F13-04): setRunId fetches immediately and sets notFound = true on first 404 without retries', async () => {
		const runSpy = vi
			.spyOn(core, 'run')
			.mockRejectedValueOnce(new ApiRequestError(404, 'not_found', 'Missing historical run'));

		const controller = new RunOverlayController();
		controller.setRunId('run_missing_immediate');

		await vi.waitFor(() => {
			expect(controller.notFound).toBe(true);
		});
		expect(controller.loading).toBe(false);
		expect(runSpy).toHaveBeenCalledTimes(1);
		await new Promise((r) => setTimeout(r, 80));
		expect(runSpy).toHaveBeenCalledTimes(1);
		controller.destroy();
	});

	it('loads steps, applies live SSE run.step and run.changed refetch, and degrades cleanly on 404', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_1'], cursor: '1' },
			cursor: '1'
		});
		activeLiveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(activeLiveClient);
		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '1',
			resumed: false,
			topics: []
		});

		const runSpy = vi
			.spyOn(core, 'run')
			.mockResolvedValueOnce({ data: makeRunDetail(), cursor: '1' })
			.mockResolvedValueOnce({
				data: makeRunDetail({ status: 'completed', statusText: 'Finished', state: { done: true } }),
				cursor: '3'
			});

		const stepsSpy = vi
			.spyOn(core, 'steps')
			.mockResolvedValueOnce({
				data: {
					count: 1,
					instanceId: 'run_1',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 1,
					steps: [makeStep('log-total', { status: 'running', durationMs: null })]
				},
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: {
					count: 2,
					instanceId: 'run_1',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 2,
					steps: [
						makeStep('log-total', { status: 'completed', durationMs: 14, outputs: { ok: true } }),
						makeStep('mark-processed', { number: 2, status: 'completed', durationMs: 9 })
					]
				},
				cursor: '3'
			});

		const controller = new RunOverlayController();
		controller.setRunId('run_1');

		await vi.waitFor(() => {
			expect(controller.stepsById?.['log-total']?.status).toBe('running');
		});

		// Live SSE run.step updates in-place
		activeLiveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.step',
			at: '2026-11-28T00:00:01Z',
			topics: ['run:run_1'],
			data: {
				runId: 'run_1',
				step: makeStep('log-total', { status: 'completed', durationMs: 12 })
			}
		});
		expect(controller.stepsById?.['log-total']?.status).toBe('completed');
		expect(controller.stepsById?.['log-total']?.durationMs).toBe(12);

		// Live SSE run.changed with status transition triggers refetch
		activeLiveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.changed',
			at: '2026-11-28T00:00:02Z',
			topics: ['run:run_1'],
			data: {
				run: {
					id: 'run_1',
					workflowId: 'wf_1',
					workflowName: 'Smoke',
					spaceId: 'sp_1',
					spacePath: 'Ops',
					startedBy: 'Manual',
					startedAt: '2026-11-28T00:00:00Z',
					durationMs: 25,
					status: 'completed',
					statusText: 'Finished',
					decisionId: null,
					runLabel: null
				}
			}
		});

		await vi.waitFor(() => {
			expect(controller.stepsById?.['mark-processed']?.status).toBe('completed');
		});
		expect(runSpy).toHaveBeenCalledTimes(2);
		expect(stepsSpy).toHaveBeenCalledTimes(2);
		expect(controller.runDetail?.state).toEqual({ done: true });

		// 404 degrades gracefully
		vi.spyOn(core, 'run').mockRejectedValueOnce(
			new ApiRequestError(404, 'not_found', 'Run not found')
		);
		controller.setRunId('run_missing_999');

		await vi.waitFor(() => {
			expect(controller.notFound).toBe(true);
		});
		expect(controller.stepsById).toBeNull();
		expect(controller.runDetail).toBeNull();

		controller.destroy();
	});

	it('polls boundedly when SSE is unavailable/stopped for non-terminal runs and stops on terminal or destroy', async () => {
		activeLiveClient = createLiveClient({
			fetch: () => Promise.resolve(new Response('Not Found', { status: 404 }))
		});
		installLiveClient(activeLiveClient);
		// SSE not started / unavailable (headless or 404) -> manager.isConnected is false
		expect(activeLiveClient.manager.isConnected).toBe(false);

		const runSpy = vi
			.spyOn(core, 'run')
			.mockResolvedValueOnce({
				data: makeRunDetail({ id: 'run_poll', status: 'queued' as RunDetail['status'] }),
				cursor: ''
			})
			.mockResolvedValueOnce({
				data: makeRunDetail({ id: 'run_poll', status: 'running' }),
				cursor: ''
			})
			.mockResolvedValueOnce({
				data: makeRunDetail({ id: 'run_poll', status: 'completed', statusText: 'Finished' }),
				cursor: ''
			});

		const stepsSpy = vi
			.spyOn(core, 'steps')
			.mockResolvedValueOnce({
				data: {
					count: 0,
					instanceId: 'run_poll',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 0,
					steps: []
				},
				cursor: ''
			})
			.mockResolvedValueOnce({
				data: {
					count: 0,
					instanceId: 'run_poll',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 0,
					steps: []
				},
				cursor: ''
			})
			.mockResolvedValueOnce({
				data: {
					count: 1,
					instanceId: 'run_poll',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 1,
					steps: [makeStep('mark-processed', { status: 'completed', durationMs: 7 })]
				},
				cursor: ''
			});

		const controller = new RunOverlayController({ pollIntervalMs: 15, maxPollAttempts: 10 });
		controller.setRunId('run_poll');

		await vi.waitFor(() => {
			expect(controller.runDetail?.status).toBe('completed');
			expect(controller.stepsById?.['mark-processed']?.status).toBe('completed');
		});
		expect(controller.loading).toBe(false);
		expect(runSpy).toHaveBeenCalledTimes(3);
		expect(stepsSpy).toHaveBeenCalledTimes(3);

		// Wait past another poll interval to confirm polling stopped once terminal
		await new Promise((r) => setTimeout(r, 45));
		expect(runSpy).toHaveBeenCalledTimes(3);
		controller.destroy();
	});

	it('respects maxPollAttempts bound and cleans up pending poll timer on destroy/clear', async () => {
		const runSpy = vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_bounded', status: 'running' }),
			cursor: ''
		});
		const stepsSpy = vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 0,
				instanceId: 'run_bounded',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: ''
		});

		const boundedController = new RunOverlayController({ pollIntervalMs: 15, maxPollAttempts: 2 });
		boundedController.setRunId('run_bounded');

		// 1 initial load + 2 fallback polls = 3 total calls
		await vi.waitFor(() => {
			expect(runSpy).toHaveBeenCalledTimes(3);
		});
		await new Promise((r) => setTimeout(r, 45));
		expect(runSpy).toHaveBeenCalledTimes(3);
		expect(stepsSpy).toHaveBeenCalledTimes(3);
		boundedController.destroy();

		// Verify destroy() / clear() cancels pending poll timer immediately
		runSpy.mockClear();
		const cancelController = new RunOverlayController({ pollIntervalMs: 60, maxPollAttempts: 5 });
		cancelController.setRunId('run_cancel');
		await vi.waitFor(() => {
			expect(runSpy).toHaveBeenCalledTimes(1);
		});
		cancelController.destroy();
		await new Promise((r) => setTimeout(r, 90));
		expect(runSpy).toHaveBeenCalledTimes(1);
	});

	it('does not let a stale pollOnce finally clobber pollInFlight across setRunId switches', async () => {
		activeLiveClient = createLiveClient({
			fetch: () => new Promise(() => {})
		});
		installLiveClient(activeLiveClient);
		activeLiveClient.start();

		let runACalls = 0;
		let runBCalls = 0;
		let runBInFlight = 0;
		let maxRunBInFlight = 0;
		let resolveRunAPoll!: (v: { data: RunDetail; cursor: string }) => void;
		let resolveRunBPoll!: (v: { data: RunDetail; cursor: string }) => void;

		vi.spyOn(core, 'run').mockImplementation((id: string) => {
			if (id === 'run_A') {
				runACalls += 1;
				if (runACalls === 1) {
					return Promise.resolve({
						data: makeRunDetail({ id: 'run_A', status: 'running' }),
						cursor: ''
					});
				}
				return new Promise((resolve) => {
					resolveRunAPoll = resolve;
				});
			}
			runBCalls += 1;
			if (runBCalls === 1) {
				return Promise.resolve({
					data: makeRunDetail({ id: 'run_B', status: 'running' }),
					cursor: ''
				});
			}
			runBInFlight += 1;
			maxRunBInFlight = Math.max(maxRunBInFlight, runBInFlight);
			return new Promise((resolve) => {
				resolveRunBPoll = (val) => {
					runBInFlight -= 1;
					resolve(val);
				};
			});
		});

		vi.spyOn(core, 'steps').mockImplementation((_wfId: string, id: string) =>
			Promise.resolve({
				data: {
					count: 0,
					instanceId: id,
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 0,
					steps: []
				},
				cursor: ''
			})
		);

		const controller = new RunOverlayController({ pollIntervalMs: 10, maxPollAttempts: 10 });
		controller.setRunId('run_A');
		await vi.waitFor(() => {
			expect(resolveRunAPoll).toBeDefined();
		});

		controller.setRunId('run_B');
		await vi.waitFor(() => {
			expect(resolveRunBPoll).toBeDefined();
		});
		expect(maxRunBInFlight).toBe(1);

		// Settle the stale run_A poll while run_B poll is still in flight
		resolveRunAPoll({
			data: makeRunDetail({ id: 'run_A', status: 'running' }),
			cursor: ''
		});
		await Promise.resolve();
		await Promise.resolve();

		// Trigger onState('reconnecting') -> maybeScheduleFallbackPoll('run_B')
		activeLiveClient.connection.drop();
		await new Promise((r) => setTimeout(r, 30));

		expect(maxRunBInFlight).toBe(1);
		expect(runBCalls).toBe(2);

		resolveRunBPoll({
			data: makeRunDetail({ id: 'run_B', status: 'completed', statusText: 'Finished' }),
			cursor: ''
		});
		await vi.waitFor(() => {
			expect(controller.runDetail?.status).toBe('completed');
		});
		controller.destroy();
	});

	it('discards stale in-flight pollOnce after SSE onResync delivers newer state even if SSE drops again', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_race'], cursor: '2' },
			cursor: '2'
		});
		activeLiveClient = createLiveClient({
			fetch: () => new Promise(() => {})
		});
		installLiveClient(activeLiveClient);

		let runCalls = 0;
		vi.spyOn(core, 'run').mockImplementation(() => {
			runCalls += 1;
			if (runCalls <= 2) {
				// 1: initial load, 2: fallback pollOnce (stale)
				return Promise.resolve({
					data: makeRunDetail({ id: 'run_race', status: 'running' }),
					cursor: '1'
				});
			}
			// 3: SSE onResync refresh
			return Promise.resolve({
				data: makeRunDetail({ id: 'run_race', status: 'completed', statusText: 'Finished' }),
				cursor: '2'
			});
		});

		let stepsCalls = 0;
		let resolveStalePollSteps!: (v: Awaited<ReturnType<typeof core.steps>>) => void;
		vi.spyOn(core, 'steps').mockImplementation(() => {
			stepsCalls += 1;
			if (stepsCalls === 1) {
				return Promise.resolve({
					data: {
						count: 0,
						instanceId: 'run_race',
						workflowId: 'wf_1',
						limit: 100,
						offset: 0,
						totalCount: 0,
						steps: []
					},
					cursor: '1'
				});
			}
			if (stepsCalls === 2) {
				return new Promise((resolve) => {
					resolveStalePollSteps = resolve;
				});
			}
			return Promise.resolve({
				data: {
					count: 1,
					instanceId: 'run_race',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 1,
					steps: [makeStep('mark-processed', { status: 'completed', durationMs: 8 })]
				},
				cursor: '2'
			});
		});

		const controller = new RunOverlayController({ pollIntervalMs: 10, maxPollAttempts: 10 });
		controller.setRunId('run_race');
		await vi.waitFor(() => {
			expect(resolveStalePollSteps).toBeDefined();
		});

		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '2',
			resumed: false,
			topics: []
		});
		await vi.waitFor(() => {
			expect(controller.runDetail?.status).toBe('completed');
			expect(controller.stepsById?.['mark-processed']?.status).toBe('completed');
		});

		// Drop SSE back to disconnected so only snapshotGen guards against stale poll commit
		activeLiveClient.manager.handleDisconnect();
		expect(activeLiveClient.manager.isConnected).toBe(false);

		resolveStalePollSteps({
			data: {
				count: 0,
				instanceId: 'run_race',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		});
		await Promise.resolve();
		await Promise.resolve();

		expect(controller.runDetail?.status).toBe('completed');
		expect(controller.stepsById?.['mark-processed']?.status).toBe('completed');

		await new Promise((r) => setTimeout(r, 25));

		expect(controller.runDetail?.status).toBe('completed');
		expect(controller.stepsById?.['mark-processed']?.status).toBe('completed');
		expect(runCalls).toBe(3);
		expect(stepsCalls).toBe(3);
		controller.destroy();
	});

	it('discards stale in-flight pollOnce if SSE becomes connected before onResync completes', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_live_race'], cursor: '2' },
			cursor: '2'
		});
		activeLiveClient = createLiveClient({
			fetch: () => new Promise(() => {})
		});
		installLiveClient(activeLiveClient);

		let runCalls = 0;
		let resolveResyncRun!: (v: { data: RunDetail; cursor: string }) => void;
		vi.spyOn(core, 'run').mockImplementation(() => {
			runCalls += 1;
			if (runCalls <= 2) {
				return Promise.resolve({
					data: makeRunDetail({ id: 'run_live_race', status: 'running' }),
					cursor: '1'
				});
			}
			return new Promise((resolve) => {
				resolveResyncRun = resolve;
			});
		});

		let stepsCalls = 0;
		let resolveStalePollSteps!: (v: Awaited<ReturnType<typeof core.steps>>) => void;
		vi.spyOn(core, 'steps').mockImplementation(() => {
			stepsCalls += 1;
			if (stepsCalls === 1) {
				return Promise.resolve({
					data: {
						count: 1,
						instanceId: 'run_live_race',
						workflowId: 'wf_1',
						limit: 100,
						offset: 0,
						totalCount: 1,
						steps: [makeStep('s1', { status: 'running' })]
					},
					cursor: '1'
				});
			}
			if (stepsCalls === 2) {
				return new Promise((resolve) => {
					resolveStalePollSteps = resolve;
				});
			}
			return Promise.resolve({
				data: {
					count: 1,
					instanceId: 'run_live_race',
					workflowId: 'wf_1',
					limit: 100,
					offset: 0,
					totalCount: 1,
					steps: [makeStep('s1', { status: 'completed', durationMs: 12 })]
				},
				cursor: '2'
			});
		});

		const controller = new RunOverlayController({ pollIntervalMs: 10, maxPollAttempts: 10 });
		controller.setRunId('run_live_race');
		await vi.waitFor(() => {
			expect(resolveStalePollSteps).toBeDefined();
		});

		// SSE connects; onResync starts refresh() and suspends on resolveResyncRun
		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '2',
			resumed: false,
			topics: []
		});
		await vi.waitFor(() => {
			expect(resolveResyncRun).toBeDefined();
		});
		expect(activeLiveClient.manager.isConnected).toBe(true);

		// Stale poll resolves while SSE is live and before onResync calls onData:
		// must NOT wipe existing s1 step via empty stale snapshot
		resolveStalePollSteps({
			data: {
				count: 0,
				instanceId: 'run_live_race',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		});
		await Promise.resolve();
		await Promise.resolve();

		expect(controller.stepsById?.['s1']?.status).toBe('running');

		resolveResyncRun({
			data: makeRunDetail({ id: 'run_live_race', status: 'completed', statusText: 'Finished' }),
			cursor: '2'
		});
		await vi.waitFor(() => {
			expect(controller.runDetail?.status).toBe('completed');
			expect(controller.stepsById?.['s1']?.status).toBe('completed');
		});
		controller.destroy();
	});

	it('regression (Finding 4): maps a split step and the steps nested in it onto canvas nodes, and parses no id', async () => {
		const trySplitSource = `(ns p.p1
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (let [a (try
            (fn [] (http/http-request {:url "https://a"}))
            (fn [err] ^{:id "catch-log"} (wf/log :warning "c") {:fb true}))
        b (map-indexed (fn [idx item] ^{:id "in-split"} (wf/log :info (str item))) (:items data))]
    {:a a :b b}))`;

		const proj = await projectLispFlowGraph(trySplitSource, null, {
			includePureBindings: true,
			includeHelpers: true
		});
		expect(proj.success).toBe(true);
		if (!proj.success) return;

		const splitFlowNode = proj.flowGraph.nodes.find((n) => n.id === 'b');
		expect(splitFlowNode?.runtimeStepId).toBe('b');
		const inSplitNode = proj.flowGraph.nodes.find((n) => n.id === 'in-split');
		expect(inSplitNode?.runtimeStepId).toBe('in-split');

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_try_cont', status: 'completed', statusText: 'Finished' }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 4,
				instanceId: 'run_try_cont',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 4,
				steps: [
					makeStep('a', { number: 1, status: 'failed' }),
					makeStep('catch-log', { number: 2, status: 'completed', durationMs: 3 }),
					makeStep('b', {
						number: 3,
						stepType: 'Split',
						kindLabel: 'Split',
						status: 'completed',
						durationMs: 18
					}),
					makeStep('in-split', {
						number: 4,
						stepType: 'Log',
						kindLabel: 'Log',
						status: 'completed',
						durationMs: 5
					})
				]
			},
			cursor: '1'
		});

		const controller = new RunOverlayController();
		controller.setRunId('run_try_cont');

		await vi.waitFor(() => {
			expect(controller.stepsById?.['b']?.status).toBe('completed');
			expect(controller.stepsById?.['in-split']?.status).toBe('completed');
		});

		// Render StudioCanvas with controller.stepsById and confirm both b and in-split render badges
		const canvasScreen = await render(StudioCanvas, {
			flowGraph: proj.flowGraph,
			runSteps: controller.stepsById,
			height: 640
		});

		const splitEl = canvasScreen.container.querySelector('[data-node-id="b"]') as HTMLElement;
		expect(splitEl).not.toBeNull();
		expect(splitEl.getAttribute('data-run-status')).toBe('completed');
		const splitBadge = splitEl.querySelector('[data-testid="studio-node-run-badge"]');
		expect(splitBadge?.getAttribute('data-status')).toBe('completed');

		const inSplitEl = canvasScreen.container.querySelector(
			'[data-node-id="in-split"]'
		) as HTMLElement;
		expect(inSplitEl).not.toBeNull();
		expect(inSplitEl.getAttribute('data-run-status')).toBe('completed');
		const inSplitBadge = inSplitEl.querySelector('[data-testid="studio-node-run-badge"]');
		expect(inSplitBadge?.getAttribute('data-status')).toBe('completed');

		await canvasScreen.unmount();
		controller.destroy();

		// A step's id is its own: one shaped like another's with a suffix stands for nothing else.
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_primary_wins', status: 'completed' }),
			cursor: '2'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 2,
				instanceId: 'run_primary_wins',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 2,
				steps: [
					makeStep('b', { number: 1, status: 'failed', durationMs: 4 }),
					makeStep('c-2', { number: 2, status: 'completed', durationMs: 2 })
				]
			},
			cursor: '2'
		});

		const primaryController = new RunOverlayController();
		primaryController.setRunId('run_primary_wins');
		await vi.waitFor(() => {
			expect(primaryController.stepsById?.['b']?.status).toBe('failed');
			expect(primaryController.stepsById?.['c-2']?.status).toBe('completed');
			expect(primaryController.stepsById?.['c']).toBeUndefined();
		});
		primaryController.destroy();
	});

	it('a run just started reads at once with no steps, and its first step arrives live (SYN-978)', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_fresh_sse'], cursor: '1' },
			cursor: '1'
		});
		activeLiveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(activeLiveClient);
		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '1',
			resumed: false,
			topics: []
		});

		// runtara answers a run its executor has not taken yet with its status and no steps.
		const runSpy = vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_fresh_sse', status: 'running' }),
			cursor: '2'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 0,
				instanceId: 'run_fresh_sse',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '2'
		});

		const controller = new RunOverlayController();
		controller.setRunId('run_fresh_sse');

		await vi.waitFor(() => {
			expect(controller.runDetail?.status).toBe('running');
		});
		expect(runSpy).toHaveBeenCalledTimes(1);
		expect(controller.stepsById).toEqual({});
		expect(controller.notFound).toBe(false);
		expect(controller.loading).toBe(false);

		activeLiveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.step',
			at: '2026-11-28T00:00:01Z',
			topics: ['run:run_fresh_sse'],
			data: {
				runId: 'run_fresh_sse',
				step: makeStep('log-total', { status: 'running', durationMs: null })
			}
		});
		expect(controller.stepsById?.['log-total']?.status).toBe('running');

		// The next event updates the step in place.
		activeLiveClient.manager.handleEvent({
			cursor: '4',
			type: 'run.step',
			at: '2026-11-28T00:00:02Z',
			topics: ['run:run_fresh_sse'],
			data: {
				runId: 'run_fresh_sse',
				step: makeStep('log-total', { status: 'completed', durationMs: 19 })
			}
		});
		expect(controller.stepsById?.['log-total']?.status).toBe('completed');
		controller.destroy();
	});

	it('streams run.output SSE chunks into streamByTurn and renders iteration count on RunBadge', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_stream'], cursor: '1' },
			cursor: '1'
		});
		activeLiveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(activeLiveClient);
		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '1',
			resumed: false,
			topics: []
		});

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_stream', status: 'running' }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_stream',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 1,
				steps: [
					makeStep('turns', {
						stepType: 'While',
						kindLabel: 'While',
						iterationStats: { completed: 5, total: 6, failed: 0 }
					})
				]
			},
			cursor: '1'
		});

		const controller = new RunOverlayController();
		controller.setRunId('run_stream');
		await vi.waitFor(() => {
			expect(controller.stepsById?.['turns']?.iterationStats?.total).toBe(6);
		});

		activeLiveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.output',
			at: '2026-11-28T00:00:01Z',
			topics: ['run:run_stream'],
			data: { runId: 'run_stream', output: { turn: 0, text: 'Drafting ', done: false } }
		});
		activeLiveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.output',
			at: '2026-11-28T00:00:02Z',
			topics: ['run:run_stream'],
			data: { runId: 'run_stream', output: { turn: 0, text: 'answer.', done: true } }
		});

		expect(controller.streamByTurn[0]).toEqual({
			turn: 0,
			text: 'Drafting answer.',
			done: true
		});

		const RunBadgeMod = await import('../canvas/RunBadge.svelte');
		const badgeScreen = await render(RunBadgeMod.default, {
			step: controller.stepsById!['turns']
		});
		await expect
			.element(badgeScreen.getByTestId('studio-node-run-iterations'))
			.toHaveTextContent('×6');
		await badgeScreen.unmount();

		controller.destroy();
	});

	it('deduplicates buffered run.output SSE chunks <= stepEvents cursor C3 without dropping (C1, C3] run.step events (P1-7)', async () => {
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: ['run:run_dedupe_overlay'], cursor: '1' },
			cursor: '1'
		});
		activeLiveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(activeLiveClient);
		activeLiveClient.manager.handleReady({
			clientId: 'c1',
			cursor: '1',
			resumed: false,
			topics: []
		});

		const aiStep = makeStep('agent-1', {
			stepType: 'Agent',
			kindLabel: 'Agent',
			effect: 'ai-tools/text-completion',
			status: 'running'
		});
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRunDetail({ id: 'run_dedupe_overlay', status: 'running' }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_dedupe_overlay',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 1,
				steps: [aiStep]
			},
			cursor: '1'
		});
		let resolveEvents!: (v: Awaited<ReturnType<typeof core.stepEvents>>) => void;
		vi.spyOn(core, 'stepEvents').mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveEvents = resolve;
				})
		);

		const controller = new RunOverlayController();
		controller.setRunId('run_dedupe_overlay');
		await vi.waitFor(() => expect(resolveEvents).toBeDefined());

		// Buffered events between C1='1' and C3='4'
		activeLiveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.output',
			at: '2026-11-28T00:00:02Z',
			topics: ['run:run_dedupe_overlay'],
			data: { runId: 'run_dedupe_overlay', output: { turn: 0, text: 'Drafting ', done: false } }
		});
		activeLiveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.step',
			at: '2026-11-28T00:00:03Z',
			topics: ['run:run_dedupe_overlay'],
			data: {
				runId: 'run_dedupe_overlay',
				step: { ...aiStep, durationMs: 42 }
			}
		});

		resolveEvents({
			data: {
				count: 1,
				instanceId: 'run_dedupe_overlay',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				events: [
					{
						id: 1,
						eventType: 'ai_output',
						subtype: 'ai.output',
						payload: { turn: 0, text: 'Drafting ' },
						createdAt: '2026-11-28T00:00:02Z'
					}
				]
			},
			cursor: '4'
		});

		await vi.waitFor(() => {
			expect(controller.runDetail?.id).toBe('run_dedupe_overlay');
		});

		// Backfilled once, not twice; run.step update in (C1, C3] was applied.
		expect(controller.streamByTurn[0]).toEqual({
			turn: 0,
			text: 'Drafting ',
			done: false
		});
		expect(controller.stepsById?.['agent-1']?.durationMs).toBe(42);

		// Chunk > C3 appends cleanly.
		activeLiveClient.manager.handleEvent({
			cursor: '5',
			type: 'run.output',
			at: '2026-11-28T00:00:05Z',
			topics: ['run:run_dedupe_overlay'],
			data: { runId: 'run_dedupe_overlay', output: { turn: 0, text: 'done.', done: true } }
		});
		expect(controller.streamByTurn[0]).toEqual({
			turn: 0,
			text: 'Drafting done.',
			done: true
		});

		controller.destroy();
	});
});
