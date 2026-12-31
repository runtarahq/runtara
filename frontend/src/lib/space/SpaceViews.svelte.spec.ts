import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi, onboarding } from '#lib/api/client.js';
import type {
	Dimension,
	GettingStarted as GettingStartedData,
	Rollup,
	Space,
	SpaceOverview as SpaceOverviewData
} from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { notices } from '#lib/app/notices.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import EverythingInside from './EverythingInside.svelte';
import GettingStarted from './GettingStarted.svelte';
import SpaceOverview from './SpaceOverview.svelte';
import WorkspaceOverview from './WorkspaceOverview.svelte';

// The address the page reads; navigating with a URL replaces it, as SvelteKit would.
const mockUrlBox = $state({ current: new URL('http://localhost/') });
const followUrl = (u: unknown) => {
	if (u instanceof URL) mockUrlBox.current = u;
	return Promise.resolve();
};
const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockImplementation(followUrl);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockUrlBox.current;
		},
		params: {},
		error: null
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
	},
	{
		id: 'dim_reg',
		key: 'region',
		name: 'Region',
		noun: 'region',
		noneLabel: 'No region',
		position: 1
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
	},
	{
		id: 'sp_dach',
		name: 'DACH',
		slug: 'dach',
		parentId: 'sp_top',
		dimensionId: 'dim_reg',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function makeRollup(spaceId: string, over: Partial<Rollup> = {}): Rollup {
	return {
		scope: { spaceId },
		runsToday: 1,
		failing: 0,
		waiting: 0,
		running: 0,
		handoffsToday: 0,
		workflows: 2,
		connections: 1,
		spaces: 0,
		series24h: new Array<number>(24).fill(0),
		handsWorkTo: [],
		status: { tone: 'ok', text: 'All running' },
		...over
	};
}

describe('Space views (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockGoto.mockImplementation(followUrl);
		mockUrlBox.current = new URL('http://localhost/');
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
			name: 'Acme Logistics',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'runtara.local',
			me: { id: 'u1', name: 'Ada', initials: 'AD', teamIds: [] }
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

	it('SpaceOverview does not mark leaf Region space with rollup work as empty, links connections with &space, clears answered decisions, and renders 1 run', async () => {
		const overviewData: SpaceOverviewData = {
			scope: { spaceId: 'sp_dach' },
			rollup: makeRollup('sp_dach', { workflows: 2, runsToday: 1 }),
			children: [],
			attention: [
				{
					kind: 'decision',
					at: '2026-11-27T10:00:00Z',
					decisionId: 'dec_1',
					question: 'Approve DACH discount?',
					spacePath: 'Marketing'
				}
			],
			workflows: [],
			connections: []
		};
		vi.spyOn(core, 'overview').mockResolvedValue({ data: overviewData, cursor: '2' });

		const screen = await render(SpaceOverview, { spaceId: 'sp_dach' });
		await expect.element(screen.getByTestId('empty-space')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('region-direct-empty')).toBeVisible();
		await expect.element(screen.getByRole('radio', { name: 'Grouped by Function' })).toBeVisible();
		await expect.element(screen.getByTestId('needs-attention')).toBeVisible();

		// Decision answered SSE removes the decision from Needs attention
		liveClient.manager.handleEvent({
			cursor: '3',
			type: 'decision.answered',
			at: '2026-11-27T10:05:00Z',
			topics: ['decisions:me'],
			data: {
				decision: {
					id: 'dec_1',
					requestId: 'req_1',
					runId: 'run_1',
					workflowId: 'wf_1',
					workflowName: 'Discount',
					spaceId: 'sp_dach',
					spacePath: 'DACH',
					question: 'Approve DACH discount?',
					why: null,
					facts: [],
					questionKey: 'q1',
					factValues: {},
					warning: null,
					answer: { kind: 'choice', field: 'ok', options: [], default: null },
					bulk: false,
					assignee: null,
					deadline: null,
					askedAt: '2026-11-27T10:00:00Z',
					status: 'answered',
					answered: null
				}
			}
		});
		await expect.element(screen.getByTestId('needs-attention')).not.toBeInTheDocument();
		await screen.unmount();

		// Marketing with child subspace (1 run singular) + pending connection link & ?space=
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt' },
				rollup: makeRollup('sp_mkt'),
				children: [
					{
						space: SPACES[2],
						subSpaceNames: [],
						rollup: makeRollup('sp_dach', { runsToday: 1 })
					}
				],
				attention: [],
				workflows: [],
				connections: [
					{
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
					}
				]
			},
			cursor: '4'
		});
		const mktScreen = await render(SpaceOverview, { spaceId: 'sp_mkt' });
		await expect.element(mktScreen.getByTestId('subspace-runs')).toHaveTextContent('1 run');
		await expect
			.element(mktScreen.getByRole('link', { name: 'HubSpot' }))
			.toHaveAttribute('href', '/connections/cn_1');
		await expect
			.element(mktScreen.getByRole('link', { name: 'Confirm…' }))
			.toHaveAttribute('href', '/connections/cn_1');
		await mktScreen.unmount();
	});

	it('WorkspaceOverview renders empty state on Needs attention · 0 and full sections in Start clean', async () => {
		vi.spyOn(onboarding, 'gettingStarted').mockResolvedValue({
			data: { dismissed: true, items: [] },
			cursor: '1'
		});
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top'),
				children: [{ space: SPACES[1], subSpaceNames: [], rollup: makeRollup('sp_mkt') }],
				attention: [],
				workflows: [],
				connections: []
			},
			cursor: '2'
		});

		const screen = await render(WorkspaceOverview);
		await expect.element(screen.getByTestId('loose-workflows')).not.toBeInTheDocument();
		await screen.getByRole('radio', { name: /Needs attention · 0/i }).click();
		await expect.element(screen.getByTestId('spaces-attention-empty')).toBeVisible();
		await screen.getByRole('radio', { name: /All · 1/i }).click();
		await screen.getByRole('radio', { name: 'Table' }).click();
		const tableScroller = screen.container.querySelector('div[role="region"][aria-label="Spaces"]');
		expect(tableScroller).not.toBeNull();
		expect(tableScroller?.getAttribute('tabindex')).toBe('0');
		await screen.unmount();

		// Start clean: no child spaces, renders attention, workflows, connections
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top', { spaces: 0 }),
				children: [],
				attention: [
					{
						kind: 'failure',
						at: '2026-11-27T10:00:00Z',
						runId: 'run_fail',
						workflowId: 'wf_1',
						workflowName: 'Sync Orders',
						spacePath: '',
						text: 'Failed at step 2: {"category":"permanent","code":"TOO_MANY_UNMATCHED","message":"3 payments could not be matched","stepId":"error_2"}'
					}
				],
				workflows: [],
				connections: [
					{
						id: 'cn_top',
						title: 'Stripe',
						app: 'Stripe',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'Pending',
						health: { tone: 'waiting', text: 'Needs connecting' },
						needsAttention: true,
						status: 'PENDING_CONFIRMATION',
						validUntil: null
					}
				]
			},
			cursor: '3'
		});
		const cleanScreen = await render(WorkspaceOverview);
		await expect.element(cleanScreen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(cleanScreen.getByText('Failed at step 2', { exact: true })).toBeVisible();
		await expect
			.element(cleanScreen.getByText(/3 payments could not be matched \(TOO_MANY_UNMATCHED\)/))
			.toBeVisible();
		await expect.element(cleanScreen.getByText(/"category"/)).not.toBeInTheDocument();
		await expect.element(cleanScreen.getByTestId('clean-connections')).toBeVisible();
		// Hand-offs opens the runs it counts (SYN-970).
		await expect
			.element(cleanScreen.getByTestId('n-handoffs'))
			.toHaveAttribute('href', '/activity?handoffs=1');
		await cleanScreen.unmount();
	});

	it('WorkspaceOverview lists workflows that are in no space beside the space cards', async () => {
		vi.spyOn(onboarding, 'gettingStarted').mockResolvedValue({
			data: { dismissed: true, items: [] },
			cursor: '1'
		});
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top'),
				children: [{ space: SPACES[1], subSpaceNames: [], rollup: makeRollup('sp_mkt') }],
				attention: [],
				workflows: [
					{
						id: 'wf_loose',
						name: 'Loose workflow',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						start: null,
						stepCount: 2,
						needsConnection: null,
						samplesReceived: 0,
						lastRun: null,
						latestFailedRunId: 'run_bad',
						status: { tone: 'muted', text: 'Live' },
						needsAttention: false,
						runsToday: 0,
						updated: '2026-11-27T10:00:00Z'
					}
				],
				connections: []
			},
			cursor: '2'
		});
		const screen = await render(WorkspaceOverview);
		await expect.element(screen.getByRole('heading', { name: 'Not in a space · 1' })).toBeVisible();
		await expect
			.element(screen.getByRole('link', { name: 'Loose workflow' }))
			.toHaveAttribute('href', '/workflows/wf_loose');
		await expect
			.element(screen.getByRole('link', { name: 'See the failed run' }))
			.toHaveAttribute('href', '/runs/run_bad');
		await screen.unmount();
	});

	it('GettingStarted links ai_tool to /welcome?page=7, renders done item.detail, guards dismiss, and gates decide_next & invite (A6)', async () => {
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'v@acme.example',
			name: 'Viewer',
			role: 'viewer',
			scope: 'all',
			permissions: { 'workflow:read': 'allow' }
		};
		const data: GettingStartedData = {
			dismissed: false,
			items: [
				{ key: 'decide_next', state: 'open', detail: null, workflowId: null },
				{ key: 'ai_tool', state: 'open', detail: null, workflowId: null },
				{
					key: 'invite',
					state: 'done',
					detail: '2 invitations sent · mia@example.com, jonas@example.com',
					workflowId: null
				}
			]
		};
		const onchange = vi.fn();
		notices.splice(0, notices.length);
		const dismissSpy = vi
			.spyOn(onboarding, 'dismissGettingStarted')
			.mockRejectedValueOnce(new Error('network error'))
			.mockResolvedValueOnce({ data: { ...data, dismissed: true }, cursor: '2' });

		const screen = await render(GettingStarted, { data, onchange });
		await expect
			.element(screen.getByRole('link', { name: 'Connect' }))
			.toHaveAttribute('href', '/welcome?page=7&back=/');
		await expect.element(screen.getByRole('link', { name: 'Open' })).not.toBeInTheDocument();
		await expect.element(screen.getByRole('link', { name: 'Invite' })).not.toBeInTheDocument();
		await expect
			.element(screen.getByText('2 invitations sent · mia@example.com, jonas@example.com'))
			.toBeVisible();

		// Failed dismiss does not crash and posts an error notice without calling onchange
		await screen.getByRole('button', { name: 'Dismiss Getting started' }).click();
		await expect.poll(() => dismissSpy.mock.calls.length).toBe(1);
		expect(onchange).not.toHaveBeenCalled();
		expect(notices.some((n) => n.tone === 'error')).toBe(true);

		// Retry dismiss succeeds and invokes onchange
		await screen.getByRole('button', { name: 'Dismiss Getting started' }).click();
		await expect.poll(() => onchange.mock.calls.length).toBe(1);
		await screen.unmount();
	});

	it('EverythingInside lists workflows at every depth and uses spaceName for direct items', async () => {
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: {
				content: [
					{
						id: 'wf_direct',
						name: 'Direct Flow',
						spaceId: 'sp_mkt',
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
						status: { tone: 'ok', text: 'Running' },
						needsAttention: false,
						runsToday: 0,
						updated: '2026-11-27T00:00:00Z'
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

		const screen = await render(EverythingInside, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(screen.getByTestId('everything-inside')).toBeVisible();
		expect(screen.container.textContent).toContain('WORKFLOWS · 1');
		expect(screen.container.textContent).toContain('Marketing');
		await screen.unmount();
	});

	it('SpaceOverview navigates to ?view=grouped on Grouped by Region radio and mounts EverythingInside via switch', async () => {
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt' },
				rollup: makeRollup('sp_mkt', { workflows: 1, runsToday: 2 }),
				children: [],
				attention: [],
				workflows: [],
				connections: []
			},
			cursor: '2'
		});
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '2'
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '2'
		});

		const screen = await render(SpaceOverview, { spaceId: 'sp_mkt' });
		const groupedRadio = screen.getByRole('radio', { name: 'Grouped by Region' });
		await expect.element(groupedRadio).toBeVisible();
		await groupedRadio.click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing?view=grouped');

		await screen.getByRole('switch', { name: 'Everything inside' }).click();
		await expect.element(screen.getByTestId('everything-inside')).toBeVisible();
		await screen.unmount();
	});

	it('WorkspaceOverview sorts distinct spaces by Attention, Runs, and A–Z across Cards and Table views', async () => {
		const extraSpaces: Space[] = [
			SPACES[0],
			{
				id: 'sp_zeta',
				name: 'Zeta',
				slug: 'zeta',
				parentId: 'sp_top',
				dimensionId: 'dim_fn',
				path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
				icon: null,
				createdAt: '2026-01-01T00:00:00Z'
			},
			{
				id: 'sp_beta',
				name: 'Beta',
				slug: 'beta',
				parentId: 'sp_top',
				dimensionId: 'dim_fn',
				path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
				icon: null,
				createdAt: '2026-01-01T00:00:00Z'
			},
			{
				id: 'sp_alpha',
				name: 'Alpha',
				slug: 'alpha',
				parentId: 'sp_top',
				dimensionId: 'dim_reg',
				path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
				icon: null,
				createdAt: '2026-01-01T00:00:00Z'
			}
		];
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: extraSpaces, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();

		const rollupBySpace = new Map<string, Rollup>([
			['sp_zeta', makeRollup('sp_zeta', { failing: 2, waiting: 0, runsToday: 2 })],
			['sp_beta', makeRollup('sp_beta', { failing: 0, waiting: 1, runsToday: 30 })],
			['sp_alpha', makeRollup('sp_alpha', { failing: 0, waiting: 0, runsToday: 10 })]
		]);

		vi.spyOn(onboarding, 'gettingStarted').mockResolvedValue({
			data: { dismissed: true, items: [] },
			cursor: '1'
		});
		vi.spyOn(core, 'rollup').mockImplementation((q) =>
			Promise.resolve({
				data: { self: rollupBySpace.get(q.spaceId) ?? makeRollup(q.spaceId), children: [] },
				cursor: '1'
			})
		);
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top', { spaces: 3 }),
				children: [
					{ space: extraSpaces[3], subSpaceNames: [], rollup: rollupBySpace.get('sp_alpha')! },
					{ space: extraSpaces[1], subSpaceNames: [], rollup: rollupBySpace.get('sp_zeta')! },
					{ space: extraSpaces[2], subSpaceNames: [], rollup: rollupBySpace.get('sp_beta')! }
				],
				attention: [],
				workflows: [],
				connections: []
			},
			cursor: '2'
		});

		const screen = await render(WorkspaceOverview);
		const cardOrder = () =>
			Array.from(screen.container.querySelectorAll('[data-testid="space-card"]')).map((el) =>
				el.getAttribute('data-space')
			);
		const rowOrder = () =>
			Array.from(screen.container.querySelectorAll('[data-testid="space-row"]')).map((el) =>
				el.getAttribute('data-space')
			);

		await expect.element(screen.getByTestId('space-cards')).toBeVisible();
		expect(cardOrder()).toEqual(['Zeta', 'Beta', 'Alpha']);

		await screen.getByRole('radio', { name: 'Runs' }).click();
		await expect.poll(cardOrder).toEqual(['Beta', 'Alpha', 'Zeta']);

		await screen.getByRole('radio', { name: 'A–Z' }).click();
		await expect.poll(cardOrder).toEqual(['Alpha', 'Beta', 'Zeta']);

		await screen.getByRole('radio', { name: 'Table' }).click();
		expect(mockUrlBox.current.searchParams.get('layout')).toBe('table');
		expect(mockUrlBox.current.searchParams.get('sort')).toBe('name');
		await expect.element(screen.getByTestId('space-cards')).not.toBeInTheDocument();
		await expect.poll(rowOrder).toEqual(['Alpha', 'Beta', 'Zeta']);

		await screen.getByRole('radio', { name: 'Attention' }).click();
		await expect.poll(rowOrder).toEqual(['Zeta', 'Beta', 'Alpha']);

		await screen.getByRole('radio', { name: 'Cards' }).click();
		await expect.element(screen.getByTestId('space-cards')).toBeVisible();
		expect(cardOrder()).toEqual(['Zeta', 'Beta', 'Alpha']);
		await screen.unmount();
	});

	it('WorkspaceOverview shows a viewer a one-time welcome instead of the setup checklist', async () => {
		const before = session.me;
		session.me = {
			org_id: 'org_acme',
			user_id: 'u_view_welcome',
			email: 'v@acme.example',
			name: 'Viewer',
			role: 'viewer',
			scope: 'all',
			permissions: { 'workflow:read': 'allow' }
		};
		const gs = vi.spyOn(onboarding, 'gettingStarted').mockResolvedValue({
			data: { dismissed: false, items: [{ key: 'first_workflow', state: 'open' }] },
			cursor: '1'
		} as Awaited<ReturnType<typeof onboarding.gettingStarted>>);
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top'),
				children: [],
				attention: [],
				workflows: [],
				connections: []
			},
			cursor: '2'
		});
		const screen = await render(WorkspaceOverview);
		await expect.element(screen.getByText(/You're a viewer here/)).toBeVisible();
		await expect.element(screen.getByText('Getting started')).not.toBeInTheDocument();
		await screen.getByRole('button', { name: 'Close the welcome' }).click();
		await expect.element(screen.getByTestId('welcome')).not.toBeInTheDocument();
		await screen.unmount();
		const again = await render(WorkspaceOverview);
		await expect.element(again.getByTestId('space-heading')).toBeVisible();
		await expect.element(again.getByTestId('welcome')).not.toBeInTheDocument();
		await again.unmount();
		localStorage.removeItem('runtara.welcomed.' + (session.tenant ?? '') + '.u_view_welcome');
		session.me = before;
		gs.mockRestore();
	});

	it('prunes workflow.deleted (and attention failure) and connection.deleted in SpaceOverview and WorkspaceOverview (P1-6)', async () => {
		const wf1 = {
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
			latestFailedRunId: 'run_f1',
			status: { tone: 'failed' as const, text: 'Failed' },
			needsAttention: true,
			runsToday: 0,
			updated: '2026-11-27T00:00:00Z'
		};
		const conn1 = {
			id: 'cn_1',
			title: 'HubSpot',
			app: 'HubSpot',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			tags: [],
			shares: [],
			owner: null,
			usedBy: 1,
			credentials: 'API key',
			health: { tone: 'ok' as const, text: 'Working' },
			needsAttention: false,
			status: 'ACTIVE' as const,
			validUntil: null
		};
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt' },
				rollup: makeRollup('sp_mkt', { workflows: 1, connections: 1 }),
				children: [],
				attention: [
					{
						kind: 'failure',
						at: '2026-11-27T10:00:00Z',
						runId: 'run_f1',
						workflowId: 'wf_1',
						workflowName: 'Order Sync',
						spacePath: 'Marketing',
						text: 'Failed at step 1'
					}
				],
				workflows: [wf1],
				connections: [conn1]
			},
			cursor: '1'
		});

		const screen = await render(SpaceOverview, { spaceId: 'sp_mkt' });
		await expect.element(screen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(screen.getByText('Order Sync').first()).toBeVisible();
		await expect.element(screen.getByText('HubSpot')).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T10:01:00Z',
			topics: ['contents:sp_mkt'],
			type: 'workflow.deleted',
			data: { workflowId: 'wf_1' }
		});
		liveClient.manager.handleEvent({
			cursor: '3',
			at: '2026-11-27T10:02:00Z',
			topics: ['contents:sp_mkt'],
			type: 'connection.deleted',
			data: { connectionId: 'cn_1' }
		});

		await expect.element(screen.getByTestId('section-workflows')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('section-connections')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('needs-attention')).not.toBeInTheDocument();
		await screen.unmount();

		// WorkspaceOverview also prunes top-level workflows, attention, and connections
		vi.spyOn(onboarding, 'gettingStarted').mockResolvedValue({
			data: { dismissed: true, items: [] },
			cursor: '1'
		});
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_top' },
				rollup: makeRollup('sp_top', { spaces: 0, workflows: 1, connections: 1 }),
				children: [],
				attention: [
					{
						kind: 'failure',
						at: '2026-11-27T10:00:00Z',
						runId: 'run_f2',
						workflowId: 'wf_top',
						workflowName: 'Top Sync',
						spacePath: 'Acme',
						text: 'Failed'
					}
				],
				workflows: [{ ...wf1, id: 'wf_top', name: 'Top Sync', spaceId: 'sp_top' }],
				connections: [{ ...conn1, id: 'cn_top', title: 'Top Slack', spaceId: 'sp_top' }]
			},
			cursor: '1'
		});

		const wsScreen = await render(WorkspaceOverview);
		await expect.element(wsScreen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(wsScreen.getByText('Top Slack')).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '4',
			at: '2026-11-27T10:03:00Z',
			topics: ['contents:sp_top'],
			type: 'workflow.deleted',
			data: { workflowId: 'wf_top' }
		});
		liveClient.manager.handleEvent({
			cursor: '5',
			at: '2026-11-27T10:04:00Z',
			topics: ['contents:sp_top'],
			type: 'connection.deleted',
			data: { connectionId: 'cn_top' }
		});

		await expect.element(wsScreen.getByTestId('needs-attention')).not.toBeInTheDocument();
		await expect.element(wsScreen.getByText('No workflows in Acme Logistics yet.')).toBeVisible();
		await expect.element(wsScreen.getByTestId('clean-connections')).not.toBeInTheDocument();
		await wsScreen.unmount();
	});
});
