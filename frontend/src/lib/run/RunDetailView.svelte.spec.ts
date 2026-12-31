import { userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type { Dimension, RunDetail, RunStep, Space } from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import RunDetailView from './RunDetailView.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

const DIMENSIONS: Dimension[] = [
	{
		id: 'dim_fn',
		key: 'function',
		name: 'Function',
		noun: 'function',
		noneLabel: 'No function',
		position: 0
	}
];

const SPACES: Space[] = [
	{
		id: 'sp_top',
		name: 'Acme',
		slug: 'acme',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function makeRun(over: Partial<RunDetail> = {}): RunDetail {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Order Sync',
		spaceId: 'sp_top',
		spacePath: '',
		startedBy: 'Every hour',
		startedByAt: 'Every hour · 10:00',
		startedAt: '2026-11-27T10:00:00Z',
		durationMs: null,
		status: 'running',
		statusText: 'Running step 1',
		decisionId: null,
		runLabel: null,
		version: 1,
		failedStep: null,
		retriedAt: null,
		retriedFromStep: null,
		parentInstanceId: null,
		executionPhase: 'running',
		suspensionReason: null,
		terminationType: null,
		queueDurationSeconds: 0.2,
		processingOverheadSeconds: 0.1,
		maxMemoryMb: 32,
		guestOutput: null,
		state: null,
		stateUpdatedAt: null,
		...over
	};
}

const STEPS: RunStep[] = [
	{
		stepId: 's1',
		number: 1,
		stepName: 'Fetch orders',
		stepType: 'http',
		kindLabel: 'HTTP',
		status: 'running',
		startedAt: '2026-11-27T10:00:00Z',
		durationMs: null,
		inputs: { page: 1 },
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		named: true
	}
];

describe('RunDetailView (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockGoto.mockResolvedValue(undefined);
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
		app.preferences = null;
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 50,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('shows a just-started run with no steps yet, and says at once when a run does not exist (SYN-978)', async () => {
		// runtara answers a run its executor has not taken yet with its status and no steps.
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'running' }),
			cursor: '1'
		});
		const steps = vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 0,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		});
		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(screen.getByTestId('run-detail')).toBeVisible();
		expect(steps).toHaveBeenCalledTimes(1);
		expect(screen.container.textContent).not.toMatch(/does not exist/i);
		await screen.unmount();

		vi.spyOn(core, 'run').mockRejectedValue(
			new ApiRequestError(404, 'not_found', "Instance 'run_2' not found")
		);
		const missing = await render(RunDetailView, { runId: 'run_2' });
		await expect.element(missing.getByText('This run does not exist.')).toBeVisible();
		await missing.unmount();
	});

	it('resets confirmation Dialog on Escape so it can reopen, shows mid-step pause notice while running (hidden when paused), and gives Copy feedback', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({ data: makeRun(), cursor: '1' });
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: STEPS
			},
			cursor: '1'
		});
		vi.spyOn(core, 'pause').mockResolvedValue({ data: { outcome: 'requested' }, cursor: '2' });

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(screen.getByTestId('pause')).toBeVisible();

		// Open Pause dialog, press Escape, reopen Pause dialog
		await screen.getByTestId('pause').click();
		const dialog = screen.container.querySelector('dialog')!;
		expect(dialog.open).toBe(true);
		await userEvent.keyboard('{Escape}');
		await expect.poll(() => dialog.open).toBe(false);

		await screen.getByTestId('pause').click();
		await expect.poll(() => dialog.open).toBe(true);
		await screen.getByTestId('confirm').click();

		// Still running -> pause-requested notice is visible
		await expect
			.element(screen.getByTestId('pause-requested'))
			.toHaveTextContent('It pauses before its next step.');

		// Once transitioned to paused, mid-step pause notice hides
		vi.spyOn(core, 'run').mockResolvedValue({ data: makeRun({ status: 'paused' }), cursor: '3' });
		liveClient.manager.handleEvent({
			cursor: '4',
			type: 'run.changed',
			at: '2026-11-27T10:01:00Z',
			topics: ['run:run_1'],
			data: {
				run: makeRun({ status: 'paused', statusText: 'Paused' })
			}
		});
		await expect.element(screen.getByTestId('pause-requested')).not.toBeInTheDocument();

		// Copy button shows "Copied"
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText: vi.fn().mockResolvedValue(undefined) }
		});
		const copyBtn = screen.getByTestId('copy-run-id');
		await copyBtn.click();
		await expect.element(copyBtn).toHaveTextContent('Copied');
		await screen.unmount();
	});

	it('gates Answer it behind mayRun (workflow:execute)', async () => {
		session.me = {
			org_id: 'org_acme',
			user_id: 'u2',
			email: 'viewer@acme.example',
			name: 'Viewer',
			role: 'viewer',
			scope: 'all',
			permissions: { 'workflow:read': 'allow', 'invocation_history:read': 'allow' }
		};
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'suspended', decisionId: 'dec_1' }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: STEPS
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(screen.getByTestId('run-detail')).toBeVisible();
		await expect.element(screen.getByTestId('answer')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('shows what a finished run returned, as fields, with the version it ran', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				status: 'completed',
				outputs: { sku: 'SKU-1', reorderedQty: 5 },
				usedVersion: 3,
				// The server leaves empty fields out entirely.
				state: undefined,
				stateUpdatedAt: undefined,
				parentInstanceId: undefined
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 0,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_1' });
		const result = screen.getByTestId('run-result');
		await expect.element(result).toBeVisible();
		await expect.poll(() => result.element().textContent ?? '').toMatch(/version\s*3/);
		await expect.poll(() => result.element().textContent ?? '').toContain('SKU-1');
		await expect
			.poll(() => screen.getByTestId('run-state').element().textContent ?? '')
			.toContain('published no state');
		await screen.unmount();
	});

	it("puts a workflow's own error in words: the pill, Why it stopped and the step", async () => {
		const env =
			'{"category":"permanent","code":"TOO_MANY_UNMATCHED","context":{},"message":"3 payments could not be matched","severity":"error","stepId":"error-2","stepName":"Unnamed"}';
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				status: 'failed',
				statusText: `Failed at step 2: ${env}`,
				error: env,
				failedStep: 2
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [
					{
						...STEPS[0],
						stepId: 'error-2',
						number: 2,
						stepName: 'error-2',
						named: false,
						stepType: 'Error',
						kindLabel: 'Error',
						status: 'failed',
						error: 'Output reported _error=true',
						attempts: [
							{
								at: '2026-11-27T10:00:00Z',
								outcome: 'failed',
								text: 'Output reported _error=true',
								durationMs: 9,
								waitedMsBefore: null,
								manual: false
							}
						]
					}
				]
			},
			cursor: '1'
		});
		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect
			.poll(() => screen.getByTestId('stop-reason').element().textContent ?? '')
			.toContain('3 payments could not be matched (TOO_MANY_UNMATCHED)');
		await expect
			.element(screen.getByTestId('run-status'))
			.toMatchTextContent(/^\s*Failed at step 2\s*$/);
		await expect
			.element(screen.getByTestId('step-error'))
			.toMatchTextContent(/3 payments could not be matched \(TOO_MANY_UNMATCHED\)/);
		// The step was never named (`named: false`): it is called by its kind, not its id.
		await expect
			.element(screen.getByTestId('step-detail').getByRole('heading', { level: 2 }))
			.toHaveTextContent('Error');
		expect(document.body.textContent).not.toContain('"category"');
		expect(document.body.textContent).not.toContain('_error=true');
		// A permanent error fails the same way again: no Retry.
		await expect.element(screen.getByTestId('retry')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('a step cut short by Stop reads Stopped, with no error box', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'cancelled', statusText: 'Stopped', maxMemoryMb: Number.NaN }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'failed', error: null }]
			},
			cursor: '1'
		});
		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(screen.getByTestId('step')).toHaveAttribute('data-status', 'stopped');
		await expect.element(screen.getByTestId('step-error')).not.toBeInTheDocument();
		expect(document.body.textContent).not.toContain('NaN');
	});

	it('says why a run stopped when no step did (outlived its :max-lifetime)', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				status: 'failed',
				terminationType: 'system_error',
				error: "the run outlived its workflow's :max-lifetime and was stopped"
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 0,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect
			.poll(() => screen.getByTestId('stop-reason').element().textContent ?? '')
			.toContain('It ran longer than its workflow lets a run live');
		expect(document.body.textContent).not.toContain(':max-lifetime');
		await screen.unmount();
	});

	it('resumes a paused run, refreshes to running, and shows error alert on resume failure', async () => {
		const runSpy = vi
			.spyOn(core, 'run')
			.mockResolvedValueOnce({
				data: makeRun({ status: 'paused', suspensionReason: 'paused', statusText: 'Paused' }),
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: makeRun({ status: 'running', statusText: 'Running step 2' }),
				cursor: '2'
			});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: STEPS
			},
			cursor: '1'
		});
		const resumeSpy = vi
			.spyOn(core, 'resume')
			.mockRejectedValueOnce(new ApiRequestError(409, 'BAD_STATE', 'Cannot resume right now.'))
			.mockResolvedValueOnce({ data: undefined, cursor: '2' });

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(screen.getByTestId('wait-reason')).toHaveTextContent('Paused by a person');
		const resumeBtn = screen.getByTestId('resume');
		await expect.element(resumeBtn).toBeVisible();

		await resumeBtn.click();
		await expect.element(screen.getByRole('alert')).toHaveTextContent('Cannot resume right now.');

		await resumeBtn.click();
		expect(resumeSpy).toHaveBeenCalledWith('run_1');
		await expect.poll(() => runSpy.mock.calls.length).toBe(2);
		await expect
			.element(screen.getByTestId('run-detail'))
			.toHaveAttribute('data-status', 'running');
		await expect.element(screen.getByTestId('resume')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('pause')).toBeVisible();
		await screen.unmount();
	});

	it('handles Stop dialog Escape cancellation and confirm -> stopped by a person', async () => {
		const runSpy = vi
			.spyOn(core, 'run')
			.mockResolvedValueOnce({ data: makeRun({ status: 'running' }), cursor: '1' })
			.mockResolvedValueOnce({
				data: makeRun({
					status: 'cancelled',
					terminationType: 'user_initiated',
					statusText: 'Stopped'
				}),
				cursor: '2'
			});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: STEPS
			},
			cursor: '1'
		});
		const stopSpy = vi.spyOn(core, 'stop').mockResolvedValue({ data: undefined, cursor: '2' });

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await screen.getByTestId('stop').click();
		const dialog = screen.container.querySelector('dialog')!;
		expect(dialog.open).toBe(true);
		await userEvent.keyboard('{Escape}');
		await expect.poll(() => dialog.open).toBe(false);
		expect(stopSpy).not.toHaveBeenCalled();

		await screen.getByTestId('stop').click();
		await expect.poll(() => dialog.open).toBe(true);
		await screen.getByTestId('confirm').click();
		expect(stopSpy).toHaveBeenCalledWith('run_1');
		await expect.poll(() => runSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('end-reason')).toHaveTextContent('Stopped by a person');
		await expect.element(screen.getByTestId('stop')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('run-again')).toBeVisible();
		await screen.unmount();
	});

	it('retries from failedStep, replays via Run again dialog, and inspects step I/O & error', async () => {
		const failedSteps: RunStep[] = [
			{
				stepId: 's1',
				number: 1,
				stepName: 'Charge card',
				stepType: 'http',
				kindLabel: 'HTTP',
				named: true,
				status: 'completed',
				startedAt: '2026-11-27T10:00:00Z',
				durationMs: 120,
				inputs: { amount: 42 },
				outputs: { chargeId: 'ch_1' },
				error: null,
				connection: { id: 'cn_1', title: 'Stripe' },
				attempts: []
			},
			{
				stepId: 's2',
				number: 2,
				stepName: 'Create invoice',
				stepType: 'http',
				kindLabel: 'HTTP',
				named: true,
				status: 'failed',
				startedAt: '2026-11-27T10:00:01Z',
				durationMs: 80,
				inputs: { customerId: 'cus_9' },
				outputs: null,
				error: '402 Payment Required',
				connection: null,
				attempts: [
					{
						at: '2026-11-27T10:00:01Z',
						outcome: 'failed',
						durationMs: 40,
						waitedMsBefore: null,
						manual: false,
						text: 'Timeout'
					},
					{
						at: '2026-11-27T10:00:02Z',
						outcome: 'failed',
						durationMs: 40,
						waitedMsBefore: 1000,
						manual: false,
						text: '402 Payment Required'
					}
				]
			}
		];
		const runSpy = vi
			.spyOn(core, 'run')
			.mockResolvedValueOnce({
				data: makeRun({ status: 'failed', failedStep: 2, statusText: 'Failed at step 2' }),
				cursor: '1'
			})
			.mockResolvedValueOnce({
				data: makeRun({ status: 'completed', failedStep: null, statusText: 'Finished' }),
				cursor: '2'
			});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 2,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 2,
				steps: failedSteps
			},
			cursor: '1'
		});
		const retrySpy = vi
			.spyOn(core, 'retry')
			.mockRejectedValueOnce(new Error('Retry failed'))
			.mockResolvedValueOnce({ data: makeRun({ status: 'running' }), cursor: '2' });
		const replaySpy = vi
			.spyOn(core, 'replay')
			.mockRejectedValueOnce(new ApiRequestError(500, 'ERR', 'Replay unavailable.'))
			.mockResolvedValueOnce({
				data: { instanceId: 'run_replay_2', status: 'running' },
				cursor: '3'
			});

		const screen = await render(RunDetailView, { runId: 'run_1' });

		// Step 2 (failed) is selected by default
		const stepBtns = screen.getByTestId('step');
		await expect.element(stepBtns.nth(1)).toHaveAttribute('aria-current', 'step');
		const detail = screen.getByTestId('step-detail');
		await expect.element(detail).toMatchTextContent(/Create invoice/);
		await expect.element(screen.getByRole('region', { name: 'Input' })).toMatchTextContent(/cus_9/);
		await expect
			.element(screen.getByTestId('step-error'))
			.toMatchTextContent(/402 Payment Required/);
		await expect.element(screen.getByTestId('attempts')).toBeVisible();
		await expect.element(screen.getByRole('region', { name: 'Output' })).not.toBeInTheDocument();

		// Switch to step 1 -> Input, Output, sealed connection copy
		await stepBtns.nth(0).click();
		await expect.element(stepBtns.nth(0)).toHaveAttribute('aria-current', 'step');
		await expect.element(detail).toMatchTextContent(/Charge card/);
		await expect.element(screen.getByRole('region', { name: 'Output' })).toMatchTextContent(/ch_1/);
		await expect.element(screen.getByTestId('step-error')).not.toBeInTheDocument();
		await expect
			.element(detail)
			.toMatchTextContent(/Called through Stripe · the key stayed sealed/);

		// Retry from step 2 (error then success), behind a confirmation like Pause and Stop
		const retryBtn = screen.getByTestId('retry');
		await expect.element(retryBtn).toHaveTextContent('Retry from step 2');
		await retryBtn.click();
		expect(retrySpy).not.toHaveBeenCalled();
		await screen.getByTestId('confirm').click();
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('The run could not be retried.');

		await retryBtn.click();
		await screen.getByTestId('confirm').click();
		expect(retrySpy).toHaveBeenCalledWith('run_1', 2);
		await expect.poll(() => runSpy.mock.calls.length).toBe(2);

		// Run again (error then success -> mockGoto)
		await screen.getByTestId('run-again').click();
		await screen.getByTestId('confirm').click();
		await expect.element(screen.getByRole('alert')).toHaveTextContent('Replay unavailable.');

		await screen.getByTestId('run-again').click();
		await screen.getByTestId('confirm').click();
		expect(replaySpy).toHaveBeenCalledWith('run_1');
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto).toHaveBeenCalledWith('/runs/run_replay_2');
		await screen.unmount();
	});

	describe('records (16)', () => {
		const noSteps = {
			data: {
				count: 0,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 0,
				steps: []
			},
			cursor: '1'
		};
		const HOLDER = makeRun({
			id: 'run_holder',
			startedBy: 'Shopify',
			startedAt: '2026-11-27T09:58:00Z',
			status: 'running',
			runLabel: 'order-4711'
		});

		it('explains a run waiting its turn, names the run it waits for and offers its actions', async () => {
			const waiting = makeRun({
				startedAt: '2026-11-27T10:00:00Z',
				runLabel: 'order-4711',
				executionPhase: 'waiting_for_label',
				waitingFor: { label: 'order-4711', holder: 'run_holder', ahead: 0 }
			});
			vi.spyOn(core, 'run').mockImplementation((id: string) =>
				Promise.resolve({
					data: id === 'run_holder' ? HOLDER : waiting,
					cursor: '1'
				})
			);
			vi.spyOn(core, 'steps').mockResolvedValue(noSteps);

			const screen = await render(RunDetailView, { runId: 'run_1' });
			await expect.element(screen.getByTestId('run-status')).toMatchTextContent('Waiting its turn');
			await expect
				.element(screen.getByTestId('run-explanation'))
				.toHaveTextContent(
					'Waiting its turn: order-4711 is being worked on by the run Shopify started on 27 Nov at 10:58. This run is next. It starts when they finish, with the data they leave. Waiting has no time limit.'
				);
			await expect
				.element(screen.getByTestId('waiting-for'))
				.toHaveTextContent('The run Shopify started on 27 Nov at 10:58, still running');
			await expect
				.element(screen.getByTestId('ahead-of-it'))
				.toHaveTextContent('No one. It is next.');
			await expect.element(screen.getByTestId('wait-reason')).toHaveTextContent('Waiting its turn');
			await expect
				.element(screen.getByTestId('see-holder'))
				.toHaveAttribute('href', '/runs/run_holder');
			await expect
				.element(screen.getByTestId('open-record'))
				.toHaveAttribute('href', '/workflows/wf_1/records/order-4711');
			await expect.element(screen.getByTestId('stop')).toBeVisible();
			await expect.element(screen.getByTestId('pause')).not.toBeInTheDocument();
			await expect
				.element(screen.getByTestId('run-label'))
				.toHaveAttribute('href', '/workflows/wf_1/records/order-4711');
			expect(screen.getByTestId('run-explanation').element().textContent).not.toContain(
				'run_holder'
			);
			await screen.unmount();
		});

		it('shows a start turned away as not a failure, with the run that had the label', async () => {
			const away = makeRun({
				status: 'failed',
				runLabel: 'order-4706',
				executionPhase: null,
				terminationType: 'label_refused',
				statusText:
					"The run never started: run label 'order-4706' is held by run run_holder, and this workflow does not start another run for a label while one holds it"
			});
			vi.spyOn(core, 'run').mockImplementation((id: string) =>
				Promise.resolve({
					data: id === 'run_holder' ? { ...HOLDER, startedAt: '2026-11-27T09:52:00Z' } : away,
					cursor: '1'
				})
			);
			vi.spyOn(core, 'steps').mockResolvedValue(noSteps);

			const screen = await render(RunDetailView, { runId: 'run_1' });
			const status = screen.getByTestId('run-status');
			await expect.element(status).toMatchTextContent('Turned away');
			expect(status.element().querySelector('[data-tone="failed"]')).toBeNull();
			await expect
				.element(screen.getByTestId('run-explanation'))
				.toHaveTextContent(
					'Turned away because order-4706 was already being worked on, by a run Shopify started on 27 Nov at 10:52. This workflow turns away a second run for the same label while one is in progress. Nothing ran and nothing changed. This is not a failure of the workflow.'
				);
			await expect
				.element(screen.getByTestId('end-reason'))
				.toHaveTextContent('Turned away: label in use');
			await expect
				.element(screen.getByTestId('see-holder'))
				.toHaveTextContent('See the run that was working on it');
			await expect.element(screen.getByTestId('start-again')).toBeVisible();
			await expect.element(screen.getByTestId('retry')).not.toBeInTheDocument();
			await expect.element(screen.getByTestId('run-again')).not.toBeInTheDocument();
			await screen.unmount();
		});

		it('offers no Start it again for Only once, and points at the run from that day', async () => {
			const away = makeRun({
				status: 'failed',
				runLabel: 'welcome-c-2291',
				terminationType: 'label_refused',
				statusText:
					"The run never started: a run with label 'welcome-c-2291' has completed, and this workflow completes each label once"
			});
			vi.spyOn(core, 'run').mockResolvedValue({ data: away, cursor: '1' });
			vi.spyOn(core, 'steps').mockResolvedValue(noSteps);
			const used = makeRun({
				id: 'run_used',
				status: 'completed',
				startedAt: '2026-11-12T09:00:00Z',
				runLabel: 'welcome-c-2291'
			});
			const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({
				data: {
					content: [used],
					number: 0,
					size: 1,
					totalElements: 1,
					totalPages: 1,
					first: true,
					last: true,
					numberOfElements: 1
				},
				cursor: '1'
			});

			const screen = await render(RunDetailView, { runId: 'run_1' });
			await expect
				.element(screen.getByTestId('see-holder'))
				.toHaveTextContent('See the run from 12 Nov');
			await expect
				.element(screen.getByTestId('see-holder'))
				.toHaveAttribute('href', '/runs/run_used');
			await expect
				.element(screen.getByTestId('end-reason'))
				.toHaveTextContent('Turned away: label already done');
			await expect.element(screen.getByTestId('start-again')).not.toBeInTheDocument();
			expect(runsSpy).toHaveBeenCalledWith(
				expect.objectContaining({
					workflowId: 'wf_1',
					runLabel: 'welcome-c-2291',
					show: 'completed'
				})
			);
			await screen.unmount();
		});
	});

	it('renders dedicated AI step view with model, tokens, prompt, structured output, and sealed connection', async () => {
		const aiSteps: RunStep[] = [
			{
				stepId: 'ai-1',
				number: 1,
				stepName: 'Extract PO lines',
				stepType: 'Agent',
				kindLabel: 'Ai Tools',
				effect: 'ai-tools/text-completion',
				status: 'completed',
				startedAt: '2026-11-27T10:00:00Z',
				durationMs: 420,
				inputs: {
					system_prompt: 'Extract line items as JSON.',
					prompt: 'PO #1042: 5x Cable',
					connectionId: 'cn_mistral'
				},
				outputs: {
					model: 'mistral-small-latest',
					usage: { promptTokens: 320, completionTokens: 80, totalTokens: 400 },
					structured_output: { po: '1042', qty: 5 },
					text: '{"po":"1042","qty":5}'
				},
				error: null,
				connection: { id: 'cn_mistral', title: 'Mistral AI' },
				attempts: [],
				named: true
			}
		];
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'completed', statusText: 'Finished', durationMs: 450 }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: aiSteps
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_1' });
		await expect
			.element(screen.getByTestId('ai-step-model'))
			.toHaveTextContent('mistral-small-latest');
		await expect
			.element(screen.getByTestId('ai-step-tokens'))
			.toHaveTextContent('400 tokens (320 in · 80 out)');
		await expect
			.element(screen.getByTestId('ai-step-system-prompt'))
			.toHaveTextContent('Extract line items as JSON.');
		await expect
			.element(screen.getByTestId('ai-step-prompt'))
			.toHaveTextContent('PO #1042: 5x Cable');
		await expect.element(screen.getByTestId('ai-step-output')).toMatchTextContent(/"po": "1042"/);
		await expect
			.element(screen.getByTestId('step-detail'))
			.toMatchTextContent(/Called through Mistral AI · the key stayed sealed/);
		await screen.unmount();
	});

	it('collapses untaken not_run steps on completed runs until toggled', async () => {
		const branchedSteps: RunStep[] = [
			{
				...STEPS[0],
				stepId: 's_skip_first',
				number: 1,
				stepName: 'Escalation path',
				status: 'not_run',
				startedAt: null,
				durationMs: null,
				inputs: null
			},
			{
				...STEPS[0],
				stepId: 's_ran',
				number: 2,
				stepName: 'Auto approve',
				status: 'completed',
				durationMs: 15,
				outputs: { approved: true }
			},
			{
				...STEPS[0],
				stepId: 's_skip_last',
				number: 3,
				stepName: 'Manual review',
				status: 'not_run',
				startedAt: null,
				durationMs: null,
				inputs: null
			}
		];
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'completed', statusText: 'Finished', durationMs: 20 }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 3,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 3,
				steps: branchedSteps
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_1' });
		// Only the step that ran is shown by default; it is also selected by default.
		await expect.poll(() => screen.getByTestId('step').elements().length).toBe(1);
		await expect.element(screen.getByTestId('step').first()).toMatchTextContent(/Auto approve/);
		const toggle = screen.getByTestId('toggle-not-run-steps');
		await expect.element(toggle).toHaveTextContent('Show 2 steps not taken');

		await toggle.click();
		await expect.poll(() => screen.getByTestId('step').elements().length).toBe(3);
		await expect.element(toggle).toHaveTextContent('Hide 2 steps not taken');
		await screen.unmount();
	});

	it('hides the permissions card on unrestricted runs and shows narrowed permissions with resolved space names', async () => {
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					...SPACES,
					{
						id: 'sp_support',
						name: 'Support',
						slug: 'support',
						parentId: 'sp_top',
						dimensionId: 'dim_fn',
						path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
						icon: null,
						createdAt: '2026-01-01T00:00:00Z'
					}
				],
				dimensions: DIMENSIONS
			},
			cursor: '1'
		});
		await reloadSpaces();

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ status: 'completed', statusText: 'Finished', durationMs: 25 }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_1',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'completed', durationMs: 25 }]
			},
			cursor: '1'
		});

		const unrestricted = await render(RunDetailView, { runId: 'run_1' });
		await expect.element(unrestricted.getByTestId('run-details')).toBeVisible();
		await expect.element(unrestricted.getByTestId('run-permissions')).not.toBeInTheDocument();
		await expect.element(unrestricted.getByTestId('run-permissions-badge')).not.toBeInTheDocument();
		await unrestricted.unmount();

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_narrow',
				status: 'completed',
				statusText: 'Finished',
				durationMs: 25,
				permissions: {
					start: { allow: { spaces: ['sp_support'], tags: ['ai-tool'] } },
					connections: 'declared',
					publicHttp: 'none',
					signal: 'lineage',
					control: 'none',
					reads: 'lineage'
				}
			}),
			cursor: '2'
		});

		const narrowed = await render(RunDetailView, { runId: 'run_narrow' });
		await expect
			.element(narrowed.getByTestId('run-permissions-badge'))
			.toHaveTextContent('Narrowed permissions');
		await expect.element(narrowed.getByTestId('run-permissions')).toBeVisible();
		await expect
			.element(narrowed.getByTestId('run-permission-start'))
			.toHaveTextContent('Only space Support, tag ai-tool');
		await expect
			.element(narrowed.getByTestId('run-permission-connections'))
			.toHaveTextContent('Only connections declared in this workflow');
		await expect
			.element(narrowed.getByTestId('run-permission-publicHttp'))
			.toHaveTextContent('Blocked');
		await expect
			.element(narrowed.getByTestId('run-permission-signal'))
			.toHaveTextContent("This run's lineage only");
		await expect
			.element(narrowed.getByTestId('run-permission-control'))
			.toHaveTextContent('Blocked');
		await expect
			.element(narrowed.getByTestId('run-permission-reads'))
			.toHaveTextContent("This run's lineage only");
		await narrowed.unmount();
	});

	it('surfaces permission refusals distinctly from missing connections and upstream failures', async () => {
		const refusedError = JSON.stringify({
			code: 'HTTP_CONNECTION_DENIED',
			message: "Run permissions do not allow access to connection 'conn-billing'",
			category: 'permanent'
		});
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_refused',
				status: 'failed',
				failedStep: 1,
				statusText: `Failed at step 1: ${refusedError}`,
				error: refusedError,
				permissions: { connections: 'declared', publicHttp: 'none' }
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_refused',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'failed', error: refusedError }]
			},
			cursor: '1'
		});

		const refusedScreen = await render(RunDetailView, { runId: 'run_refused' });
		await expect
			.element(refusedScreen.getByTestId('step-blocked-badge'))
			.toHaveTextContent('Blocked');
		await expect
			.element(refusedScreen.getByTestId('step-permission-refusal'))
			.toHaveAttribute('data-refusal-kind', 'connection');
		await expect
			.element(refusedScreen.getByTestId('step-permission-refusal-headline'))
			.toHaveTextContent('Connection blocked by run permissions');
		await expect
			.element(refusedScreen.getByTestId('step-permission-refusal-code'))
			.toHaveTextContent('HTTP_CONNECTION_DENIED');
		await expect
			.element(refusedScreen.getByTestId('run-explanation'))
			.toMatchTextContent(/Step 1 was blocked by this run's permissions/);
		// Permission refusals are permanent: do not offer a primary Retry-from-step CTA.
		await expect.element(refusedScreen.getByTestId('retry')).not.toBeInTheDocument();
		await refusedScreen.unmount();

		// A missing connection is NOT a permission refusal: it renders as an ordinary ERROR block.
		const missingError = JSON.stringify({
			code: 'HTTP_MISSING_CONNECTION',
			message: 'Connection not found',
			category: 'permanent'
		});
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_missing',
				status: 'failed',
				failedStep: 1,
				statusText: `Failed at step 1: ${missingError}`,
				error: missingError
			}),
			cursor: '2'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_missing',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'failed', error: missingError }]
			},
			cursor: '2'
		});

		const missingScreen = await render(RunDetailView, { runId: 'run_missing' });
		await expect.element(missingScreen.getByTestId('step-error')).toBeVisible();
		await expect
			.element(missingScreen.getByTestId('step-permission-refusal'))
			.not.toBeInTheDocument();
		await expect.element(missingScreen.getByTestId('step-blocked-badge')).not.toBeInTheDocument();
		await missingScreen.unmount();
	});

	it('formats JSON error envelopes in ATTEMPTS and wraps long attempt text cleanly (SYN-985)', async () => {
		const envelope = JSON.stringify({
			code: 'HTTP_ERROR',
			message: 'Upstream returned 502 Bad Gateway',
			category: 'transient'
		});
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_env',
				status: 'failed',
				failedStep: 1,
				statusText: `Failed at step 1: ${envelope}`,
				error: envelope
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_env',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [
					{
						...STEPS[0],
						status: 'failed',
						error: envelope,
						attempts: [
							{
								at: '2026-11-27T10:00:01Z',
								durationMs: 120,
								waitedMsBefore: null,
								outcome: 'failed',
								text: envelope,
								manual: false
							}
						]
					}
				]
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_env' });
		const attempts = screen.getByTestId('attempts');
		await expect
			.element(attempts)
			.toMatchTextContent(/Upstream returned 502 Bad Gateway \(HTTP_ERROR\)/);
		expect(attempts.element().textContent).not.toContain('{"code":');
		await screen.unmount();
	});

	it('summarises a raw JSON attempt and folds the data away (SYN-985)', async () => {
		const raw = JSON.stringify({
			agentId: 'http',
			capabilityId: 'http-request',
			attributes: { url: 'https://example.test/orders', method: 'GET' },
			status: 502
		});
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ id: 'run_raw', status: 'failed', failedStep: 1 }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_raw',
				workflowId: 'wf_1',
				limit: 50,
				offset: 0,
				totalCount: 1,
				steps: [
					{
						...STEPS[0],
						status: 'failed',
						error: null,
						attempts: [
							{
								at: '2026-11-27T10:00:01Z',
								durationMs: 120,
								waitedMsBefore: null,
								outcome: 'failed',
								text: raw,
								manual: true
							}
						]
					}
				]
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_raw' });
		const attempts = screen.getByTestId('attempts');
		await expect
			.element(attempts)
			.toMatchTextContent('Its result was recorded as data, not a message.');
		// The JSON stays available, folded away rather than printed inline.
		expect(attempts.element().querySelector('p')?.textContent).not.toContain(raw);
		await expect.element(screen.getByText('What it recorded')).toBeVisible();
		await screen.unmount();
	});

	it('renders multi-turn AI agent trace, summary strip, tool-call child decision link, and resolves connectionName in permissions', async () => {
		const multiSteps: RunStep[] = [
			{
				stepId: 'turns',
				number: 3,
				stepName: 'turns',
				stepType: 'While',
				kindLabel: 'While',
				status: 'running',
				startedAt: '2026-11-27T10:00:00Z',
				durationMs: 15_000,
				inputs: null,
				outputs: null,
				error: null,
				connection: null,
				attempts: [],
				named: true,
				iterationStats: { completed: 1, total: 2, failed: 0 },
				childScopeIds: ['turns~0', 'turns~1']
			},
			{
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				stepType: 'Agent',
				kindLabel: 'Ai Tools',
				effect: 'ai-tools/chat-turn',
				status: 'completed',
				startedAt: '2026-11-27T10:00:01Z',
				durationMs: 3_000,
				scopeId: 'turns~0',
				iterationIndex: 0,
				inputs: { user_prompt: 'Approve order 42', stream: true },
				outputs: {
					action: 'tools',
					model: 'claude-sonnet-4-5',
					usage: {
						prompt_tokens: 10_000,
						completion_tokens: 200,
						total_tokens: 10_200,
						cache_read_tokens: 8_000
					},
					tool_calls: [
						{
							tool_call_id: 'tc_wait',
							name: 'wf_approve_order',
							arguments: { order_id: 'ORD-42' }
						}
					]
				},
				error: null,
				connection: { id: 'cn_llm', title: 'Anthropic Prod' },
				attempts: [],
				named: true
			},
			{
				stepId: 'dispatch',
				number: 5,
				stepName: 'dispatch',
				stepType: 'Split',
				kindLabel: 'Split',
				status: 'suspended',
				startedAt: '2026-11-27T10:00:04Z',
				durationMs: null,
				scopeId: 'turns~0',
				iterationIndex: 0,
				inputs: null,
				outputs: null,
				error: null,
				connection: null,
				attempts: [],
				named: true,
				childScopeIds: ['turns~0.dispatch~0']
			},
			{
				stepId: 'tool-start',
				number: 6,
				stepName: 'tool-start',
				stepType: 'Control',
				kindLabel: 'Control',
				effect: 'control/start',
				status: 'completed',
				startedAt: '2026-11-27T10:00:04Z',
				durationMs: 42,
				scopeId: 'turns~0.dispatch~0',
				parentScopeId: 'turns~0',
				iterationIndex: 0,
				inputs: { workflowId: 'wf_approve', runLabel: 'turn-0-tc_wait' },
				outputs: { instanceId: 'run_child_wait' },
				error: null,
				connection: null,
				attempts: [],
				named: true
			},
			{
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				stepType: 'Agent',
				kindLabel: 'Ai Tools',
				effect: 'ai-tools/chat-turn',
				status: 'running',
				startedAt: '2026-11-27T10:00:05Z',
				durationMs: null,
				scopeId: 'turns~1',
				iterationIndex: 1,
				inputs: { follow_up: 'Waiting for approval' },
				outputs: {
					model: 'claude-sonnet-4-5',
					usage: { prompt_tokens: 12_000, completion_tokens: 100, total_tokens: 12_100 }
				},
				error: null,
				connection: { id: 'cn_llm', title: 'Anthropic Prod' },
				attempts: [],
				named: true
			}
		];

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_agent',
				workflowName: 'AI agent',
				status: 'running',
				permissions: {
					connections: { allow: { ids: ['cn_stripe_uuid'] } }
				}
			}),
			cursor: '1'
		});
		const stepsSpy = vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: multiSteps.length,
				instanceId: 'run_agent',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: multiSteps.length,
				steps: multiSteps
			},
			cursor: '1'
		});
		vi.spyOn(core, 'stepEvents').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_agent',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				events: [
					{
						id: 1,
						eventType: 'ai_output',
						subtype: 'ai.output',
						payload: { turn: 1, text: 'Checking ' },
						createdAt: '2026-11-27T10:00:05Z'
					}
				]
			},
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [
					{
						id: 'run_child_wait',
						workflowId: 'wf_approve',
						workflowName: 'Approve order',
						spaceId: 'sp_top',
						spacePath: '',
						startedBy: 'child_run',
						startedAt: '2026-11-27T10:00:04Z',
						durationMs: null,
						status: 'suspended',
						statusText: 'Waiting',
						decisionId: 'dec_wait_42',
						runLabel: 'turn-0-tc_wait'
					}
				],
				number: 0,
				size: 50,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_stripe_uuid',
						title: 'Stripe Live',
						app: 'stripe',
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

		const screen = await render(RunDetailView, { runId: 'run_agent' });
		await expect.element(screen.getByTestId('ai-run-summary')).toBeVisible();
		expect(stepsSpy).toHaveBeenCalledWith('wf_1', 'run_agent', {
			expandScopes: true,
			limit: 1000
		});

		// Pending child decision highlighted right on the summary strip
		await expect
			.element(screen.getByTestId('ai-run-answer-child-decision'))
			.toHaveAttribute('href', '/waiting?d=dec_wait_42');

		// Connection UUID resolved to connection title in permissions card
		await expect
			.element(screen.getByTestId('run-permission-connections'))
			.toHaveTextContent('Only connection Stripe Live');

		// Live streaming backfill + run.output SSE chunk append
		await expect.element(screen.getByTestId('ai-step-streaming')).toMatchTextContent(/Checking/);
		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.output',
			at: '2026-11-27T10:00:06Z',
			topics: ['run:run_agent'],
			data: { runId: 'run_agent', output: { turn: 1, text: 'approval status.', done: true } }
		});
		await expect
			.element(screen.getByTestId('ai-step-streaming'))
			.toMatchTextContent(/Checking approval status\./);

		// Selecting Turn 1 shows correlated tool call & child decision link
		await screen.getByTestId('step').nth(1).click();
		await expect
			.element(screen.getByTestId('ai-tool-call-child-run'))
			.toHaveAttribute('href', '/runs/run_child_wait');
		await expect
			.element(screen.getByTestId('ai-tool-call-waiting-decision'))
			.toMatchTextContent(/Answer it →/);
		await screen.unmount();
	});

	it('renders EvalResultsView in place of flat RESULT table when run.outputs is an eval result (F11)', async () => {
		const docBlob = {
			$runtaraBlob: 'blob_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
			filename: 'invoice-eval-1.pdf',
			contentType: 'application/pdf',
			sizeBytes: 12_400
		};
		const evalOutputs = {
			cases: 1,
			fields: 5,
			correct: 4,
			accuracy: 0.8,
			failed: 0,
			results: [
				{
					document: docBlob,
					fields: 5,
					wrong: [{ field: 'total', expected: 14820, got: 14280 }],
					failure: null,
					usage: { promptTokens: 1000, completionTokens: 200 }
				}
			]
		};
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_eval_view',
				workflowName: 'Document extraction eval',
				status: 'completed',
				statusText: 'Finished',
				outputs: evalOutputs
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_eval_view',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'completed', durationMs: 25 }]
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_eval_view' });
		await expect.element(screen.getByTestId('eval-results')).toBeVisible();
		await expect.element(screen.getByTestId('eval-accuracy')).toHaveTextContent('80.0%');
		await expect.element(screen.getByTestId('eval-diff-table')).toMatchTextContent(/14820/);
		await expect.element(screen.getByTestId('eval-compare-btn')).toBeVisible();
		await expect.element(screen.getByTestId('blob-preview-list')).toBeVisible();
		await screen.unmount();
	});

	it('shows upgrade-run-btn for paused runs when a newer workflow version exists and hides it for running/completed runs (P0-5)', async () => {
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({
			data: {
				workflow: {
					id: 'wf_1',
					name: 'Order Sync',
					spaceId: 'sp_top',
					spacePath: '',
					tags: [],
					shares: [],
					owner: null,
					start: null,
					stepCount: 1,
					needsConnection: null,
					samplesReceived: 0,
					lastRun: null,
					latestFailedRunId: null,
					status: { tone: 'ok', text: 'Active' },
					needsAttention: false,
					runsToday: 0,
					updated: '2026-11-27T10:00:00Z'
				},
				version: 3,
				steps: [],
				attention: [],
				connections: [],
				handsWorkTo: null,
				startedFrom: []
			},
			cursor: '1'
		});
		const checkSpy = vi.spyOn(core, 'checkInstanceUpgrade').mockResolvedValue({
			decisions: [],
			fingerprint: 'fp_paused',
			fromImageId: 'img_1',
			fromImageName: 'wf_1:1',
			instanceId: 'run_paused',
			orphaned: [],
			paused: true,
			reasons: [],
			toImageId: 'img_3',
			toImageName: 'wf_1:3',
			verdict: 'pass',
			target: { ended: 'parked', steps: ['step-1'], wakes: [] }
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_paused',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'suspended' }]
			},
			cursor: '1'
		});

		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_paused',
				status: 'paused',
				suspensionReason: 'paused',
				statusText: 'Paused',
				version: 1,
				usedVersion: 1
			}),
			cursor: '1'
		});
		const pausedScreen = await render(RunDetailView, { runId: 'run_paused' });
		const upgradeBtn = pausedScreen.getByTestId('upgrade-run-btn');
		await expect.element(upgradeBtn).toBeVisible();
		await expect.element(upgradeBtn).toHaveTextContent('Upgrade to v3…');

		await upgradeBtn.click();
		await expect.element(pausedScreen.getByTestId('upgrade-run-dialog')).toBeVisible();
		expect(checkSpy).toHaveBeenCalledWith('run_paused', { version: 3 });
		await pausedScreen.unmount();

		for (const status of ['running', 'completed'] as const) {
			vi.spyOn(core, 'run').mockResolvedValue({
				data: makeRun({
					id: `run_${status}`,
					status,
					statusText: status === 'running' ? 'Running' : 'Finished',
					version: 1,
					usedVersion: 1
				}),
				cursor: '2'
			});
			const screen = await render(RunDetailView, { runId: `run_${status}` });
			await expect.element(screen.getByTestId('run-detail')).toBeVisible();
			await expect.element(screen.getByTestId('upgrade-run-btn')).not.toBeInTheDocument();
			await screen.unmount();
		}
	});

	it('resolves connection IDs referenced inside { all: [...] } run permissions (P0-6)', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_chained_perms',
				status: 'completed',
				statusText: 'Finished',
				permissions: {
					connections: {
						all: [
							{ allow: { ids: ['cn_stripe_uuid'] } },
							{
								allow: { ids: ['cn_stripe_uuid', 'cn_slack_uuid'] },
								deny: { ids: ['cn_slack_uuid'] }
							}
						]
					}
				}
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_chained_perms',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				steps: [{ ...STEPS[0], status: 'completed', durationMs: 25 }]
			},
			cursor: '1'
		});
		const connSpy = vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_stripe_uuid',
						title: 'Stripe Live',
						app: 'stripe',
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
					},
					{
						id: 'cn_slack_uuid',
						title: 'Slack Ops',
						app: 'slack',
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
				totalElements: 2,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 2
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_chained_perms' });
		const connRow = screen.getByTestId('run-permission-connections');
		await expect.element(connRow).toBeVisible();
		await expect.poll(() => connSpy.mock.calls.length).toBe(1);
		await expect.element(connRow).toMatchTextContent(/Must match all 2 rules/);
		await expect.element(connRow).toMatchTextContent(/Only connection Stripe Live/);
		await expect
			.element(connRow)
			.toMatchTextContent(/Only connections Stripe Live, Slack Ops; except connection Slack Ops/);
		await screen.unmount();
	});

	it('respects effectiveTimeZone() when app.preferences.timezone overrides workspace timeZone (P0-8)', async () => {
		app.preferences = { timezone: 'America/New_York' };
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_tz',
				startedAt: '2026-11-27T15:00:00Z',
				status: 'completed',
				statusText: 'Finished'
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_tz',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				steps: [
					{
						...STEPS[0],
						status: 'completed',
						durationMs: 25,
						attempts: [
							{
								at: '2026-11-27T15:00:05Z',
								outcome: 'completed',
								durationMs: 25,
								waitedMsBefore: null,
								manual: false,
								text: 'Done'
							}
						]
					}
				]
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_tz' });
		const startedBy = screen.getByTestId('run-started-by');
		await expect.element(startedBy).toMatchTextContent(/America\/New_York/);
		await expect.element(startedBy).toMatchTextContent(/10:00/);
		expect(startedBy.element().textContent).not.toContain('Europe/Berlin');
		await expect.element(screen.getByTestId('attempts')).toMatchTextContent(/10:00:05/);
		await screen.unmount();
	});

	it('deduplicates buffered run.output SSE chunks up to stepEvents cursor C3 without dropping (C1, C3] run.step events (P1-7)', async () => {
		const aiStep: RunStep = {
			...STEPS[0],
			stepId: 'ask',
			number: 1,
			stepName: 'Ask model',
			stepType: 'Agent',
			kindLabel: 'Agent',
			effect: 'ai-tools/text-completion',
			status: 'running',
			inputs: { prompt: 'Check status' }
		};
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({ id: 'run_dedupe', status: 'running', statusText: 'Running' }),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_dedupe',
				workflowId: 'wf_1',
				limit: 1000,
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

		const screen = await render(RunDetailView, { runId: 'run_dedupe' });
		await vi.waitFor(() => expect(resolveEvents).toBeDefined());

		// Buffered SSE events arriving between C1='1' and C3='4':
		// - cursor '2' run.output was already persisted and included in stepEvents backfill
		// - cursor '3' run.step is a step state update that MUST still apply (> C1)
		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.output',
			at: '2026-11-27T10:00:02Z',
			topics: ['run:run_dedupe'],
			data: { runId: 'run_dedupe', output: { turn: 0, text: 'Hello ' } }
		});
		liveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.step',
			at: '2026-11-27T10:00:03Z',
			topics: ['run:run_dedupe'],
			data: {
				runId: 'run_dedupe',
				step: { ...aiStep, stepName: 'Ask model (updated)' }
			}
		});

		resolveEvents({
			data: {
				count: 1,
				instanceId: 'run_dedupe',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				events: [
					{
						id: 10,
						eventType: 'ai_output',
						subtype: 'ai.output',
						payload: { turn: 0, text: 'Hello ' },
						createdAt: '2026-11-27T10:00:02Z'
					}
				]
			},
			cursor: '4'
		});

		// Wait for render: 'Hello ' must appear ONCE (not 'Hello Hello '), and run.step update applied.
		await expect.element(screen.getByTestId('ai-step-streaming')).toMatchTextContent(/Hello/);
		expect(screen.getByTestId('ai-step-streaming').element().textContent).not.toContain(
			'Hello Hello'
		);
		await expect
			.element(screen.getByTestId('step').first())
			.toMatchTextContent(/Ask model \(updated\)/);

		// A fresh run.output chunk at cursor '5' (> C3) appends cleanly.
		liveClient.manager.handleEvent({
			cursor: '5',
			type: 'run.output',
			at: '2026-11-27T10:00:05Z',
			topics: ['run:run_dedupe'],
			data: { runId: 'run_dedupe', output: { turn: 0, text: 'world!', done: true } }
		});
		await expect
			.element(screen.getByTestId('ai-step-streaming'))
			.toMatchTextContent(/Hello world!/);
		await screen.unmount();
	});

	it('renders run.upgrades history and attempt number, error, and suspended/running outcomes (R2-8)', async () => {
		vi.spyOn(core, 'run').mockResolvedValue({
			data: makeRun({
				id: 'run_upg',
				status: 'running',
				statusText: 'Running',
				upgrades: [
					{
						fromImageName: 'wf_1:1@sha256:aaa',
						toImageName: 'wf_1:2@sha256:bbb',
						at: '2026-11-27T10:02:00Z',
						askedBy: 'u1',
						decisions: { ask_1: { action: 'skip' }, step_2: { action: 'map', from: 'old_step' } }
					}
				]
			}),
			cursor: '1'
		});
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_upg',
				workflowId: 'wf_1',
				limit: 1000,
				offset: 0,
				totalCount: 1,
				steps: [
					{
						...STEPS[0],
						status: 'running',
						attempts: [
							{
								at: '2026-11-27T10:00:00Z',
								attempt: 1,
								outcome: 'failed',
								durationMs: 100,
								waitedMsBefore: null,
								manual: false,
								text: 'Request failed',
								error: 'Upstream 503'
							},
							{
								at: '2026-11-27T10:01:00Z',
								attempt: 2,
								outcome: 'suspended',
								durationMs: 0,
								waitedMsBefore: 1000,
								manual: false,
								text: ''
							},
							{
								at: '2026-11-27T10:02:00Z',
								attempt: 3,
								outcome: 'running',
								durationMs: 0,
								waitedMsBefore: null,
								manual: false,
								text: ''
							}
						]
					}
				]
			},
			cursor: '1'
		});

		const screen = await render(RunDetailView, { runId: 'run_upg' });

		const upgrades = screen.getByTestId('run-upgrades');
		await expect.element(upgrades).toBeVisible();
		await expect.element(upgrades).toMatchTextContent(/wf_1:1@sha256:aaa → wf_1:2@sha256:bbb/);
		await expect.element(upgrades).toMatchTextContent(/2 decisions/);
		await expect.element(upgrades).toMatchTextContent(/ask_1: skip/);
		await expect.element(upgrades).toMatchTextContent(/step_2: map from old_step/);

		const attempts = screen.getByTestId('attempts');
		await expect.element(attempts).toBeVisible();
		await expect.element(screen.getByTestId('attempt-number').nth(0)).toHaveTextContent('#1');
		await expect.element(screen.getByTestId('attempt-error')).toHaveTextContent('Upstream 503');
		await expect.element(attempts).toMatchTextContent(/#2\s+Waiting/);
		await expect.element(attempts).toMatchTextContent(/#3\s+Running/);

		await screen.unmount();
	});
});
