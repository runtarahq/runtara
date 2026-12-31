import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, live as liveApi, onboarding } from '#lib/api/client.js';
import type { Dimension, PendingStart, Space } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient, liveState } from '#lib/live/use-live.svelte.js';
import NewWorkflow from './NewWorkflow.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageUrl = { current: new URL('http://localhost/new?space=sp_mkt') };

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: () => {}
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockPageUrl.current;
		},
		params: {}
	}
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
	},
	{
		id: 'sp_mkt',
		name: 'Marketing',
		slug: 'marketing',
		parentId: 'sp_top',
		dimensionId: 'dim_fn',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function makeStart(over: Partial<PendingStart> = {}): PendingStart {
	return {
		id: 'st_1',
		spaceId: 'sp_mkt',
		tags: [],
		source: 'schedule',
		name: 'Daily summary',
		heading: 'Every morning',
		value: '0 6 * * * · UTC',
		valueAction: 'edit',
		waitingLine: 'Waiting for the first run',
		secondaryAction: 'Send sample',
		status: 'listening',
		payload: null,
		receivedVia: null,
		...over
	};
}

describe('NewWorkflow (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockPageUrl.current = new URL('http://localhost/new?space=sp_mkt');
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
		liveState.connection = 'live';
		vi.spyOn(onboarding, 'suggestions').mockResolvedValue({
			data: { suggestions: [], aiTool: null },
			cursor: '1'
		});
		vi.spyOn(core, 'templates').mockResolvedValue({ templates: [] });
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('opens inline cron schedule editor instead of /workflows/new/edit, validates 5-part cron, handles sample error/poll fallback, and sends edited workflowName', async () => {
		const listeningStart = makeStart();
		vi.spyOn(core, 'issueStart').mockResolvedValue({ data: listeningStart, cursor: '1' });
		vi.spyOn(core, 'pendingStart').mockResolvedValue({ data: listeningStart, cursor: '1' });

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await screen.getByTestId('source-schedule').click();
		await expect.element(screen.getByTestId('edit-schedule')).toBeVisible();

		// Inline schedule edit
		await screen.getByTestId('edit-schedule').click();
		await screen.getByTestId('schedule-cron-input').fill('bad cron');
		await screen.getByTestId('save-schedule').click();
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('Enter a 5- or 6-part cron schedule, e.g. 0 6 * * *.');

		const saveSpy = vi
			.spyOn(core, 'updateStart')
			.mockResolvedValue({ data: {} as never, cursor: '2' });
		await screen.getByTestId('schedule-cron-input').fill('30 7 * * 1-5');
		await screen.getByTestId('save-schedule').click();
		await expect
			.element(screen.getByTestId('start-value'))
			.toMatchTextContent(/^\s*Weekdays at 07:30 /);
		expect(saveSpy.mock.calls[0][0]).toBe(listeningStart.id);
		expect(saveSpy.mock.calls[0][1].configuration).toMatchObject({ expression: '30 7 * * 1-5' });
		expect(mockGoto).not.toHaveBeenCalled();

		// sample() error display
		vi.spyOn(core, 'sendSample').mockRejectedValueOnce(
			new ApiRequestError(500, 'fail', 'Sample failed')
		);
		await screen.getByTestId('send-sample').click();
		await expect.element(screen.getByRole('alert')).toHaveTextContent('Sample failed');

		// sample() poll fallback when SSE is not 'live'
		liveState.connection = 'reconnecting';
		const pendingSpy = vi.spyOn(core, 'pendingStart');
		vi.spyOn(core, 'sendSample').mockImplementationOnce(() => {
			pendingSpy.mockResolvedValue({
				data: makeStart({ status: 'received', payload: { ok: true }, receivedVia: 'sample' }),
				cursor: '3'
			});
			return Promise.resolve({ data: undefined, cursor: '2' });
		});
		await screen.getByTestId('send-sample').click();
		await expect.element(screen.getByTestId('received')).toBeVisible();

		// Step 3 editable workflow name
		const nameInput = screen.getByTestId('workflow-name');
		await expect.element(nameInput).toHaveValue('Daily summary');
		await nameInput.fill('Weekday Briefing');
		const createSpy = vi.spyOn(core, 'createFromStart').mockResolvedValue({
			data: {
				workflow: {
					id: 'wf_new',
					name: 'Weekday Briefing',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					tags: [],
					shares: [],
					owner: null,
					start: null,
					stepCount: 0,
					needsConnection: null,
					samplesReceived: 1,
					lastRun: null,
					latestFailedRunId: null,
					status: { tone: 'ok', text: 'Listening' },
					needsAttention: false,
					runsToday: 0,
					updated: '2026-11-27T00:00:00Z'
				},
				runId: 'run_sample',
				editorUrl: '/workflows/wf_new'
			},
			cursor: '4'
		});
		await screen.getByTestId('open-editor').click();
		expect(createSpy).toHaveBeenCalledWith('st_1', { name: 'Weekday Briefing', open: true });
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_new/edit');
		await screen.unmount();
	});

	it('restores PendingStart from ?start= URL param and passes ?space= and ?return= to /connect', async () => {
		const appStart = makeStart({
			id: 'st_app',
			source: 'app',
			value: 'Stripe · webhook',
			valueAction: 'connect'
		});
		vi.spyOn(core, 'pendingStart').mockResolvedValue({ data: appStart, cursor: '1' });
		mockPageUrl.current = new URL('http://localhost/new?space=sp_mkt&start=st_app');

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		const connectLink = screen.getByTestId('connect-app-start');
		await expect.element(connectLink).toBeVisible();
		await expect
			.element(connectLink)
			.toHaveAttribute(
				'href',
				'/connect?app=Stripe&space=sp_mkt&return=%2Fnew%3Fspace%3Dsp_mkt%26start%3Dst_app'
			);
		await screen.unmount();
	});

	it('keeps start as received without re-invoking pendingStart when sample() poll succeeds while live.data is stale listening', async () => {
		const listeningStart = makeStart({ id: 'st_race' });
		const receivedStart = makeStart({
			id: 'st_race',
			status: 'received',
			payload: { ok: true },
			receivedVia: 'sample'
		});
		const pendingSpy = vi
			.spyOn(core, 'pendingStart')
			.mockResolvedValueOnce({ data: listeningStart, cursor: '1' }) // initial load on ?start=
			.mockResolvedValueOnce({ data: listeningStart, cursor: '1' }) // useLive initial fetch -> populates live.data = listening
			.mockResolvedValueOnce({ data: receivedStart, cursor: '2' }) // sample() poll -> received
			.mockRejectedValue(
				new ApiRequestError(500, 'unexpected', 'Should not re-invoke pendingStart')
			);

		mockPageUrl.current = new URL('http://localhost/new?space=sp_mkt&start=st_race');
		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await expect.element(screen.getByTestId('listening')).toBeVisible();
		await expect.poll(() => pendingSpy.mock.calls.length).toBe(2);

		liveState.connection = 'reconnecting';
		vi.spyOn(core, 'sendSample').mockResolvedValueOnce({ data: undefined, cursor: '2' });

		await screen.getByTestId('send-sample').click();
		await expect.element(screen.getByTestId('received')).toBeVisible();
		await new Promise((r) => setTimeout(r, 150));

		// Should stay received without reverting to listening or firing a 4th pendingStart call
		expect(pendingSpy).toHaveBeenCalledTimes(3);
		await expect.element(screen.getByTestId('received')).toBeVisible();
		await screen.unmount();
	});

	it('surfaces timeout error after 15 listening polls and aborts polling on cancel()', async () => {
		vi.useFakeTimers();
		try {
			const listeningStart = makeStart({ id: 'st_timeout' });
			vi.spyOn(core, 'issueStart').mockResolvedValue({ data: listeningStart, cursor: '1' });
			const pendingSpy = vi
				.spyOn(core, 'pendingStart')
				.mockResolvedValue({ data: listeningStart, cursor: '1' });
			vi.spyOn(core, 'sendSample').mockResolvedValue({ data: undefined, cursor: '2' });
			vi.spyOn(core, 'cancelStart').mockResolvedValue({ data: undefined, cursor: '3' });

			vi.spyOn(window.history, 'back').mockImplementation(() => {});
			liveState.connection = 'reconnecting';
			const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
			await screen.getByTestId('source-schedule').click();
			await expect.element(screen.getByTestId('send-sample')).toBeVisible();

			await screen.getByTestId('send-sample').click();
			await vi.advanceTimersByTimeAsync(150 + 15 * 300 + 100);
			await expect
				.element(screen.getByRole('alert'))
				.toHaveTextContent(
					'Timed out waiting for the sample event. Check your connection and try again.'
				);

			// Verify cancel() aborts an in-flight poll loop immediately
			const callsBeforeSecond = pendingSpy.mock.calls.length;
			await screen.getByTestId('send-sample').click();
			await vi.advanceTimersByTimeAsync(200);
			const callsAfterStart = pendingSpy.mock.calls.length;
			expect(callsAfterStart).toBeGreaterThan(callsBeforeSecond);

			await screen.getByRole('button', { name: 'Cancel' }).click();
			const callsAtCancel = pendingSpy.mock.calls.length;
			await vi.advanceTimersByTimeAsync(5000);
			expect(pendingSpy.mock.calls.length).toBe(callsAtCancel);

			await screen.unmount();
		} finally {
			vi.useRealTimers();
		}
	});

	it('clears stale timeout error alert when late SSE start.received event arrives after 15-poll timeout', async () => {
		vi.useFakeTimers();
		try {
			const listeningStart = makeStart({ id: 'st_late' });
			const receivedStart = makeStart({
				id: 'st_late',
				status: 'received',
				payload: { orderId: '#1042' },
				receivedVia: 'real'
			});
			vi.spyOn(core, 'issueStart').mockResolvedValue({ data: listeningStart, cursor: '1' });
			vi.spyOn(core, 'pendingStart').mockResolvedValue({ data: listeningStart, cursor: '1' });
			vi.spyOn(core, 'sendSample').mockResolvedValue({ data: undefined, cursor: '2' });

			liveState.connection = 'reconnecting';
			const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
			await screen.getByTestId('source-schedule').click();
			await expect.element(screen.getByTestId('send-sample')).toBeVisible();

			await screen.getByTestId('send-sample').click();
			await vi.advanceTimersByTimeAsync(150 + 15 * 300 + 100);
			await expect
				.element(screen.getByRole('alert'))
				.toHaveTextContent(
					'Timed out waiting for the sample event. Check your connection and try again.'
				);

			liveClient.manager.handleEvent({
				cursor: '2',
				type: 'start.received',
				at: '2026-11-28T07:30:00Z',
				topics: ['start:st_late'],
				data: { start: receivedStart }
			});
			await vi.advanceTimersByTimeAsync(50);

			await expect.element(screen.getByTestId('received')).toBeVisible();
			expect(document.querySelectorAll('[role="alert"]')).toHaveLength(0);

			vi.spyOn(core, 'createFromStart').mockRejectedValueOnce(
				new ApiRequestError(500, 'save_failed', 'Could not create workflow')
			);
			await screen.getByTestId('open-editor').click();
			await expect
				.element(screen.getByRole('alert'))
				.toHaveTextContent('Could not create workflow');
			expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);
			await expect.element(screen.getByTestId('open-editor')).toBeEnabled();

			await screen.unmount();
		} finally {
			vi.useRealTimers();
		}
	});

	it('a received start with a generic name leaves the workflow name to the person', async () => {
		const received = makeStart({
			name: 'HTTP request start',
			source: 'request',
			status: 'received',
			payload: { ok: true }
		});
		vi.spyOn(core, 'pendingStart').mockResolvedValue({ data: received, cursor: '1' });
		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null, startId: 'st_1' });
		await expect.element(screen.getByTestId('workflow-name')).toBeVisible();
		await expect.element(screen.getByTestId('workflow-name')).toHaveValue('');
		await expect
			.element(screen.getByTestId('workflow-name'))
			.toHaveAttribute('placeholder', 'e.g. Route incoming orders');
		await screen.unmount();
	});

	it('renders START FROM A PATTERN from core.templates(), creates workflow with slug and navigates to /workflows/{id}/edit', async () => {
		vi.spyOn(core, 'templates').mockResolvedValue({
			templates: [
				{
					id: 'ai-agent',
					name: 'AI agent with tools',
					description: 'Ask a model in turns; call MCP tools and workflows.',
					category: 'ai-agent',
					lispSource:
						'(ns starter.ai-agent)\n(def config {:name "AI agent with tools"})\n(defn run [data] {:ok true})'
				},
				{
					id: 'document-extraction-eval',
					name: 'Document extraction eval',
					description: 'Run extraction over labelled documents.',
					category: 'eval',
					lispSource: '(ns starter.eval)\n(def config {:name "Eval"})\n(defn run [data] {:ok true})'
				},
				{
					id: 'approval-tool',
					name: 'Approval-gated agent tool',
					description: 'Pause for human approval.',
					category: 'approvals',
					lispSource:
						'(ns starter.approval)\n(def config {:name "Approval"})\n(defn run [data] {:ok true})'
				}
			]
		});
		const createSpy = vi.spyOn(core, 'createWorkflow').mockResolvedValue({
			id: 'wf_tpl_1',
			name: 'Support Triage Agent',
			description: 'Ask a model in turns; call MCP tools and workflows.',
			created: '2026-12-01T00:00:00Z',
			updated: '2026-12-01T00:00:00Z',
			currentVersionNumber: 1,
			lastVersionNumber: 1,
			slug: 'support-triage'
		});

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await expect.element(screen.getByTestId('starter-patterns')).toBeVisible();
		await expect.element(screen.getByTestId('starter-template-ai-agent')).toBeVisible();
		await expect
			.element(screen.getByTestId('starter-template-document-extraction-eval'))
			.toMatchTextContent(/Extract documents & review/);
		await expect.element(screen.getByTestId('starter-template-approval-tool')).toBeVisible();
		await expect.element(screen.getByTestId('starter-template-blank')).toBeVisible();

		await screen.getByTestId('starter-template-ai-agent').click();
		await expect.element(screen.getByTestId('ai-agent-onboarding-hint')).toBeVisible();
		await expect.element(screen.getByTestId('template-workflow-slug')).toHaveValue('');
		await expect
			.element(screen.getByTestId('template-workflow-slug'))
			.toHaveAttribute('placeholder', 'ai-agent');
		await screen.getByTestId('template-workflow-name').fill('Support Triage Agent');
		await screen.getByTestId('template-workflow-slug').fill('support-triage');
		await screen.getByTestId('create-from-template').click();

		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy).toHaveBeenCalledWith({
			name: 'Support Triage Agent',
			description: 'Ask a model in turns; call MCP tools and workflows.',
			spaceId: 'sp_mkt',
			tags: undefined,
			slug: 'support-triage',
			lispSource:
				'(ns starter.ai-agent)\n(def config {:name "AI agent with tools"})\n(defn run [data] {:ok true})'
		});
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_tpl_1/edit');
		await screen.unmount();
	});

	it('creates a blank callable workflow without a trigger', async () => {
		vi.spyOn(core, 'templates').mockResolvedValue({ templates: [] });
		const createSpy = vi.spyOn(core, 'createWorkflow').mockResolvedValue({
			id: 'wf_blank_1',
			name: 'Helper Tool',
			description: '',
			created: '2026-12-01T00:00:00Z',
			updated: '2026-12-01T00:00:00Z',
			currentVersionNumber: 1,
			lastVersionNumber: 1
		});

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await screen.getByTestId('starter-template-blank').click();
		await screen.getByTestId('template-workflow-name').fill('Helper Tool');
		await screen.getByTestId('create-from-template').click();

		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy.mock.calls[0][0].name).toBe('Helper Tool');
		expect(createSpy.mock.calls[0][0].lispSource).toContain('(defn run [data]');
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_blank_1/edit');
		await screen.unmount();
	});

	it('preserves custom workflow name when creating from a starter template whose lispSource has another :name (P1-8)', async () => {
		const templateSource =
			'(ns starter.approval)\n(def config {:name "Approval"})\n(defn run [data] {:ok true})';
		vi.spyOn(core, 'templates').mockResolvedValue({
			templates: [
				{
					id: 'approval-tool',
					name: 'Approval-gated agent tool',
					description: 'Pause for human approval.',
					category: 'approvals',
					lispSource: templateSource
				}
			]
		});
		const createSpy = vi.spyOn(core, 'createWorkflow').mockResolvedValue({
			id: 'wf_custom_tpl',
			name: 'Invoice Approval Flow',
			description: 'Pause for human approval.',
			created: '2026-12-01T00:00:00Z',
			updated: '2026-12-01T00:00:00Z',
			currentVersionNumber: 1,
			lastVersionNumber: 1
		});

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await expect.element(screen.getByTestId('starter-template-approval-tool')).toBeVisible();
		await screen.getByTestId('starter-template-approval-tool').click();

		const nameInput = screen.getByTestId('template-workflow-name');
		await expect.element(nameInput).toHaveValue('Approval-gated agent tool');
		await nameInput.fill('  Invoice Approval Flow  ');
		await screen.getByTestId('create-from-template').click();

		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy).toHaveBeenCalledWith({
			name: 'Invoice Approval Flow',
			description: 'Pause for human approval.',
			spaceId: 'sp_mkt',
			tags: undefined,
			slug: undefined,
			lispSource: templateSource
		});
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_custom_tpl/edit');
		await screen.unmount();
	});

	it('lets non-technical users pick a friendly schedule preset on /new without typing raw cron (SYN-971)', async () => {
		// Real backend returns a 5-word human summary ("Every day at 09:00 UTC"), not raw cron.
		const listeningStart = makeStart({ value: 'Every day at 09:00 UTC' });
		vi.spyOn(core, 'issueStart').mockResolvedValue({ data: listeningStart, cursor: '1' });
		const saveSpy = vi
			.spyOn(core, 'updateStart')
			.mockResolvedValue({ data: {} as never, cursor: '2' });

		const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
		await screen.getByTestId('source-schedule').click();
		await screen.getByTestId('edit-schedule').click();

		// Human sentence must not be treated as a 5-part cron expression
		await expect.element(screen.getByTestId('schedule-cron-input')).toHaveValue('0 9 * * *');
		// Friendly preset buttons & live next runs preview are visible
		await expect.element(screen.getByTestId('schedule-next')).toBeVisible();
		await screen.getByRole('radio', { name: 'Every hour' }).click();
		await screen.getByTestId('save-schedule').click();

		expect(saveSpy.mock.calls[0]?.[0]).toBe(listeningStart.id);
		expect(saveSpy.mock.calls[0]?.[1].configuration).toMatchObject({ expression: '0 * * * *' });
		await screen.unmount();
	});

	it('preserves schedule expression and timezone from PendingStart.configuration instead of resetting to 0 9 * * * (R4-5)', async () => {
		const listeningStart = makeStart({
			value: 'Weekdays at 06:30 America/New_York',
			configuration: { expression: '30 6 * * 1-5', timezone: 'America/New_York' }
		});
		vi.spyOn(core, 'pendingStart').mockResolvedValue({ data: listeningStart, cursor: '1' });

		const screen = await render(NewWorkflow, {
			spaceId: 'sp_mkt',
			cut: null,
			startId: 'st_1'
		});
		await screen.getByTestId('edit-schedule').click();
		await expect.element(screen.getByTestId('schedule-cron-input')).toHaveValue('30 6 * * 1-5');
		await expect.element(screen.getByTestId('schedule-zone')).toHaveValue('America/New_York');
		await screen.unmount();
	});

	it('allows Blank and Starter Templates with workflow:create only while gating trigger sources on trigger:create (R3-3)', async () => {
		const { session } = await import('#lib/app/session.svelte.js');
		const before = session.me;
		session.me = {
			org_id: 'acme',
			user_id: 'u_wf_only',
			email: 'wf@acme.example',
			name: 'WF Maker',
			role: 'member',
			scope: 'all',
			permissions: { 'workflow:create': 'allow' }
		};
		try {
			const createSpy = vi.spyOn(core, 'createWorkflow').mockResolvedValue({
				id: 'wf_no_trig',
				name: 'No Trigger Flow',
				description: '',
				created: '2026-12-01T00:00:00Z',
				updated: '2026-12-01T00:00:00Z',
				currentVersionNumber: 1,
				lastVersionNumber: 1
			});
			const screen = await render(NewWorkflow, { spaceId: 'sp_mkt', cut: null });
			await expect.element(screen.getByTestId('source-request')).toBeDisabled();
			await expect.element(screen.getByTestId('source-schedule')).toBeDisabled();
			await expect.element(screen.getByTestId('source-email')).toBeDisabled();
			await expect.element(screen.getByTestId('source-app')).toBeDisabled();
			await expect.element(screen.getByTestId('trigger-create-restricted')).toBeVisible();

			await expect.element(screen.getByTestId('starter-template-blank')).toBeEnabled();
			await screen.getByTestId('starter-template-blank').click();
			await screen.getByTestId('template-workflow-name').fill('No Trigger Flow');
			await screen.getByTestId('create-from-template').click();
			await expect.poll(() => createSpy.mock.calls.length).toBe(1);
			await screen.unmount();
		} finally {
			session.me = before;
		}
	});
});
