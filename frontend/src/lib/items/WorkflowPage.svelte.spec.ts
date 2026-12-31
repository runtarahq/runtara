import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type {
	Dimension,
	Page,
	RunSummary,
	Space,
	UpgradableRunsPage,
	UpgradeCheck,
	WorkflowOverview
} from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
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

function makeOverview(over: Partial<WorkflowOverview> = {}): WorkflowOverview {
	return {
		workflow: {
			id: 'wf_up',
			name: 'Order Processor',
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
			status: { tone: 'ok', text: 'Healthy' },
			needsAttention: false,
			runsToday: 0,
			updated: '2026-11-27T00:00:00Z'
		},
		version: 3,
		steps: [{ number: 1, name: 'Wait', kindLabel: 'Delay' }],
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
	};
}

function emptyRunsPage(): Page<RunSummary> {
	return {
		content: [],
		number: 0,
		size: 10,
		totalElements: 0,
		totalPages: 0,
		first: true,
		last: true,
		numberOfElements: 0
	};
}

describe('WorkflowPage (P1-6, P1-12, P1-13)', () => {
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
		vi.spyOn(core, 'workflowVersions').mockResolvedValue({ data: [], cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: [], cursor: '1' });
		vi.spyOn(core, 'queryRuns').mockResolvedValue({
			data: { columns: [], rows: [], total: 0, hasMore: false },
			cursor: '1'
		});
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('uses core.upgradableRuns without N+1 core.run() calls, skips eager checkInstanceUpgrade for multiple runs, and shows 100+ when nextAfter is set (P1-12)', async () => {
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: makeOverview(), cursor: '1' });
		const runsSpy = vi
			.spyOn(core, 'runs')
			.mockResolvedValue({ data: emptyRunsPage(), cursor: '1' });
		const runDetailSpy = vi.spyOn(core, 'run');
		const checkSpy = vi.spyOn(core, 'checkInstanceUpgrade');

		const manyRuns: UpgradableRunsPage = {
			toVersion: 3,
			toImageId: 'img_3',
			nextAfter: 'run_100',
			runs: Array.from({ length: 100 }, (_, i) => ({
				instanceId: `run_${i + 1}`,
				runLabel: i === 0 ? 'order-old' : null,
				paused: true,
				version: 1,
				imageId: 'img_1',
				imageName: 'wf_up:1',
				createdAt: '2026-01-01T00:00:00Z',
				wakesSoon: false
			}))
		};
		const upgradableSpy = vi.spyOn(core, 'upgradableRuns').mockResolvedValue(manyRuns);
		vi.spyOn(core, 'listUpgradeRuns').mockResolvedValue([]);

		const screen = await render(WorkflowPage, { id: 'wf_up' });
		const row = screen.getByTestId('workflow-paused-upgrade-row');
		await expect.element(row).toBeVisible();
		await expect.element(row).toMatchTextContent(/100\+ paused runs on an older version/);

		expect(upgradableSpy).toHaveBeenCalledWith('wf_up', { version: 3, limit: 100 });
		// Never falls back to 7d suspended scan or N+1 core.run() calls
		expect(runsSpy.mock.calls.some((c) => c[0]?.show === 'suspended')).toBe(false);
		expect(runDetailSpy).not.toHaveBeenCalled();
		expect(checkSpy).not.toHaveBeenCalled();

		await screen.getByTestId('strip-upgrade-paused').click();
		await expect.element(page.getByTestId('upgrade-parked-runs-dialog')).toBeVisible();
		await screen.unmount();
	});

	it('classifies refused upgrade check as transient instead of incompatible on single paused run (P1-12, P1-13)', async () => {
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: makeOverview(), cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyRunsPage(), cursor: '1' });
		vi.spyOn(core, 'upgradableRuns').mockResolvedValue({
			toVersion: 3,
			toImageId: 'img_3',
			nextAfter: null,
			runs: [
				{
					instanceId: 'run_single_old',
					runLabel: 'order-99',
					paused: true,
					version: 1,
					imageId: 'img_1',
					imageName: 'wf_up:1',
					createdAt: '2026-01-01T00:00:00Z',
					wakesSoon: false
				}
			]
		});
		const refusedCheck: UpgradeCheck = {
			decisions: [],
			fingerprint: 'fp_ref',
			fromImageId: 'img_1',
			fromImageName: 'wf_up:1',
			instanceId: 'run_single_old',
			orphaned: [],
			paused: true,
			reasons: ['Run wakes soon.'],
			toImageId: 'img_3',
			toImageName: 'wf_up:3',
			verdict: 'refused',
			target: null
		};
		const checkSpy = vi.spyOn(core, 'checkInstanceUpgrade').mockResolvedValue(refusedCheck);

		const screen = await render(WorkflowPage, { id: 'wf_up' });
		const row = screen.getByTestId('workflow-paused-upgrade-row');
		await expect.element(row).toBeVisible();
		await expect.poll(() => checkSpy.mock.calls.length).toBe(1);
		await expect.element(row).toMatchTextContent(/1 paused run on an older version/);
		await expect.element(row).toMatchTextContent(/could not check compatibility/);
		expect(row.element().textContent).not.toContain('incompatible');
		await screen.unmount();
	});

	it('handles 409 uncompiled live version gracefully without crashing upgradable-runs banner (P1-12)', async () => {
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: makeOverview(), cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyRunsPage(), cursor: '1' });
		const upgradableSpy = vi
			.spyOn(core, 'upgradableRuns')
			.mockRejectedValue(new ApiRequestError(409, 'not_compiled', 'Version is not compiled'));

		const screen = await render(WorkflowPage, { id: 'wf_up' });
		await expect.element(screen.getByTestId('workflow-page')).toBeVisible();
		await expect.poll(() => upgradableSpy.mock.calls.length).toBe(1);
		expect(
			screen.container.querySelector('[data-testid="workflow-paused-upgrade-row"]')
		).toBeNull();
		await screen.unmount();
	});

	it('refetches on connection.deleted and workflow.deleted live events (P1-6)', async () => {
		const overviewSpy = vi
			.spyOn(core, 'workflowOverview')
			.mockResolvedValueOnce({ data: makeOverview(), cursor: '1' })
			.mockResolvedValueOnce({ data: makeOverview({ connections: [] }), cursor: '2' })
			.mockRejectedValueOnce(new ApiRequestError(404, 'not_found', 'Workflow deleted'));
		vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyRunsPage(), cursor: '1' });
		vi.spyOn(core, 'upgradableRuns').mockResolvedValue({
			toVersion: 3,
			toImageId: 'img_3',
			nextAfter: null,
			runs: []
		});

		const screen = await render(WorkflowPage, { id: 'wf_up' });
		await expect.element(screen.getByTestId('workflow-uses')).toMatchTextContent(/WORKS WITH · 1/);

		// Unrelated connection deletion is ignored
		liveClient.manager.handleEvent({
			cursor: '2',
			type: 'connection.deleted',
			at: '2026-12-01T00:00:00Z',
			topics: ['contents-deep:sp_top'],
			data: { connectionId: 'cn_other' }
		});
		await new Promise((r) => setTimeout(r, 30));
		expect(overviewSpy).toHaveBeenCalledTimes(1);

		// Referenced connection deleted -> refetch
		liveClient.manager.handleEvent({
			cursor: '3',
			type: 'connection.deleted',
			at: '2026-12-01T00:00:01Z',
			topics: ['contents-deep:sp_top'],
			data: { connectionId: 'cn_1' }
		});
		await expect.poll(() => overviewSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('workflow-uses')).toMatchTextContent(/WORKS WITH · 0/);

		// This workflow deleted -> refetch -> 404 -> ItemMissing
		liveClient.manager.handleEvent({
			cursor: '4',
			type: 'workflow.deleted',
			at: '2026-12-01T00:00:02Z',
			topics: ['contents-deep:sp_top'],
			data: { workflowId: 'wf_up' }
		});
		await expect.poll(() => overviewSpy.mock.calls.length).toBe(3);
		await expect
			.element(screen.getByRole('link', { name: 'All workflows in Library' }))
			.toBeVisible();
		await screen.unmount();
	});

	it('renders tag pills as non-interactive spans for Viewers and clickable buttons for updaters (R5-4)', async () => {
		const taggedOverview = makeOverview();
		taggedOverview.workflow.tags = ['sp_mkt'];
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: taggedOverview, cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyRunsPage(), cursor: '1' });
		vi.spyOn(core, 'upgradableRuns').mockResolvedValue({
			toVersion: 3,
			toImageId: 'img_3',
			nextAfter: null,
			runs: []
		});

		// Viewer lacks workflow:update
		session.me = {
			org_id: 'org_acme',
			user_id: 'u_viewer',
			email: 'viewer@acme.example',
			name: 'Viewer',
			role: 'viewer',
			scope: 'all',
			permissions: { 'workflow:read': 'allow' }
		};

		const viewerScreen = await render(WorkflowPage, { id: 'wf_up' });
		const viewerPill = viewerScreen.getByTestId('workflow-tag-pill');
		await expect.element(viewerPill).toBeVisible();
		await expect.element(viewerPill).toHaveTextContent('Marketing');
		expect(viewerPill.element().querySelector('button')).toBeNull();
		expect(viewerPill.element().querySelector('span')?.textContent).toBe('Marketing');
		await viewerPill.click();
		expect(document.querySelector('[role="dialog"]')).toBeNull();
		await viewerScreen.unmount();

		// Updater has workflow:update -> clickable button opens PlaceWorkflowDialog
		session.me = {
			org_id: 'org_acme',
			user_id: 'u_editor',
			email: 'editor@acme.example',
			name: 'Editor',
			role: 'member',
			scope: 'all',
			permissions: { 'workflow:read': 'allow', 'workflow:update': 'allow' }
		};

		const editorScreen = await render(WorkflowPage, { id: 'wf_up' });
		const editorPill = editorScreen.getByTestId('workflow-tag-pill');
		await expect.element(editorPill).toBeVisible();
		const btn = editorPill.element().querySelector('button[title="Manage workflow tags"]');
		expect(btn).not.toBeNull();
		await editorScreen.getByRole('button', { name: 'Marketing' }).click();
		await expect.element(page.getByRole('dialog')).toBeVisible();
		await editorScreen.unmount();
	});
});
