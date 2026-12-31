import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi } from '#lib/api/client.js';
import type { Dimension, GroupsResponse, Rollup, Space, SpaceOverview } from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import CutView from './CutView.svelte';
import GroupedView from './GroupedView.svelte';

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

function makeRollup(spaceId: string, cut?: string): Rollup {
	return {
		scope: cut ? { spaceId, cut } : { spaceId },
		runsToday: 3,
		failing: 0,
		waiting: 0,
		running: 0,
		handoffsToday: 0,
		workflows: 2,
		connections: 1,
		spaces: 1,
		series24h: new Array<number>(24).fill(0),
		handsWorkTo: [],
		status: { tone: 'ok', text: 'All running' }
	};
}

describe('GroupedView, GroupRowItem & CutView (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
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

	it('GroupedView at top level links rows to /s/<slug>, provides Overview toggle, renders header/actions/attention, and uses row click without after:inset-0', async () => {
		const groupsData: GroupsResponse = {
			dimension: DIMENSIONS[1],
			rows: [
				{
					value: SPACES[2],
					label: 'DACH',
					note: null,
					rollup: makeRollup('sp_dach'),
					children: []
				}
			]
		};
		const overviewData: SpaceOverview = {
			scope: { spaceId: 'sp_top' },
			rollup: makeRollup('sp_top'),
			children: [],
			attention: [
				{
					kind: 'failure',
					at: '2026-11-27T10:00:00Z',
					runId: 'run_1',
					workflowId: 'wf_1',
					workflowName: 'Lead Sync',
					spacePath: 'Marketing',
					text: 'Failed at step 1'
				}
			],
			workflows: [],
			connections: []
		};
		vi.spyOn(core, 'groups').mockResolvedValue({ data: groupsData, cursor: '1' });
		vi.spyOn(core, 'overview').mockResolvedValue({ data: overviewData, cursor: '1' });
		vi.spyOn(core, 'rollup').mockResolvedValue({
			data: { self: makeRollup('sp_dach'), children: [] },
			cursor: '1'
		});

		const screen = await render(GroupedView, { spaceId: 'sp_top' });
		await expect.element(screen.getByTestId('space-heading')).toHaveTextContent('Acme Logistics');
		await expect
			.element(screen.getByTestId('space-line'))
			.toHaveTextContent('1 space · 2 workflows');
		await expect.element(screen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(screen.getByTestId('new-space')).toBeVisible();
		await expect.element(screen.getByTestId('new-workflow')).toBeVisible();

		const link = screen.getByRole('link', { name: 'DACH' });
		await expect.element(link).toHaveAttribute('href', '/s/dach');
		expect(link.element().className).not.toContain('after:inset-0');

		// Clicking another cell in the row navigates cleanly via row onclick
		const row = screen.getByTestId('group-row').element();
		row.querySelectorAll('td')[2].click();
		expect(mockGoto).toHaveBeenCalledWith('/s/dach');

		// Overview toggle navigates back to /
		await screen.getByRole('radio', { name: 'Overview' }).click();
		expect(mockGoto).toHaveBeenCalledWith('/');
		await screen.unmount();
	});

	it('CutView renders Needs attention, Connections, focusable table, and empty state', async () => {
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt', cut: 'sp_dach' },
				rollup: makeRollup('sp_mkt', 'sp_dach'),
				children: [],
				attention: [
					{
						kind: 'decision',
						at: '2026-11-27T10:00:00Z',
						decisionId: 'dec_1',
						question: 'Send DACH campaign?',
						spacePath: 'Marketing'
					}
				],
				workflows: [],
				connections: [
					{
						id: 'cn_dach',
						title: 'Salesforce DE',
						app: 'Salesforce',
						spaceId: 'sp_mkt',
						spacePath: 'Marketing',
						tags: ['sp_dach'],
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
			cursor: '1'
		});

		const screen = await render(CutView, { scope: { spaceId: 'sp_mkt', cut: 'sp_dach' } });
		await expect.element(screen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(screen.getByTestId('cut-connections')).toBeVisible();
		await expect
			.element(screen.getByRole('link', { name: 'Confirm…' }))
			.toHaveAttribute('href', '/connections/cn_dach');
		await screen.unmount();

		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt', cut: 'sp_dach' },
				rollup: { ...makeRollup('sp_mkt', 'sp_dach'), workflows: 0, runsToday: 0 },
				children: [],
				attention: [],
				workflows: [],
				connections: []
			},
			cursor: '2'
		});
		const emptyScreen = await render(CutView, { scope: { spaceId: 'sp_mkt', cut: 'sp_dach' } });
		await expect
			.element(emptyScreen.getByTestId('cut-empty'))
			.toHaveTextContent('Nothing is tagged both Marketing and DACH yet.');
		await emptyScreen.unmount();
	});

	it('CutView prunes workflow.deleted (and attention failure) and connection.deleted live (P1-6)', async () => {
		vi.spyOn(core, 'overview').mockResolvedValue({
			data: {
				scope: { spaceId: 'sp_mkt', cut: 'sp_dach' },
				rollup: makeRollup('sp_mkt', 'sp_dach'),
				children: [],
				attention: [
					{
						kind: 'failure',
						at: '2026-11-27T10:00:00Z',
						runId: 'run_f1',
						workflowId: 'wf_dach',
						workflowName: 'DACH Sync',
						spacePath: 'Marketing',
						text: 'Failed'
					}
				],
				workflows: [
					{
						id: 'wf_dach',
						name: 'DACH Sync',
						spaceId: 'sp_mkt',
						spacePath: 'Marketing',
						tags: ['sp_dach'],
						shares: [],
						owner: null,
						start: null,
						stepCount: 1,
						needsConnection: null,
						samplesReceived: 0,
						lastRun: null,
						latestFailedRunId: 'run_f1',
						status: { tone: 'failed', text: 'Failed' },
						needsAttention: true,
						runsToday: 0,
						updated: '2026-11-27T00:00:00Z'
					}
				],
				connections: [
					{
						id: 'cn_dach',
						title: 'Salesforce DE',
						app: 'Salesforce',
						spaceId: 'sp_mkt',
						spacePath: 'Marketing',
						tags: ['sp_dach'],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'API key',
						health: { tone: 'ok', text: 'Working' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				]
			},
			cursor: '1'
		});

		const screen = await render(CutView, { scope: { spaceId: 'sp_mkt', cut: 'sp_dach' } });
		await expect.element(screen.getByTestId('needs-attention')).toBeVisible();
		await expect.element(screen.getByTestId('cut-table')).toBeVisible();
		await expect.element(screen.getByTestId('cut-connections')).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T10:01:00Z',
			topics: ['contents-deep:sp_mkt~sp_dach'],
			type: 'workflow.deleted',
			data: { workflowId: 'wf_dach' }
		});
		liveClient.manager.handleEvent({
			cursor: '3',
			at: '2026-11-27T10:02:00Z',
			topics: ['contents-deep:sp_mkt~sp_dach'],
			type: 'connection.deleted',
			data: { connectionId: 'cn_dach' }
		});

		await expect.element(screen.getByTestId('cut-empty')).toBeVisible();
		await expect.element(screen.getByTestId('needs-attention')).not.toBeInTheDocument();
		await screen.unmount();
	});
});
