import { userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi, type LibraryQuery } from '#lib/api/client.js';
import type {
	ConnectionSummary,
	Dimension,
	Page,
	RunQueryRequest,
	RunQueryResult,
	SchemaField,
	Space,
	WorkflowState,
	WorkflowSummary
} from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import LibraryView from './LibraryView.svelte';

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

/** The size the records loader scans workflows with (record-stores.ts). */
const SCAN = 500;

function emptyPage<T>() {
	return {
		content: [] as T[],
		number: 0,
		size: 50,
		totalElements: 0,
		totalPages: 0,
		first: true,
		last: true,
		numberOfElements: 0
	};
}

function pageOf<T>(content: T[], totalElements = content.length): Page<T> {
	return { ...emptyPage<T>(), content, totalElements, numberOfElements: content.length };
}

function wf(id: string, name: string, spacePath = 'Marketing'): WorkflowSummary {
	return {
		id,
		name,
		spaceId: 'sp_mkt',
		spacePath,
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
	};
}

function stateOf(workflowId: string, schema: Record<string, Partial<SchemaField>>): WorkflowState {
	const stateSchema: Record<string, SchemaField> = {};
	for (const [k, f] of Object.entries(schema)) stateSchema[k] = { type: 'string', ...f };
	return { workflowId, slug: null, name: null, description: null, stateSchema };
}

/** core.queryRuns answering a record count (and last update) per workflow. */
function mockRecordCounts(byWorkflow: Record<string, { total: number; updatedAt?: string }>) {
	return vi.spyOn(core, 'queryRuns').mockImplementation((req: RunQueryRequest) => {
		const c = byWorkflow[req.workflow] ?? { total: 0 };
		const data: RunQueryResult = {
			columns: ['updatedAt'],
			rows: c.updatedAt ? [[c.updatedAt]] : [],
			total: c.total,
			hasMore: false
		};
		return Promise.resolve({ data, cursor: '1' });
	});
}

/**
 * core.workflows serving the Workflows list (`list`) and the records scan (size 500, `scan`,
 * narrowed by `q` on the name like the server).
 */
function mockWorkflows(list: WorkflowSummary[], scan: WorkflowSummary[] = list) {
	return vi.spyOn(core, 'workflows').mockImplementation((q: LibraryQuery) => {
		if (q?.size === SCAN) {
			const needle = q.q?.toLowerCase();
			const hits = needle ? scan.filter((w) => w.name.toLowerCase().includes(needle)) : scan;
			return Promise.resolve({ data: pageOf(hits), cursor: '1' });
		}
		if (q?.size === 1) return Promise.resolve({ data: pageOf([], list.length), cursor: '1' });
		return Promise.resolve({ data: pageOf(list), cursor: '1' });
	});
}

function rowNames(screen: { container: HTMLElement }) {
	return [...screen.container.querySelectorAll('[data-testid="library-row"]')].map((r) =>
		r.getAttribute('data-name')
	);
}

describe('LibraryView (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		localStorage.clear();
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
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		// Records default to none: no workflow declares state.
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: [], cursor: '1' });
		mockRecordCounts({});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(() => {
		vi.useRealTimers();
		localStorage.clear();
		liveClient.stop();
	});

	it('preserves Everything inside & CTAs, implements tablist ArrowRight/aria-controls, and maps kind=tables to Records', async () => {
		mockWorkflows([wf('wf_1', 'Campaign Flow')]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt', cut: 'sp_dach' },
			kind: 'workflows'
		});

		await expect.element(screen.getByTestId('library-table')).toBeVisible();

		// Primary CTA preserves cut
		await expect
			.element(screen.getByRole('link', { name: 'New workflow' }))
			.toHaveAttribute('href', '/new?space=sp_mkt&cut=sp_dach');

		// Scrollable table region is focusable
		await expect
			.element(screen.getByRole('region', { name: 'Workflows' }))
			.toHaveAttribute('tabindex', '0');

		// Tablist roving tabindex, aria-controls, tabpanel, and ArrowRight
		const wfTab = screen.getByTestId('kind-workflows');
		const connTab = screen.getByTestId('kind-connections');
		await expect.element(wfTab).toHaveAttribute('tabindex', '0');
		await expect.element(wfTab).toHaveAttribute('aria-controls', 'library-panel');
		await expect.element(connTab).toHaveAttribute('tabindex', '-1');
		await expect.element(screen.getByRole('tabpanel')).toHaveAttribute('id', 'library-panel');

		(wfTab.element() as HTMLButtonElement).focus();
		await userEvent.keyboard('{ArrowRight}');
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/library/connections?cut=sp_dach', {
			reset: false
		});
		expect(document.activeElement).toBe(connTab.element());

		// An old kind=tables link lands on Records.
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'tables' });
		await expect
			.element(screen.getByTestId('kind-records'))
			.toHaveAttribute('aria-selected', 'true');
		await expect
			.element(screen.getByTestId('kind-workflows'))
			.toHaveAttribute('aria-selected', 'false');
		await expect
			.poll(() => screen.getByTestId('library-empty').element().textContent)
			.toMatch(/^No records here yet\. A record is what a workflow remembers about one thing/);
		await expect
			.element(screen.getByTestId('library-search'))
			.toHaveAttribute('placeholder', 'Search records');
		await screen.unmount();
	});

	it('does not crash when switching tabs synchronously while Connections/Records fetches are pending or failing (A3)', async () => {
		const wfRow: WorkflowSummary = {
			...wf('wf_1', 'Campaign Flow'),
			start: { id: 'st_1', type: 'schedule', label: 'Daily 08:00', address: null },
			stepCount: 2,
			runsToday: 3
		};
		const leadsWf = wf('wf_leads', 'Leads');
		const connRow: ConnectionSummary = {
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
			health: { tone: 'ok', text: 'Healthy' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		};

		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [stateOf('wf_leads', { email: { label: 'Email' } })],
			cursor: '1'
		});
		mockRecordCounts({ wf_leads: { total: 12 } });
		// The records scan answers at once for the tab count, then hangs once Records is opened.
		let holdScan = false;
		let resolveScan: ((v: { data: Page<WorkflowSummary>; cursor: string }) => void) | undefined;
		vi.spyOn(core, 'workflows').mockImplementation((q) => {
			if (q?.size === SCAN) {
				if (!holdScan) return Promise.resolve({ data: pageOf([wfRow, leadsWf]), cursor: '1' });
				return new Promise((resolve) => {
					resolveScan = resolve;
				});
			}
			return Promise.resolve({ data: pageOf([wfRow]), cursor: '1' });
		});
		let rejectConnections: ((err: Error) => void) | undefined;
		let resolveConnections:
			((v: { data: Page<ConnectionSummary>; cursor: string }) => void) | undefined;
		vi.spyOn(core, 'connections').mockImplementation((q) => {
			if (q?.size === 1) {
				return Promise.resolve({ data: emptyPage<ConnectionSummary>(), cursor: '1' });
			}
			return new Promise((resolve, reject) => {
				resolveConnections = resolve;
				rejectConnections = reject;
			});
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect.element(screen.getByText('Campaign Flow')).toBeVisible();
		await expect.element(screen.getByTestId('kind-records')).toHaveTextContent('Records 1');

		// Press ArrowRight on Workflows tab -> triggers goto to connections; simulate synchronous SvelteKit kind prop update while core.connections is still pending
		(screen.getByTestId('kind-workflows').element() as HTMLButtonElement).focus();
		await userEvent.keyboard('{ArrowRight}');
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/library/connections', { reset: false });
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'connections' });
		await expect.element(screen.getByText('Campaign Flow')).not.toBeInTheDocument();

		// Reject connections -> LoadError shows cleanly, then switch to Records while pending -> zero crash and recovers on resolve
		await vi.waitFor(() => expect(rejectConnections).toBeDefined());
		rejectConnections!(new Error('network error'));
		await expect
			.element(screen.getByText('This list could not be loaded right now.'))
			.toBeVisible();

		holdScan = true;
		await screen.getByTestId('kind-records').click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/library/records', { reset: false });
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'records' });
		await vi.waitFor(() => expect(resolveScan).toBeDefined());
		resolveScan!({ data: pageOf([wfRow, leadsWf]), cursor: '2' });
		await expect.element(screen.getByRole('link', { name: 'Leads' })).toBeVisible();
		await expect.element(screen.getByTestId('record-count')).toHaveTextContent('12');

		// Switch back to Connections with a fresh resolved payload
		vi.spyOn(core, 'connections').mockResolvedValue({ data: pageOf([connRow]), cursor: '3' });
		await screen.getByTestId('kind-connections').click();
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'connections' });
		await expect.element(screen.getByRole('link', { name: 'HubSpot' })).toBeVisible();
		// Suppress unused var warning if first promise resolver isn't invoked after reject
		expect(resolveConnections).toBeDefined();
		await screen.unmount();
	});

	it('debounces search by 150ms and renders "Nothing here matches “...”" empty state', async () => {
		vi.useFakeTimers();
		const wfSpy = vi.spyOn(core, 'workflows').mockImplementation((q) => {
			if (q?.q === 'missing') {
				return Promise.resolve({ data: emptyPage<WorkflowSummary>(), cursor: '2' });
			}
			return Promise.resolve({ data: pageOf([wf('wf_1', 'Campaign Flow')]), cursor: '1' });
		});
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect.element(screen.getByText('Campaign Flow')).toBeVisible();
		wfSpy.mockClear();

		await screen.getByTestId('library-search').fill('missing');
		await vi.advanceTimersByTimeAsync(140);
		expect(wfSpy).not.toHaveBeenCalled();

		await vi.advanceTimersByTimeAsync(20);
		await expect.poll(() => wfSpy.mock.calls.length).toBe(1);
		expect(wfSpy).toHaveBeenCalledWith(expect.objectContaining({ q: 'missing' }));
		await expect
			.element(screen.getByTestId('library-empty'))
			.toHaveTextContent('Nothing here matches “missing”.');
		await screen.unmount();
	});

	it('applies Show (Needs attention) and Sort (A–Z) query params, and Records has no Show or create button', async () => {
		const wfSpy = vi.spyOn(core, 'workflows').mockResolvedValue({
			data: emptyPage<WorkflowSummary>(),
			cursor: '1'
		});
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect
			.element(screen.getByTestId('library-empty'))
			.toHaveTextContent('No workflows in Marketing yet.');
		// "Last run" is the default, and the server is asked for it by name.
		expect(wfSpy.mock.calls.at(-1)?.[0]?.sort).toBe('lastRun');

		wfSpy.mockClear();
		await screen.getByRole('radio', { name: 'Needs attention' }).click();
		await expect.poll(() => wfSpy.mock.calls.some((c) => c[0]?.flag === 'attention')).toBe(true);
		await expect
			.element(screen.getByTestId('library-empty'))
			.toHaveTextContent('No workflows like that in Marketing.');

		await screen.getByRole('radio', { name: 'A–Z' }).click();
		await expect
			.poll(() => wfSpy.mock.calls.some((c) => c[0]?.flag === 'attention' && c[0]?.sort === 'name'))
			.toBe(true);

		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'records' });
		await expect
			.poll(() => screen.getByTestId('library-empty').element().textContent)
			.toMatch(/^No records here yet\. A record is what a workflow remembers about one thing/);
		await expect
			.element(screen.getByRole('radio', { name: 'Needs attention' }))
			.not.toBeInTheDocument();
		await expect.element(screen.getByRole('radio', { name: 'Last updated' })).toBeChecked();
		await expect.element(screen.getByRole('radio', { name: 'A–Z' })).toBeVisible();
		await expect.element(screen.getByRole('radio', { name: 'Most records' })).toBeVisible();
		await expect
			.element(screen.getByRole('link', { name: 'New workflow' }))
			.not.toBeInTheDocument();
		await expect
			.element(screen.getByRole('link', { name: 'Connect an app' }))
			.not.toBeInTheDocument();
		await screen.unmount();
	});

	it('preserves Everything inside (deep) across tab switches while resetting flag, sort, q, and size', async () => {
		const deepWf = wf('wf_1', 'Deep Flow', 'Marketing › Paid');
		const storeWf = wf('wf_inv', 'Invoices', 'Marketing › Paid');
		const connRow: ConnectionSummary = {
			id: 'cn_1',
			title: 'Stripe',
			app: 'Stripe',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing › Paid',
			tags: [],
			shares: [],
			owner: null,
			usedBy: 1,
			credentials: 'API key',
			health: { tone: 'ok', text: 'Healthy' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		};

		const wfSpy = mockWorkflows([deepWf], [deepWf, storeWf]);
		const connSpy = vi.spyOn(core, 'connections').mockResolvedValue({
			data: pageOf([connRow]),
			cursor: '1'
		});
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [stateOf('wf_inv', { amount: { label: 'Amount' } })],
			cursor: '1'
		});
		mockRecordCounts({ wf_inv: { total: 4 } });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		const deepSwitch = screen.getByRole('switch', { name: 'Everything inside' });
		await expect.element(deepSwitch).toHaveAttribute('aria-checked', 'false');
		await expect.element(screen.getByText('Lives in')).not.toBeInTheDocument();

		await deepSwitch.click();
		await expect.element(deepSwitch).toHaveAttribute('aria-checked', 'true');
		await expect.element(screen.getByText('Lives in')).toBeVisible();
		await expect.element(screen.getByText('Marketing › Paid')).toBeVisible();
		await expect.poll(() => wfSpy.mock.calls.some((c) => c[0]?.deep === true)).toBe(true);

		// Change Show & Sort before switching tabs
		await screen.getByRole('radio', { name: 'Needs attention' }).click();
		await screen.getByRole('radio', { name: 'A–Z' }).click();

		connSpy.mockClear();
		await screen.getByTestId('kind-connections').click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/library/connections', { reset: false });
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'connections' });

		await expect.element(deepSwitch).toHaveAttribute('aria-checked', 'true');
		await expect.element(screen.getByText('Lives in')).toBeVisible();
		await expect
			.poll(() =>
				connSpy.mock.calls.some(
					(c) =>
						c[0]?.deep === true &&
						c[0]?.q === undefined &&
						c[0]?.flag === undefined &&
						c[0]?.sort === undefined &&
						c[0]?.size === 50
				)
			)
			.toBe(true);

		// Change Sort on Connections, then switch to Records: sort resets to Last updated.
		await screen.getByRole('radio', { name: 'A–Z' }).click();
		wfSpy.mockClear();
		await screen.getByTestId('kind-records').click();
		expect(mockGoto).toHaveBeenCalledWith('/s/marketing/library/records', { reset: false });
		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'records' });

		await expect.element(deepSwitch).toHaveAttribute('aria-checked', 'true');
		await expect.element(screen.getByText('Lives in')).toBeVisible();
		await expect.element(screen.getByRole('link', { name: 'Invoices' })).toBeVisible();
		await expect.element(screen.getByText('Marketing › Paid')).toBeVisible();
		await expect.element(screen.getByRole('radio', { name: 'Last updated' })).toBeChecked();
		await expect
			.poll(() =>
				wfSpy.mock.calls.some(
					(c) =>
						c[0]?.deep === true &&
						c[0]?.q === undefined &&
						c[0]?.flag === undefined &&
						c[0]?.sort === undefined &&
						c[0]?.page === 0 &&
						c[0]?.size === SCAN
				)
			)
			.toBe(true);
		await screen.unmount();
	});

	it('pins connections in no space above the top Library connections list, and hides them once Everything inside is off', async () => {
		const connection = (id: string, title: string, spaceId: string): ConnectionSummary => ({
			id,
			title,
			app: title,
			spaceId,
			spacePath: spaceId === 'sp_top' ? '' : 'Marketing',
			tags: [],
			shares: [],
			owner: null,
			usedBy: 2,
			credentials: 'API key',
			health: { tone: 'ok', text: 'Connected' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		});
		const root = connection('cn_root', 'Slack', 'sp_top');
		const inMkt = connection('cn_mkt', 'HubSpot', 'sp_mkt');
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		const conns = vi.spyOn(core, 'connections').mockImplementation((q: LibraryQuery) =>
			Promise.resolve({
				data: pageOf(q?.deep === false ? [root] : [root, inMkt]),
				cursor: '1'
			})
		);

		const screen = await render(LibraryView, { scope: { spaceId: 'sp_top' }, kind: 'connections' });
		const section = screen.getByTestId('loose-connections');
		await expect
			.element(section.getByRole('heading', { name: 'NOT IN A SPACE · 1' }))
			.toBeVisible();
		await expect
			.element(section.getByRole('link', { name: 'Slack' }))
			.toHaveAttribute('href', '/connections/cn_root');
		await expect.element(section.getByText('· Slack — used by 2 workflows')).toBeVisible();
		expect(conns).toHaveBeenCalledWith(
			expect.objectContaining({ spaceId: 'sp_top', deep: false, size: 200 })
		);

		// Listed once: the table below holds only the connections inside spaces.
		const table = screen.getByTestId('library-table');
		await expect.element(table.getByRole('link', { name: 'HubSpot' })).toBeVisible();
		await expect.element(table.getByRole('link', { name: 'Slack' })).not.toBeInTheDocument();
		await expect.element(screen.getByRole('heading', { name: 'IN SPACES · 1' })).toBeVisible();

		// A search shows one list again, with every match.
		await userEvent.fill(screen.getByTestId('library-search'), 'a');
		await expect.element(screen.getByTestId('loose-connections')).not.toBeInTheDocument();
		await expect.element(table.getByRole('link', { name: 'Slack' })).toBeVisible();
		await userEvent.clear(screen.getByTestId('library-search'));
		await expect.element(screen.getByTestId('loose-connections')).toBeVisible();

		await userEvent.click(screen.getByRole('switch', { name: 'Everything inside' }));
		await expect.element(screen.getByTestId('loose-connections')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('in-spaces-heading')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('shows no pinned connections in a space below the top', async () => {
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		const screen = await render(LibraryView, { scope: { spaceId: 'sp_mkt' }, kind: 'connections' });
		await expect.element(screen.getByTestId('library-empty')).toBeVisible();
		await expect.element(screen.getByTestId('loose-connections')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('renders Connections columns including usedBy, credentials, and health', async () => {
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: pageOf<ConnectionSummary>([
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
					credentials: 'OAuth2',
					health: { tone: 'ok', text: 'Connected' },
					needsAttention: false,
					status: 'ACTIVE',
					validUntil: null
				},
				{
					id: 'cn_2',
					title: 'Stripe',
					app: 'Stripe',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					tags: [],
					shares: [],
					owner: null,
					usedBy: 3,
					credentials: 'API key',
					health: { tone: 'failed', text: 'Expired' },
					needsAttention: true,
					status: 'INVALID_CREDENTIALS',
					validUntil: null
				}
			]),
			cursor: '1'
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'connections'
		});
		await expect
			.element(screen.getByRole('link', { name: 'HubSpot' }))
			.toHaveAttribute('href', '/connections/cn_1');
		await expect.element(screen.getByText('1 workflow')).toBeVisible();
		await expect.element(screen.getByText('OAuth2')).toBeVisible();
		await expect.element(screen.getByText('3 workflows')).toBeVisible();
		await expect.element(screen.getByText('API key')).toBeVisible();
		await expect.element(screen.getByRole('cell', { name: 'Expired' })).toBeVisible();
		await screen.unmount();
	});

	it('Records lists the workflows in scope that keep records (labelled runs, with or without state), with count, link, Saves and Last updated', async () => {
		const recentIso = new Date(Date.now() - 120_000).toISOString();
		const olderIso = new Date(Date.now() - 3_600_000).toISOString();
		const ran = (w: WorkflowSummary): WorkflowSummary => ({
			...w,
			lastRun: { id: `run_${w.id}`, at: olderIso, status: 'completed' }
		});
		const orders = wf('wf_orders', 'Orders');
		const leads = wf('wf_leads', 'Leads');
		const noState = wf('wf_plain', 'Plain Flow');
		const emptyState = wf('wf_empty', 'Empty Schema');
		const unlabelled = wf('wf_self', 'Self Keeper');
		// No declared state, but its runs carry labels: it keeps records too.
		const labelled = ran(wf('wf_recon', 'Reconcile'));
		// Ran, but never with a label: no records.
		const ranPlain = ran(wf('wf_ran', 'Ran Plain'));
		const all = [orders, leads, noState, emptyState, unlabelled, labelled, ranPlain];
		const wfSpy = mockWorkflows(all, all);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				stateOf('wf_orders', {
					customer: { label: 'Customer' },
					status: {},
					total: { type: 'number', label: 'Total' },
					shippedAt: {}
				}),
				stateOf('wf_leads', { email: { label: 'Email' } }),
				stateOf('wf_empty', {}),
				stateOf('wf_self', { counter: { type: 'integer' } }),
				// Declares state but lives outside this scope: not in core.workflows' answer.
				stateOf('wf_elsewhere', { id: {} })
			],
			cursor: '1'
		});
		const runsSpy = mockRecordCounts({
			wf_orders: { total: 240, updatedAt: recentIso },
			wf_leads: { total: 1 },
			wf_self: { total: 0 },
			wf_recon: { total: 2, updatedAt: olderIso },
			wf_ran: { total: 0 }
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'records'
		});

		await expect.element(screen.getByRole('region', { name: 'Records' })).toBeVisible();
		await expect.poll(() => rowNames(screen)).toEqual(['Orders', 'Reconcile', 'Leads']);
		await expect.element(screen.getByTestId('kind-records')).toHaveTextContent('Records 3');
		await expect.element(screen.getByTestId('kind-workflows')).toHaveTextContent('Workflows 7');

		await expect
			.element(screen.getByRole('link', { name: 'Orders' }))
			.toHaveAttribute('href', '/workflows/wf_orders/records');
		await expect
			.element(screen.getByRole('link', { name: 'Leads' }))
			.toHaveAttribute('href', '/workflows/wf_leads/records');
		const counts = screen.getByTestId('record-count');
		await expect.element(counts.nth(0)).toHaveTextContent('240');
		await expect.element(counts.nth(1)).toHaveTextContent('2');
		await expect.element(counts.nth(2)).toHaveTextContent('1');
		await expect.element(screen.getByText('Customer, Status, Total +1')).toBeVisible();
		await expect.element(screen.getByText('Email', { exact: true })).toBeVisible();
		await expect.element(screen.getByText('2 min ago')).toBeVisible();
		await expect.element(screen.getByText('—').first()).toBeVisible();
		await expect.element(screen.getByText('None yet')).not.toBeInTheDocument();
		await expect.element(screen.getByText('Lives in')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('show-more')).not.toBeInTheDocument();

		// Scope comes from core.workflows; counts from one latest-per-label query per workflow.
		expect(wfSpy).toHaveBeenCalledWith(
			expect.objectContaining({ spaceId: 'sp_mkt', page: 0, size: SCAN, flag: undefined })
		);
		const asked = new Set(runsSpy.mock.calls.map((c) => c[0].workflow));
		expect(asked).toEqual(new Set(['wf_orders', 'wf_leads', 'wf_self', 'wf_recon', 'wf_ran']));
		const ordersQuery = runsSpy.mock.calls.find((c) => c[0].workflow === 'wf_orders')?.[0].query;
		expect(ordersQuery).toMatchObject({ latestPerLabel: true, count: true });
		await screen.unmount();
	});

	it('Records sorts by Last updated, Most records, and A–Z', async () => {
		const alpha = wf('wf_a', 'Alpha');
		const bravo = wf('wf_b', 'Bravo');
		const charlie = wf('wf_c', 'Charlie');
		mockWorkflows([alpha, bravo, charlie]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: ['wf_a', 'wf_b', 'wf_c'].map((id) => stateOf(id, { name: {} })),
			cursor: '1'
		});
		mockRecordCounts({
			wf_a: { total: 5, updatedAt: '2026-11-01T00:00:00Z' },
			wf_b: { total: 50, updatedAt: '2026-10-01T00:00:00Z' },
			wf_c: { total: 2, updatedAt: '2026-11-20T00:00:00Z' }
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'records'
		});
		await expect.poll(() => rowNames(screen)).toEqual(['Charlie', 'Alpha', 'Bravo']);

		await screen.getByRole('radio', { name: 'Most records' }).click();
		await expect.poll(() => rowNames(screen)).toEqual(['Bravo', 'Alpha', 'Charlie']);

		await screen.getByRole('radio', { name: 'A–Z' }).click();
		await expect.poll(() => rowNames(screen)).toEqual(['Alpha', 'Bravo', 'Charlie']);
		await screen.unmount();
	});

	it('Records search narrows through the workflows query', async () => {
		const orders = wf('wf_orders', 'Orders');
		const leads = wf('wf_leads', 'Leads');
		const wfSpy = mockWorkflows([orders, leads]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [stateOf('wf_orders', { id: {} }), stateOf('wf_leads', { id: {} })],
			cursor: '1'
		});
		mockRecordCounts({ wf_orders: { total: 3 }, wf_leads: { total: 7 } });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'records'
		});
		await expect.poll(() => rowNames(screen).length).toBe(2);

		await screen.getByTestId('library-search').fill('ord');
		await expect
			.poll(() => wfSpy.mock.calls.some((c) => c[0]?.q === 'ord' && c[0]?.size === SCAN))
			.toBe(true);
		await expect.poll(() => rowNames(screen)).toEqual(['Orders']);

		await screen.getByTestId('library-search').fill('zzz');
		await expect
			.element(screen.getByTestId('library-empty'))
			.toHaveTextContent('Nothing here matches “zzz”.');
		await screen.unmount();
	});

	it('Records shows LoadError when runStates fails and recovers on retry', async () => {
		mockWorkflows([wf('wf_orders', 'Orders')]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		let fail = true;
		vi.spyOn(core, 'runStates').mockImplementation(() =>
			fail
				? Promise.reject(new Error('Temporary failure'))
				: Promise.resolve({ data: [stateOf('wf_orders', { id: {} })], cursor: '2' })
		);
		mockRecordCounts({ wf_orders: { total: 9 } });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'records'
		});
		await expect.element(screen.getByTestId('load-error')).toBeVisible();
		await expect
			.element(screen.getByText('This list could not be loaded right now.'))
			.toBeVisible();
		// The tab count tolerates the failure rather than breaking the tabs.
		// A count that couldn't be read is left blank, not shown as 0.
		await expect
			.poll(() => screen.getByTestId('kind-records').element().textContent?.trim())
			.toBe('Records');

		fail = false;
		await screen.getByRole('button', { name: 'Try again' }).click();
		await expect.element(screen.getByRole('link', { name: 'Orders' })).toBeVisible();
		await expect.element(screen.getByTestId('record-count')).toHaveTextContent('9');
		await screen.unmount();
	});

	it('supports Show more (size: 100) pagination and LoadError retry', async () => {
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		let listLoads = 0;
		const wfSpy = vi.spyOn(core, 'workflows').mockImplementation((q) => {
			if (q?.size === 1 || q?.size === SCAN) {
				return Promise.resolve({
					data: { ...emptyPage<WorkflowSummary>(), totalElements: 60 },
					cursor: '1'
				});
			}
			// The list's first load fails; the retry succeeds.
			if (q?.size === 50 && ++listLoads === 1) {
				return Promise.reject(new Error('Temporary failure'));
			}
			return Promise.resolve({
				data: {
					...emptyPage<WorkflowSummary>(),
					content: [wf('wf_1', 'Workflow 1')],
					size: q?.size ?? 50,
					totalElements: 60,
					numberOfElements: 1
				},
				cursor: '2'
			});
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect.element(screen.getByTestId('load-error')).toBeVisible();

		await screen.getByRole('button', { name: 'Try again' }).click();
		await expect.element(screen.getByText('Workflow 1')).toBeVisible();
		const showMore = screen.getByTestId('show-more');
		await expect.element(showMore).toBeVisible();

		await showMore.click();
		await expect.poll(() => wfSpy.mock.calls.some((c) => c[0]?.size === 100)).toBe(true);
		await screen.unmount();
	});

	it('counts loader uses minimum Live-Cursor across workflows, connections, and records', async () => {
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: emptyPage<ConnectionSummary>(),
			cursor: '000000000003'
		});
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [stateOf('wf_orders', { id: {} })],
			cursor: '000000000003'
		});
		mockRecordCounts({ wf_orders: { total: 4 } });

		// The records scan (size 500) answers first at an older cursor with no store in scope, then
		// with the store once refetched.
		let resolveScan!: (val: { data: Page<WorkflowSummary>; cursor: string }) => void;
		let scans = 0;
		const wfSpy = vi.spyOn(core, 'workflows').mockImplementation((q) => {
			if (q?.size === SCAN) {
				scans += 1;
				if (scans === 1) {
					return new Promise((resolve) => {
						resolveScan = resolve;
					});
				}
				return Promise.resolve({
					data: pageOf([wf('wf_orders', 'Orders')]),
					cursor: '000000000004'
				});
			}
			return Promise.resolve({ data: emptyPage<WorkflowSummary>(), cursor: '000000000003' });
		});

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await vi.waitFor(() => expect(resolveScan).toBeDefined());

		// workflow.changed arrives at 0002 while the records snapshot is at 0001 and workflows/connections are at 0003.
		liveClient.manager.handleEvent({
			cursor: '000000000002',
			at: '2026-11-27T12:00:00Z',
			topics: ['contents:sp_mkt'],
			type: 'workflow.changed',
			data: { workflow: wf('wf_orders', 'Orders') }
		});

		resolveScan({ data: emptyPage<WorkflowSummary>(), cursor: '000000000001' });

		await expect.poll(() => scans).toBe(2);
		expect(wfSpy.mock.calls.filter((c) => c[0]?.size === SCAN)).toHaveLength(2);
		await expect.element(screen.getByTestId('kind-records')).toHaveTextContent('Records 1');
		await screen.unmount();
	});

	it('shows an App column in the connections table (SYN-981)', async () => {
		const conn: ConnectionSummary = {
			id: 'cn_1',
			title: 'Public HTTPBin',
			app: 'HTTP Bearer Token',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			tags: [],
			shares: [],
			owner: null,
			usedBy: 1,
			credentials: 'API key',
			health: { tone: 'ok', text: 'Working' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		};
		mockWorkflows([]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: pageOf([conn]), cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: [], cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'connections'
		});
		await expect.element(screen.getByText('HTTP Bearer Token')).toBeVisible();
		const headers = [...screen.container.querySelectorAll('thead th')].map((el) =>
			el.textContent?.trim()
		);
		expect(headers).toContain('App');
		await screen.unmount();
	});

	it('shows Agent pill for published agents and filters via Agents segmented option (F6)', async () => {
		const agentWf: WorkflowSummary = {
			...wf('wf_agent', 'AI agent'),
			slug: 'ai-agent',
			publishedAgent: { slug: 'ai-agent', version: 2 }
		};
		const normalWf = wf('wf_norm', 'Order intake');
		mockWorkflows([agentWf, normalWf]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});

		await expect.poll(() => rowNames(screen)).toEqual(['AI agent', 'Order intake']);
		await expect.element(screen.getByTestId('workflow-agent-pill')).toHaveTextContent('Agent');

		await screen.getByRole('radio', { name: 'Agents' }).click();
		await expect.poll(() => rowNames(screen)).toEqual(['AI agent']);
		await screen.unmount();
	});

	it('prunes workflow.deleted and connection.deleted live events and refetches paginated lists/counts (P1-6)', async () => {
		const wf1 = wf('wf_1', 'Order sync');
		const wf2 = wf('wf_2', 'Lead import');
		const wfSpy = mockWorkflows([wf1, wf2]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect.poll(() => rowNames(screen)).toEqual(['Order sync', 'Lead import']);
		await expect.element(screen.getByTestId('kind-workflows')).toHaveTextContent('Workflows 2');

		wfSpy.mockImplementation((q: LibraryQuery) => {
			if (q?.size === 1) return Promise.resolve({ data: pageOf([], 1), cursor: '2' });
			return Promise.resolve({ data: pageOf([wf2]), cursor: '2' });
		});

		liveClient.manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T12:00:00Z',
			topics: ['contents:sp_mkt'],
			type: 'workflow.deleted',
			data: { workflowId: 'wf_1' }
		});

		await expect.poll(() => rowNames(screen)).toEqual(['Lead import']);
		await expect.element(screen.getByTestId('kind-workflows')).toHaveTextContent('Workflows 1');
		await screen.unmount();

		// Connections list prunes connection.deleted in place when unpaginated and refetches when totalElements > content.length
		const conn1: ConnectionSummary = {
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
			health: { tone: 'ok', text: 'Working' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		};
		const conn2: ConnectionSummary = { ...conn1, id: 'cn_2', title: 'Stripe' };
		mockWorkflows([]);
		const connSpy = vi.spyOn(core, 'connections').mockImplementation((q) =>
			Promise.resolve({
				data: q?.size === 1 ? pageOf([], 2) : pageOf([conn1, conn2]),
				cursor: '3'
			})
		);

		const connScreen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'connections'
		});
		await expect.poll(() => rowNames(connScreen)).toEqual(['HubSpot', 'Stripe']);

		connSpy.mockImplementation((q) =>
			Promise.resolve({
				data: q?.size === 1 ? pageOf([], 1) : pageOf([conn2]),
				cursor: '4'
			})
		);
		liveClient.manager.handleEvent({
			cursor: '4',
			at: '2026-11-27T12:01:00Z',
			topics: ['contents:sp_mkt'],
			type: 'connection.deleted',
			data: { connectionId: 'cn_1' }
		});

		await expect.poll(() => rowNames(connScreen)).toEqual(['Stripe']);
		await expect
			.element(connScreen.getByTestId('kind-connections'))
			.toHaveTextContent('Connections 1');
		await connScreen.unmount();
	});

	it('subscribes to activity topic when viewing Records and refetches counts and list on run.started/run.changed (R5-2)', async () => {
		const orders = wf('wf_orders', 'Orders');
		mockWorkflows([orders], [orders]);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: emptyPage(), cursor: '1' });
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [stateOf('wf_orders', { id: {} })],
			cursor: '1'
		});
		let recordTotal = 3;
		vi.spyOn(core, 'queryRuns').mockImplementation(() =>
			Promise.resolve({
				data: {
					columns: ['updatedAt'],
					rows: [['2026-11-27T10:00:00Z']],
					total: recordTotal,
					hasMore: false
				},
				cursor: '1'
			})
		);
		const setTopicsSpy = vi.spyOn(liveApi, 'setTopics');

		const screen = await render(LibraryView, {
			scope: { spaceId: 'sp_mkt' },
			kind: 'workflows'
		});
		await expect.element(screen.getByTestId('kind-workflows')).toBeVisible();
		// Workflows tab only subscribes to contents topic, not activity.
		await expect
			.poll(() => setTopicsSpy.mock.calls.some((c) => c[1].includes('contents:sp_mkt')))
			.toBe(true);
		expect(setTopicsSpy.mock.calls.some((c) => c[1].includes('activity:sp_mkt'))).toBe(false);

		await screen.rerender({ scope: { spaceId: 'sp_mkt' }, kind: 'records' });
		await expect.element(screen.getByTestId('record-count')).toHaveTextContent('3');
		await expect
			.poll(() =>
				setTopicsSpy.mock.calls.some(
					(c) => c[1].includes('contents:sp_mkt') && c[1].includes('activity:sp_mkt')
				)
			)
			.toBe(true);

		recordTotal = 4;
		liveClient.manager.handleEvent({
			cursor: '2',
			at: '2026-11-27T12:00:00Z',
			topics: ['activity:sp_mkt'],
			type: 'run.started',
			data: {
				run: {
					id: 'run_new',
					workflowId: 'wf_orders',
					workflowName: 'Orders',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					startedBy: 'Manual',
					status: 'running',
					statusText: 'Running',
					startedAt: '2026-11-27T12:00:00Z',
					durationMs: null,
					decisionId: null
				}
			}
		});
		await expect.element(screen.getByTestId('record-count')).toHaveTextContent('4');

		recordTotal = 5;
		liveClient.manager.handleEvent({
			cursor: '3',
			at: '2026-11-27T12:01:00Z',
			topics: ['activity:sp_mkt'],
			type: 'run.changed',
			data: {
				run: {
					id: 'run_new',
					workflowId: 'wf_orders',
					workflowName: 'Orders',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					startedBy: 'Manual',
					status: 'completed',
					statusText: 'Completed',
					startedAt: '2026-11-27T12:00:00Z',
					durationMs: 1000,
					decisionId: null
				}
			}
		});
		await expect.element(screen.getByTestId('record-count')).toHaveTextContent('5');
		await screen.unmount();
	});
});
