import { userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core, live as liveApi, management } from '#lib/api/client.js';
import type { Dimension, SearchResponse, Space } from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { notices, notify } from '#lib/app/notices.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { emitWaitingOptimistic, emitWaitingOptimisticSettled } from '#lib/domain/decisions.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient, liveState } from '#lib/live/use-live.svelte.js';
import CommandMenu from './CommandMenu.svelte';
import CreateSpaceDialog from './CreateSpaceDialog.svelte';
import Notices from './Notices.svelte';
import ProfileMenu from './ProfileMenu.svelte';
import { openNewSpace, setPage, shell } from './shell.svelte.js';
import TopBar from './TopBar.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageUrl = { current: new URL('http://localhost/') };

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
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
		id: 'sp_emea',
		name: 'EMEA',
		slug: 'emea',
		parentId: 'sp_top',
		dimensionId: 'dim_reg',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 'sp_dach',
		name: 'DACH',
		slug: 'dach',
		parentId: 'sp_emea',
		dimensionId: 'dim_reg',
		path: [
			{ id: 'sp_top', name: 'Acme', slug: 'acme' },
			{ id: 'sp_emea', name: 'EMEA', slug: 'emea' }
		],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

describe('Shell components (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockPageUrl.current = new URL('http://localhost/');
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada Lovelace',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		session.tenant = 'org_acme';
		app.workspace = {
			tenantId: 'org_acme',
			name: 'Acme Logistics',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'runtara.local',
			me: { id: 'u1', name: 'Ada Lovelace', initials: 'AL', teamIds: [] }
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
		liveState.connection = 'live';
		shell.commandOpen = false;
		shell.newSpace = { open: false, parentId: null };
		setPage({ scope: { spaceId: 'sp_top' } });
		notices.splice(0, notices.length);
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('ProfileMenu renders Settings link, workspace name, non-tabbable backdrop, focus move & Escape restore', async () => {
		const screen = await render(ProfileMenu);
		const avatar = screen.getByTestId('avatar');
		await avatar.click();

		const menu = screen.getByTestId('profile-menu');
		await expect.element(menu).toBeVisible();
		await expect.element(screen.getByText('Acme Logistics · Owner')).toBeVisible();
		const settingsLink = screen.getByTestId('settings-link');
		await expect.element(settingsLink).toHaveAttribute('role', 'menuitem');
		await expect.element(settingsLink).toHaveAttribute('href', '/settings');
		await expect.poll(() => document.activeElement === settingsLink.element()).toBe(true);
		// Help & docs (SYN-970): the documentation, in a new tab.
		const help = screen.getByTestId('help-link');
		await expect.element(help).toHaveAttribute('role', 'menuitem');
		await expect.element(help).toHaveAttribute('target', '_blank');
		await expect.element(help).toHaveTextContent('Help & docs');

		const backdrop = screen.getByRole('button', { name: 'Close the menu' });
		await expect.element(backdrop).toHaveAttribute('tabindex', '-1');

		await userEvent.keyboard('{Escape}');
		await expect.element(menu).not.toBeInTheDocument();
		expect(document.activeElement).toBe(avatar.element());
		await screen.unmount();
	});

	it('TopBar orders Reconnecting after Waiting pill, preserves tab on cut ×, and keeps sole aria-current', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 2, team: 1 } },
			cursor: '1'
		});
		liveState.connection = 'reconnecting';
		mockPageUrl.current = new URL('http://localhost/s/marketing/activity?region=dach&show=failed');
		setPage({
			scope: { spaceId: 'sp_mkt', cut: 'sp_dach' },
			tab: 'activity',
			groupHref: null
		});

		const screen = await render(TopBar);
		await expect.element(screen.getByTestId('waiting-pill')).toBeVisible();
		await expect.element(screen.getByTestId('reconnecting')).toBeVisible();

		const waitingBox = screen.getByTestId('waiting-pill').element().getBoundingClientRect();
		const reconnBox = screen.getByTestId('reconnecting').element().getBoundingClientRect();
		expect(waitingBox.right).toBeLessThanOrEqual(reconnBox.left + 1);

		const stepOut = screen.getByRole('link', { name: 'Step out of DACH' });
		await expect.element(stepOut).toHaveAttribute('href', '/s/marketing/activity?show=failed');

		const currentLinks = screen.container.querySelectorAll('nav [aria-current="page"]');
		expect(currentLinks).toHaveLength(1);
		expect(currentLinks[0].textContent?.trim()).toBe('Marketing · DACH');

		setPage({ plain: [{ label: 'Settings', href: '/settings' }, { label: 'Team' }] });
		await expect.poll(() => screen.container.querySelectorAll('nav ol li').length).toBe(3);
		const plainCurrent = screen.container.querySelectorAll('nav [aria-current="page"]');
		expect(plainCurrent).toHaveLength(1);
		expect(plainCurrent[0].textContent?.trim()).toBe('Team');
		await screen.unmount();
	});

	it('CommandMenu has Cancel, Waiting on me for team-only, arrow/enter nav, empty state & reset on close', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 3 } },
			cursor: '1'
		});
		const searchSpy = vi.spyOn(core, 'search').mockResolvedValue({
			data: { spaces: [], workflows: [], runs: [] },
			cursor: '1'
		});

		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		await expect.element(screen.getByTestId('jump-cancel')).toBeVisible();
		await expect.element(screen.getByRole('button', { name: /Waiting on me/i })).toBeVisible();
		await expect.element(screen.getByText('My teams · 3')).toBeVisible();

		const input = screen.getByTestId('jump-input');
		await input.fill('nonexistent-xyz');
		await expect.poll(() => searchSpy.mock.calls.length).toBe(1);
		await expect.element(screen.getByTestId('jump-empty')).toBeVisible();

		await userEvent.keyboard('{Escape}');
		expect(shell.commandOpen).toBe(false);

		shell.commandOpen = true;
		await expect.element(input).toHaveValue('');
		await userEvent.keyboard('{ArrowDown}{ArrowDown}{Enter}');
		expect(mockGoto).toHaveBeenCalledWith('/waiting?team=1');
		await screen.unmount();
	});

	it('CommandMenu: Enter opens the first result, runs read by label, people are found, a capped list says so', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [{ id: 'u_elena', name: 'Elena Marsh', email: 'elena@acme.example', role: 'owner' }],
			invitations: []
		} as unknown as Awaited<ReturnType<typeof management.people>>);
		const run = {
			id: '0f010ca0-6e63-45fb-9e74-bd6340c3a374',
			workflowId: 'wf_1',
			workflowName: 'Reconcile payments',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'manual',
			startedAt: new Date(Date.now() - 5 * 60_000).toISOString(),
			durationMs: 10,
			status: 'failed',
			statusText: 'Failed',
			decisionId: null,
			runLabel: 'Coastal Yard'
		} as SearchResponse['runs'][number];
		vi.spyOn(core, 'search').mockImplementation((query: string) =>
			Promise.resolve({
				data:
					query.trim() === 'many'
						? {
								spaces: Array.from({ length: 8 }, (_, i) => ({ ...SPACES[1], id: `s${i}` })),
								workflows: [],
								runs: []
							}
						: query.trim() === 'plain'
							? {
									spaces: [],
									workflows: [],
									runs: [
										{
											...run,
											id: '11f5db98-0000-4000-8000-000000000000',
											status: 'completed',
											statusText: null,
											runLabel: null
										} as unknown as SearchResponse['runs'][number]
									]
								}
							: { spaces: [SPACES[1]], workflows: [], runs: [run] },
				cursor: '1'
			})
		);
		// People are read once per workspace: a workspace of its own reads the mocked list.
		const tenantBefore = session.tenant;
		session.tenant = 'cmd-people';
		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		const input = screen.getByTestId('jump-input');
		await input.fill('elena');
		await expect.element(screen.getByText('Elena Marsh')).toBeVisible();
		await input.fill('mark');
		await expect.element(screen.getByText('Coastal Yard')).toBeVisible();
		await expect.element(screen.getByText(/Reconcile payments · Failed · 5 min ago/)).toBeVisible();
		await input.fill('plain');
		await expect
			.element(screen.getByText(/Reconcile payments · Finished · 5 min ago/))
			.toBeVisible();
		await expect.element(screen.getByText('By hand')).toBeVisible();
		expect(screen.container.textContent).not.toContain('null');
		expect(screen.container.textContent).not.toContain('11f5db98');
		await input.fill('mark');
		await expect.element(screen.getByText('Coastal Yard')).toBeVisible();
		await userEvent.keyboard('{Enter}');
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing');
		shell.commandOpen = true;
		await input.fill('many');
		await expect.element(screen.getByTestId('jump-capped')).toBeVisible();
		await screen.unmount();
		session.tenant = tenantBefore;
	});

	it('CommandMenu offers New workflow, Connect, Activity, Library and Settings, scoped to the space you are in', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'search').mockResolvedValue({
			data: { spaces: [], workflows: [], runs: [] },
			cursor: '1'
		});
		setPage({ scope: { spaceId: 'sp_mkt' } });
		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		for (const name of [/New workflow…/, /Connect an app…/, /^Activity/, /^Library/, /^Settings/]) {
			await expect.element(screen.getByRole('button', { name })).toBeVisible();
		}
		await screen.getByRole('button', { name: /New workflow…/ }).click();
		expect(mockGoto).toHaveBeenCalledWith('/new?space=sp_mkt');

		shell.commandOpen = true;
		await screen.getByRole('button', { name: /^Activity/ }).click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/activity');

		// Typing narrows the places; with no search hits, Enter takes the place.
		shell.commandOpen = true;
		const input = screen.getByTestId('jump-input');
		await input.fill('settings');
		await expect.element(screen.getByRole('button', { name: /^Settings/ })).toBeVisible();
		await expect.element(screen.getByRole('button', { name: /^Library/ })).not.toBeInTheDocument();
		await userEvent.keyboard('{Enter}');
		expect(mockGoto).toHaveBeenCalledWith('/settings');
		await screen.unmount();
	});

	it('CommandMenu finds connections by name across the workspace (SYN-969)', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		const conn = vi.spyOn(core, 'connections');
		vi.spyOn(core, 'search').mockResolvedValue({
			data: {
				spaces: [],
				workflows: [],
				runs: [],
				connections: [
					{
						id: 'cn_orders',
						title: 'Orders API Sandbox',
						app: 'HTTP Bearer Token',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'Key sealed',
						health: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				]
			},
			cursor: '1'
		});
		setPage({ scope: { spaceId: 'sp_mkt' } });
		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		await screen.getByTestId('jump-input').fill('Orders');
		const row = screen.getByRole('button', { name: /Orders API Sandbox/ });
		await expect.element(row).toBeVisible();
		expect(row.element().textContent?.replace(/\s+/g, ' ')).toContain(
			'· Connection · HTTP Bearer Token'
		);
		// The search answers connections itself: no second request (SYN-969).
		expect(conn).not.toHaveBeenCalled();
		await row.click();
		expect(mockGoto).toHaveBeenCalledWith('/connections/cn_orders');
		await screen.unmount();
	});

	it('CommandMenu ignores a slow core.search() resolving after Cancel or Escape reset', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		const resolvers: Array<(v: { data: SearchResponse; cursor: string }) => void> = [];
		const searchSpy = vi.spyOn(core, 'search').mockImplementation(
			() =>
				new Promise((resolve) => {
					resolvers.push(resolve);
				})
		);

		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		const input = screen.getByTestId('jump-input');

		// Case 1: Cancel while search is in flight, resolve before reopen
		await input.fill('marketing');
		await expect.poll(() => searchSpy.mock.calls.length).toBe(1);
		await screen.getByTestId('jump-cancel').click();
		expect(shell.commandOpen).toBe(false);

		resolvers[0]({ data: { spaces: [SPACES[1]], workflows: [], runs: [] }, cursor: '1' });
		await new Promise((r) => setTimeout(r, 20));

		shell.commandOpen = true;
		await expect.element(input).toHaveValue('');
		await expect.element(screen.getByText('Marketing')).not.toBeInTheDocument();

		// Case 2: Escape while search is in flight, reopen, then resolve late
		await input.fill('marketing');
		await expect.poll(() => searchSpy.mock.calls.length).toBe(2);
		await userEvent.keyboard('{Escape}');
		expect(shell.commandOpen).toBe(false);

		shell.commandOpen = true;
		await expect.element(input).toHaveValue('');
		resolvers[1]({ data: { spaces: [SPACES[1]], workflows: [], runs: [] }, cursor: '2' });
		await new Promise((r) => setTimeout(r, 20));

		await expect.element(input).toHaveValue('');
		await expect.element(screen.getByText('Marketing')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('CommandMenu ignores a slow earlier core.search() resolving after a newer fast search', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		let resolveSlow!: (v: { data: SearchResponse; cursor: string }) => void;
		const searchSpy = vi.spyOn(core, 'search').mockImplementation((query: string) => {
			if (query.trim() === 'marketing') {
				return new Promise((resolve) => {
					resolveSlow = resolve;
				});
			}
			return Promise.resolve({
				data: { spaces: [], workflows: [], runs: [] },
				cursor: '2'
			});
		});

		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		const input = screen.getByTestId('jump-input');

		await input.fill('marketing');
		await expect.poll(() => searchSpy.mock.calls.length).toBe(1);

		await input.fill('zzznomatch');
		await expect.poll(() => searchSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('jump-empty')).toBeVisible();
		await expect
			.element(screen.getByTestId('jump-empty'))
			.toHaveTextContent('Nothing matches “zzznomatch”.');

		// Slow earlier 'marketing' promise resolves after the newer 'zzznomatch' search finished
		resolveSlow({ data: { spaces: [SPACES[1]], workflows: [], runs: [] }, cursor: '1' });
		await new Promise((r) => setTimeout(r, 20));

		await expect.element(input).toHaveValue('zzznomatch');
		await expect.element(screen.getByTestId('jump-empty')).toBeVisible();
		await expect.element(screen.getByText('Marketing')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('CreateSpaceDialog includes 2nd-dimension spaces and offers actionable cross-dimension tag button without nested forms', async () => {
		openNewSpace('sp_emea');
		const screen = await render(CreateSpaceDialog);

		const select = screen.getByTestId('space-parent').element() as HTMLSelectElement;
		expect(select.value).toBe('sp_emea');
		const optionTexts = [...select.options].map((o) => o.text);
		expect(optionTexts).toContain('EMEA');
		expect(optionTexts).toContain('EMEA › DACH');
		expect(screen.container.querySelectorAll('form form')).toHaveLength(0);

		// Open inside Marketing and type 'DACH' -> cross-dimension clash warning + Tag instead button
		shell.newSpace = { open: false, parentId: null };
		openNewSpace('sp_mkt');
		await expect
			.poll(() => (screen.getByTestId('space-parent').element() as HTMLSelectElement).value)
			.toBe('sp_mkt');
		await screen.getByTestId('space-name').fill('DACH');
		await expect
			.element(screen.getByTestId('space-check'))
			.toHaveTextContent(
				'DACH is already a region. Tag work with it instead of making a space for it.'
			);
		const tagInstead = screen.getByTestId('tag-instead');
		await expect.element(tagInstead).toHaveTextContent("Tag Marketing's work with DACH instead");
		await tagInstead.click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing?region=dach');
		await screen.unmount();
	});

	it('Notices avoids nested live regions and gives dismiss button a >=24px target', async () => {
		notify({ tone: 'error', title: 'Failed to save', text: 'Try again.' });
		const screen = await render(Notices);
		const container = screen.container.firstElementChild!;
		expect(container.hasAttribute('aria-live')).toBe(false);
		const notice = screen.getByTestId('notice');
		await expect.element(notice).toHaveAttribute('role', 'alert');
		const dismissBox = screen
			.getByRole('button', { name: 'Dismiss' })
			.element()
			.getBoundingClientRect();
		expect(dismissBox.width).toBeGreaterThanOrEqual(24);
		expect(dismissBox.height).toBeGreaterThanOrEqual(24);
		await screen.unmount();
	});

	it('TopBar updates waiting-count optimistically during 5s bulk Undo, hides at 0, restores on (0,0), and refreshes on settle when offline (A5)', async () => {
		let serverMe = 3;
		const decisionsSpy = vi.spyOn(core, 'decisions').mockImplementation(() =>
			Promise.resolve({
				data: { items: [], counts: { me: serverMe, team: 0 } },
				cursor: '1'
			})
		);

		const screen = await render(TopBar);
		await expect.element(screen.getByTestId('waiting-count')).toHaveTextContent('3');

		// Optimistic drop during 5s bulk Undo window
		emitWaitingOptimistic(-2, 0);
		await expect.element(screen.getByTestId('waiting-count')).toHaveTextContent('1');

		// Undo restores original count
		emitWaitingOptimistic(0, 0);
		await expect.element(screen.getByTestId('waiting-count')).toHaveTextContent('3');

		// Dropping to 0 hides the pill; a quiet Waiting link keeps the way there
		emitWaitingOptimistic(-3, 0);
		await expect.element(screen.getByTestId('waiting-pill')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('waiting-link')).toHaveAttribute('href', '/waiting');

		// Settling when connection !== 'live' clears delta and refreshes from core.decisions
		liveState.connection = 'reconnecting';
		serverMe = 1;
		const callsBeforeSettle = decisionsSpy.mock.calls.length;
		emitWaitingOptimisticSettled();
		await expect.poll(() => decisionsSpy.mock.calls.length).toBeGreaterThan(callsBeforeSettle);
		await expect.element(screen.getByTestId('waiting-count')).toHaveTextContent('1');
		await screen.unmount();
	});

	it('CommandMenu keeps New space… at identical vertical coordinates when async Waiting on me resolves', async () => {
		let resolveDecisions!: (v: {
			data: { items: never[]; counts: { me: number; team: number } };
			cursor: string;
		}) => void;
		vi.spyOn(core, 'decisions').mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveDecisions = resolve;
				})
		);

		shell.commandOpen = true;
		shell.newSpace = { open: false, parentId: null };
		const screen = await render(CommandMenu);
		const newSpaceBtn = screen.getByRole('button', { name: /New space…/ });
		await expect.element(newSpaceBtn).toBeVisible();
		const topBefore = newSpaceBtn.element().getBoundingClientRect().top;

		resolveDecisions({ data: { items: [], counts: { me: 3, team: 0 } }, cursor: '1' });
		await expect.element(screen.getByRole('button', { name: /Waiting on me/i })).toBeVisible();
		await expect.element(screen.getByText('Me · 3')).toBeVisible();

		const topAfter = newSpaceBtn.element().getBoundingClientRect().top;
		expect(Math.abs(topAfter - topBefore)).toBeLessThanOrEqual(0.5);

		await newSpaceBtn.click();
		expect(shell.newSpace.open).toBe(true);
		await screen.unmount();
	});

	it('CommandMenu syncs waiting counts optimistically during 5s bulk Undo and reconciles on settle', async () => {
		let serverCounts = { me: 3, team: 1 };
		const decisionsSpy = vi.spyOn(core, 'decisions').mockImplementation(() =>
			Promise.resolve({
				data: { items: [], counts: serverCounts },
				cursor: '1'
			})
		);

		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		await expect.element(screen.getByRole('button', { name: /Waiting on me/i })).toBeVisible();
		await expect.element(screen.getByText('Me · 3')).toBeVisible();

		// Bulk dismiss drops me count by 3 -> CommandMenu switches to "My teams · 1" and /waiting?team=1
		emitWaitingOptimistic(-3, 0);
		await expect.element(screen.getByText('My teams · 1')).toBeVisible();
		await screen.getByRole('button', { name: /Waiting on me/i }).click();
		expect(mockGoto).toHaveBeenCalledWith('/waiting?team=1');

		// Reopen while Undo window is still active (if undone via (0,0), reverts to Me · 3)
		shell.commandOpen = true;
		emitWaitingOptimistic(0, 0);
		await expect.element(screen.getByText('Me · 3')).toBeVisible();

		// Optimistic drop again, then settle offline -> refreshes from serverCounts
		emitWaitingOptimistic(-3, 0);
		await expect.element(screen.getByText('My teams · 1')).toBeVisible();
		liveState.connection = 'reconnecting';
		serverCounts = { me: 0, team: 2 };
		const callsBeforeSettle = decisionsSpy.mock.calls.length;
		emitWaitingOptimisticSettled();
		await expect.poll(() => decisionsSpy.mock.calls.length).toBeGreaterThan(callsBeforeSettle);
		await expect.element(screen.getByText('My teams · 2')).toBeVisible();
		await screen.unmount();
	});

	it('CommandMenu matches Waiting on me when searching for approvals or inbox (SYN-968, SYN-969)', async () => {
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [], counts: { me: 0, team: 0 } },
			cursor: '1'
		});
		vi.spyOn(core, 'search').mockResolvedValue({
			data: { spaces: [], workflows: [], runs: [] },
			cursor: '1'
		});

		shell.commandOpen = true;
		const screen = await render(CommandMenu);
		const input = screen.getByTestId('jump-input');
		await input.fill('approvals');
		await expect.element(screen.getByRole('button', { name: /Waiting on me/i })).toBeVisible();
		await screen.getByRole('button', { name: /Waiting on me/i }).click();
		expect(mockGoto).toHaveBeenCalledWith('/waiting');
		await screen.unmount();
	});
});
