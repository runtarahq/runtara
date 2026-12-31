import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core, live as liveApi } from '#lib/api/client.js';
import type {
	ConnectionOverview,
	Dimension,
	Page,
	RunSummary,
	Space,
	WorkflowOverview
} from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { forgetStateSchemas } from '#lib/records/ask.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import ConnectionPage from './ConnectionPage.svelte';
import ItemMissing from './ItemMissing.svelte';
import WorkflowPage from './WorkflowPage.svelte';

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

describe('Item views (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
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
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('WorkflowPage lists only the connections it calls under Works with', async () => {
		const overview: WorkflowOverview = {
			workflow: {
				id: 'wf_1',
				name: 'Ledger Sync',
				spaceId: 'sp_mkt',
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				start: null,
				stepCount: 2,
				needsConnection: null,
				samplesReceived: 0,
				lastRun: null,
				latestFailedRunId: null,
				status: { tone: 'ok', text: 'Running' },
				needsAttention: false,
				runsToday: 1,
				updated: '2026-11-27T00:00:00Z'
			},
			version: 1,
			steps: [{ number: 1, name: 'Read', kindLabel: 'HTTP · Ledger API' }],
			attention: [],
			connections: [
				{
					id: 'cn_ledger',
					title: 'Ledger API',
					app: 'HTTP',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					tags: [],
					shares: [],
					owner: null,
					usedBy: 1,
					credentials: 'API key',
					health: { tone: 'ok', text: 'Healthy' },
					needsAttention: false,
					status: 'ACTIVE',
					validUntil: null
				}
			],
			handsWorkTo: null,
			startedFrom: []
		};
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: overview, cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 10,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(WorkflowPage, { id: 'wf_1' });
		await expect.element(screen.getByTestId('workflow-uses')).toBeVisible();
		await expect.element(screen.getByTestId('workflow-uses')).toMatchTextContent(/WORKS WITH · 1/);
		await expect
			.element(screen.getByRole('link', { name: 'Ledger API' }))
			.toHaveAttribute('href', '/connections/cn_ledger');
		expect(screen.getByTestId('workflow-uses').element().querySelectorAll('li')).toHaveLength(1);
		await screen.unmount();
	});

	it('WorkflowPage disables Run now and says why when its live version did not build (SYN-978)', async () => {
		const overview: WorkflowOverview = {
			workflow: {
				id: 'wf_1',
				name: 'Ledger Sync',
				spaceId: 'sp_mkt',
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				start: null,
				stepCount: 2,
				needsConnection: null,
				samplesReceived: 0,
				lastRun: null,
				latestFailedRunId: null,
				status: { tone: 'ok', text: 'Running' },
				needsAttention: false,
				runsToday: 1,
				updated: '2026-11-27T00:00:00Z'
			},
			version: 1,
			steps: [{ number: 1, name: 'Read', kindLabel: 'HTTP · Ledger API' }],
			attention: [],
			connections: [
				{
					id: 'cn_ledger',
					title: 'Ledger API',
					app: 'HTTP',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					tags: [],
					shares: [],
					owner: null,
					usedBy: 1,
					credentials: 'API key',
					health: { tone: 'ok', text: 'Healthy' },
					needsAttention: false,
					status: 'ACTIVE',
					validUntil: null
				}
			],
			handsWorkTo: null,
			startedFrom: []
		};
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: overview, cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 10,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		vi.spyOn(core, 'workflowVersions').mockResolvedValue({
			data: [
				{
					versionId: 'wf_1-v1',
					workflowId: 'wf_1',
					versionNumber: 1,
					compiled: false,
					compilationStatus: 'failed',
					isActive: true,
					createdAt: '2026-01-01T00:00:00Z',
					updatedAt: '2026-01-01T00:00:00Z'
				}
			],
			cursor: '1'
		});

		// The page also looks up its records; let that settle before unmounting, so the late call
		// does not land on the next test's spies.
		const records = vi.spyOn(core, 'queryRuns').mockResolvedValue({
			data: { columns: [], rows: [], total: 0, hasMore: false },
			cursor: '1'
		});

		const screen = await render(WorkflowPage, { id: 'wf_1' });
		await expect.poll(() => records.mock.calls.length).toBeGreaterThan(0);
		await expect.element(screen.getByTestId('run-now')).toBeDisabled();
		await expect
			.element(screen.getByTestId('run-now-unbuilt'))
			.toHaveTextContent('Did not build: fix it in the editor first');
		await screen.unmount();
	});

	it('WorkflowPage offers a Records tab with its count when the workflow keeps records', async () => {
		forgetStateSchemas();
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({
			data: {
				workflow: {
					id: 'wf_rec',
					name: 'Order lifecycle',
					spaceId: 'sp_mkt',
					status: { tone: 'ok', text: 'Healthy' },
					start: null,
					runsToday: 0
				},
				version: 1,
				steps: [],
				attention: [],
				connections: [],
				reads: [],
				writes: [],
				handsWorkTo: null,
				startedFrom: []
			} as unknown as WorkflowOverview,
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: { content: [], totalElements: 0 } as unknown as Page<RunSummary>,
			cursor: '1'
		});
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{
					workflowId: 'wf_rec',
					slug: null,
					name: null,
					description: null,
					stateSchema: { stage: { type: 'string' } }
				}
			],
			cursor: '1'
		});
		const query = vi.spyOn(core, 'queryRuns').mockResolvedValue({
			data: { columns: ['label'], rows: [['order-1']], total: 240, hasMore: true },
			cursor: '1'
		});
		const screen = await render(WorkflowPage, { id: 'wf_rec' });
		const tab = screen.getByTestId('tab-records');
		await expect.element(tab).toHaveAttribute('href', '/workflows/wf_rec/records');
		await expect
			.poll(() => tab.query()?.textContent?.replace(/\s+/g, ' ').trim())
			.toBe('Records 240');
		await expect
			.element(screen.getByTestId('tab-overview'))
			.toHaveAttribute('aria-current', 'page');
		expect(query.mock.calls[0][0]).toMatchObject({
			workflow: 'wf_rec',
			query: { latestPerLabel: true, count: true }
		});
		await screen.unmount();
	});

	it('ConnectionPage confirms a sign-in waiting for a member (SYN-982)', async () => {
		const overview: ConnectionOverview = {
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				app: 'HubSpot',
				spaceId: 'sp_mkt',
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				usedBy: 1,
				credentials: 'Pending',
				health: { tone: 'waiting', text: 'Needs connecting' },
				needsAttention: true,
				status: 'PENDING_CONFIRMATION',
				validUntil: null
			},
			usedBy: []
		};
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview, cursor: '1' });

		vi.spyOn(core, 'oauthPending').mockResolvedValue({
			id: 'pend_1',
			account: { display: 'ops@acme.example' },
			startedBy: 'mcp:agent',
			pendingUntil: '2026-12-19T15:30:00Z'
		});
		const decide = vi.spyOn(core, 'oauthDecide').mockResolvedValue(undefined);

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByTestId('oauth-confirm')).toBeVisible();
		expect(
			screen.getByTestId('oauth-pending').element().textContent?.replace(/\s+/g, ' ')
		).toContain('Someone signed in to HubSpot as ops@acme.example.');
		await screen.getByTestId('oauth-confirm').click();
		expect(decide).toHaveBeenCalledWith('cn_1', 'pend_1', 'confirm');
		await screen.unmount();
	});

	it('ItemMissing renders >=24px Library link', async () => {
		const screen = await render(ItemMissing, { noun: 'connection' });
		const link = screen.getByRole('link', { name: 'All connections in Library' });
		await expect.element(link).toBeVisible();
		expect(link.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(24);
		await screen.unmount();
	});

	it('WorkflowPage handles live SSE refetches, workflow:update gating for Edit, and LoadError retry', async () => {
		const makeOverview = (over: Partial<WorkflowOverview> = {}): WorkflowOverview => ({
			workflow: {
				id: 'wf_1',
				name: 'Order Sync',
				spaceId: 'sp_mkt',
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				start: null,
				stepCount: 1,
				needsConnection: null,
				samplesReceived: 0,
				lastRun: null,
				latestFailedRunId: null,
				status: { tone: 'ok', text: 'Running' },
				needsAttention: false,
				runsToday: 1,
				updated: '2026-11-27T00:00:00Z'
			},
			version: 1,
			steps: [{ number: 1, name: 'Read', kindLabel: 'HTTP · Stripe' }],
			attention: [],
			connections: [
				{
					id: 'cn_1',
					title: 'Stripe',
					app: 'Stripe',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					tags: [],
					shares: [],
					owner: null,
					usedBy: 1,
					credentials: 'API key',
					health: { tone: 'ok', text: 'Healthy' },
					needsAttention: false,
					status: 'ACTIVE',
					validUntil: null
				}
			],
			handsWorkTo: null,
			startedFrom: [],
			...over
		});
		const emptyRuns: Page<RunSummary> = {
			content: [],
			number: 0,
			size: 10,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};

		const ovSpy = vi
			.spyOn(core, 'workflowOverview')
			.mockRejectedValueOnce(new Error('Load failed'))
			.mockResolvedValueOnce({ data: makeOverview(), cursor: '1' })
			.mockResolvedValueOnce({ data: makeOverview({ version: 2 }), cursor: '2' })
			.mockResolvedValueOnce({ data: makeOverview({ version: 3 }), cursor: '3' })
			.mockResolvedValueOnce({ data: makeOverview({ version: 4 }), cursor: '4' })
			.mockResolvedValueOnce({ data: makeOverview({ version: 5 }), cursor: '5' })
			.mockResolvedValue({ data: makeOverview({ version: 6 }), cursor: '6' });
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyRuns, cursor: '1' });

		const screen = await render(WorkflowPage, { id: 'wf_1' });
		await expect.element(screen.getByTestId('load-error')).toBeVisible();
		await screen.getByRole('button', { name: 'Try again' }).click();

		const editorBtn = screen.getByTestId('open-editor');
		await expect.element(editorBtn).toBeVisible();
		await expect.element(editorBtn).toHaveAttribute('href', '/workflows/wf_1/edit');
		await expect.element(editorBtn).toHaveTextContent('Edit');

		// SSE events: run.started, run.changed, workflow.changed, connection.changed
		const runEvent: RunSummary = {
			id: 'run_1',
			workflowId: 'wf_1',
			workflowName: 'Order Sync',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Manual',
			startedAt: '2026-11-27T10:00:00Z',
			durationMs: 100,
			status: 'running',
			statusText: 'Running',
			decisionId: null,
			runLabel: null
		};
		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'run.started',
			at: '2026-11-27T10:00:00Z',
			topics: ['activity:sp_top'],
			data: { run: runEvent }
		});
		await expect.poll(() => ovSpy.mock.calls.length).toBe(3);
		expect(runsSpy.mock.calls.length).toBeGreaterThanOrEqual(2);

		liveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.changed',
			at: '2026-11-27T10:00:01Z',
			topics: ['activity:sp_top'],
			data: { run: { ...runEvent, status: 'completed', statusText: 'Finished' } }
		});
		await expect.poll(() => ovSpy.mock.calls.length).toBe(4);

		liveClient.manager.handleEvent({
			cursor: '4',
			type: 'workflow.changed',
			at: '2026-11-27T10:00:02Z',
			topics: ['contents-deep:sp_top'],
			data: { workflow: makeOverview().workflow }
		});
		await expect.poll(() => ovSpy.mock.calls.length).toBe(5);

		liveClient.manager.handleEvent({
			cursor: '5',
			type: 'connection.changed',
			at: '2026-11-27T10:00:03Z',
			topics: ['contents-deep:sp_top'],
			data: { connection: makeOverview().connections[0] }
		});
		await expect.poll(() => ovSpy.mock.calls.length).toBe(6);

		await expect.element(screen.getByText(/version 5/)).toBeVisible();

		// Permission gating hides Edit
		session.me = {
			...session.me!,
			role: 'viewer',
			permissions: { 'workflow:read': 'allow' }
		};
		await expect.element(screen.getByTestId('open-editor')).not.toBeInTheDocument();
		await screen.unmount();
	});
});
