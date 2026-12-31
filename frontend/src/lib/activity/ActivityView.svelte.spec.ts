import { page as browserPage } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core, live as liveApi } from '#lib/api/client.js';
import type {
	Dimension,
	ExecutionSummary,
	Page,
	RunSummary,
	Space,
	WorkflowSummary
} from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import ActivityView from './ActivityView.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageUrl = {
	current: new URL('http://localhost/s/marketing/activity'),
	getUrl: null as (() => URL) | null
};

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockPageUrl.getUrl ? mockPageUrl.getUrl() : mockPageUrl.current;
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

function summary(): ExecutionSummary {
	return {
		counts: {},
		total: 1,
		byDisplayStatus: {
			running: 0,
			paused: 0,
			suspended: 0,
			failed: 1,
			completed: 0,
			cancelled: 0,
			retrying: 0,
			sample: 0
		}
	};
}

describe('ActivityView (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		// The desktop layout unless a test narrows it.
		await browserPage.viewport(1280, 900);
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockGoto.mockResolvedValue(undefined);
		mockPageUrl.getUrl = null;
		mockPageUrl.current = new URL('http://localhost/s/marketing/activity');
		app.workspace = {
			tenantId: 'org_acme',
			name: 'Acme',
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
		vi.useRealTimers();
		liveClient.stop();
	});

	it('renders focusable table region, navigates without after:inset-0, preserves in-flight typing, and inserts newly failing run via run.changed', async () => {
		const todayRun: RunSummary = {
			id: 'run_1',
			workflowId: 'wf_1',
			workflowName: 'VeryLongWorkflowNameThatShouldWrapCleanlyInTable',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Schedule',
			startedAt: new Date().toISOString(),
			durationMs: 250,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: 'order-9912'
		};
		const pageData: Page<RunSummary> = {
			content: [todayRun],
			number: 0,
			size: 50,
			totalElements: 1,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: 1
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: { ...pageData, content: [], totalElements: 0, numberOfElements: 0 },
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({ data: pageData, cursor: '1' });
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		const region = screen.getByRole('region', { name: 'Activity' });
		await expect.element(region).toHaveAttribute('tabindex', '0');

		// No stretched after:inset-0 link; clicking row cell navigates via row onclick
		const link = screen.container.querySelector('tbody a')!;
		expect(link.className).not.toContain('after:inset-0');
		const row = screen.getByTestId('run-row').element();
		row.querySelectorAll('td')[3].click();
		expect(mockGoto).toHaveBeenCalledWith('/runs/run_1');

		// Search input keeps in-flight typing when URL updates asynchronously
		const searchInput = screen.getByTestId('run-search');
		await searchInput.fill('ab');
		mockPageUrl.current = new URL('http://localhost/s/marketing/activity?q=a');
		await expect.element(searchInput).toHaveValue('ab');
		await screen.unmount();

		// Live run.changed inserts into filtered view when ?show=failed
		mockPageUrl.current = new URL('http://localhost/s/marketing/activity?show=failed');
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: { ...pageData, content: [], totalElements: 0, numberOfElements: 0 },
			cursor: '2'
		});
		const failedScreen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(failedScreen.getByTestId('activity-empty')).toBeVisible();
		liveClient.manager.handleEvent({
			cursor: '3',
			type: 'run.changed',
			at: new Date().toISOString(),
			topics: ['activity:sp_mkt'],
			data: {
				run: {
					...todayRun,
					id: 'run_2',
					status: 'failed',
					statusText: 'Failed at step 2'
				}
			}
		});
		await expect.element(failedScreen.getByTestId('run-row')).toBeVisible();
		await failedScreen.unmount();
	});

	it('clips .sr-only inside relative overflow-x-auto wrapper at 390px viewport and uses replace+reset:false on filter change (A2/A4)', async () => {
		const todayRun: RunSummary = {
			id: 'run_narrow',
			workflowId: 'wf_1',
			workflowName: 'Daily invoice sync',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Schedule',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null
		};
		const pageData: Page<RunSummary> = {
			content: [todayRun],
			number: 0,
			size: 50,
			totalElements: 1,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: 1
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: { ...pageData, content: [], totalElements: 0, numberOfElements: 0 },
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({ data: pageData, cursor: '1' });
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const prevW = window.innerWidth;
		const prevH = window.innerHeight;
		await browserPage.viewport(390, 844);
		try {
			const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
			const region = screen.getByRole('region', { name: 'Activity' });
			await expect.element(region).toBeVisible();
			expect(region.element().className).toContain('relative');
			expect(region.element().className).toContain('overflow-x-auto');
			expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
			// On a phone the statuses are a list to pick from, and the table shows no cut columns.
			expect(region.element().scrollWidth).toBeLessThanOrEqual(region.element().clientWidth + 1);
			await screen.getByTestId('show-select').selectOptions('failed');
			expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });
			await screen.unmount();
		} finally {
			await browserPage.viewport(prevW, prevH);
		}
	});

	it('truncates long active label-filter pill without horizontal overflow at 390px viewport and keeps clear button accessible (A2)', async () => {
		const longLabel = 'order_2026_11_27_acme_enterprise_eu_west_batch_009412';
		const veryLongLabel = `order_${'9'.repeat(120)}`;
		const pageData: Page<RunSummary> = {
			content: [
				{
					id: 'run_lbl',
					workflowId: 'wf_1',
					workflowName: 'Daily invoice sync',
					spaceId: 'sp_mkt',
					spacePath: 'Marketing',
					startedBy: 'Schedule',
					startedAt: new Date().toISOString(),
					durationMs: 120,
					status: 'completed',
					statusText: 'Finished',
					decisionId: null,
					runLabel: longLabel
				}
			],
			number: 0,
			size: 50,
			totalElements: 1,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: 1
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: { ...pageData, content: [], totalElements: 0, numberOfElements: 0 },
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({ data: pageData, cursor: '1' });
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const prevW = window.innerWidth;
		const prevH = window.innerHeight;
		await browserPage.viewport(390, 844);
		try {
			mockPageUrl.current = new URL(
				`http://localhost/s/marketing/activity?label=${encodeURIComponent(longLabel)}`
			);
			const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
			const pill = screen.getByTestId('label-filter');
			await expect.element(pill).toBeVisible();
			expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
			expect(pill.element().getBoundingClientRect().right).toBeLessThanOrEqual(390);

			const clearBtn = screen.getByRole('button', { name: 'Clear the label filter' });
			await expect.element(clearBtn).toBeVisible();
			expect(clearBtn.element().getBoundingClientRect().right).toBeLessThanOrEqual(390);
			await screen.unmount();

			mockPageUrl.current = new URL(
				`http://localhost/s/marketing/activity?label=${encodeURIComponent(veryLongLabel)}`
			);
			const screenLong = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
			const pillLong = screenLong.getByTestId('label-filter');
			await expect.element(pillLong).toBeVisible();
			expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
			expect(pillLong.element().getBoundingClientRect().right).toBeLessThanOrEqual(390);

			const clearLong = screenLong.getByRole('button', { name: 'Clear the label filter' });
			await expect.element(clearLong).toBeVisible();
			expect(clearLong.element().getBoundingClientRect().right).toBeLessThanOrEqual(390);
			await clearLong.click();
			expect(mockGoto).toHaveBeenCalledWith(expect.any(URL), { replace: true, reset: false });
			const lastUrl = mockGoto.mock.calls.at(-1)?.[0] as URL;
			expect(lastUrl.searchParams.has('label')).toBe(false);
			await screenLong.unmount();
		} finally {
			await browserPage.viewport(prevW, prevH);
		}
	});

	it('filters by Status Segmented (including paused under Waiting SSE) and keeps runSummary unfiltered by show', async () => {
		const urlBox = $state({ current: new URL('http://localhost/s/marketing/activity') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const baseRun: RunSummary = {
			id: 'run_1',
			workflowId: 'wf_1',
			workflowName: 'Daily invoice sync',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Schedule',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'running',
			statusText: 'Running step 1',
			decisionId: null,
			runLabel: null
		};
		const emptyPage: Page<RunSummary> = {
			content: [],
			number: 0,
			size: 50,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};
		const emptyWorkflows: Page<WorkflowSummary> = {
			content: [],
			number: 0,
			size: 50,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: emptyWorkflows, cursor: '1' });
		const runsSpy = vi.spyOn(core, 'runs').mockImplementation((q) => {
			const content = q?.show === 'all' || !q?.show ? [baseRun] : [];
			return Promise.resolve({
				data: {
					...emptyPage,
					content,
					totalElements: content.length,
					numberOfElements: content.length
				},
				cursor: '1'
			});
		});
		const summarySpy = vi
			.spyOn(core, 'runSummary')
			.mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(screen.getByTestId('run-row')).toBeVisible();

		for (const [label, expectedShow] of [
			['Failed', 'failed'],
			['Running', 'running'],
			['Finished', 'completed'],
			['Stopped', 'cancelled'],
			['Waiting', 'suspended']
		] as const) {
			await screen.getByRole('radio', { name: label }).click();
			await expect
				.poll(() => runsSpy.mock.calls.some((c) => c[0]?.show === expectedShow))
				.toBe(true);
		}
		expect(summarySpy).toHaveBeenCalled();
		for (const call of summarySpy.mock.calls) {
			expect((call[0] as Record<string, unknown>)?.show).toBeUndefined();
		}

		// Under ?show=suspended, SSE run.changed with status: 'paused' appears in the table
		await expect.element(screen.getByTestId('activity-empty')).toBeVisible();
		liveClient.manager.handleEvent({
			cursor: '5',
			type: 'run.changed',
			at: new Date().toISOString(),
			topics: ['activity:sp_mkt'],
			data: {
				run: {
					...baseRun,
					id: 'run_paused',
					status: 'paused',
					statusText: 'Paused before step 2'
				}
			}
		});
		await expect.element(screen.getByTestId('run-row')).toBeVisible();
		await expect.element(screen.getByText('Paused before step 2').last()).toBeVisible();

		await screen.getByRole('radio', { name: 'All' }).click();
		await expect.poll(() => urlBox.current.searchParams.has('show')).toBe(false);
		await screen.unmount();
	});

	it('switches Time range (Today / Yesterday / 7d / Custom dates in Europe/Berlin) and clears from/to when leaving Custom', async () => {
		const urlBox = $state({ current: new URL('http://localhost/s/marketing/activity') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const emptyPage: Page<RunSummary> = {
			content: [],
			number: 0,
			size: 50,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};
		const emptyWorkflows: Page<WorkflowSummary> = {
			content: [],
			number: 0,
			size: 50,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: emptyWorkflows, cursor: '1' });
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({ data: emptyPage, cursor: '1' });
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(screen.getByTestId('a-runs')).toMatchTextContent(/Runs today/);

		const rangeSelect = screen.getByTestId('range');
		await rangeSelect.selectOptions('yesterday');
		await expect.element(screen.getByTestId('a-runs')).toMatchTextContent(/Runs yesterday/);
		await expect.poll(() => runsSpy.mock.calls.some((c) => c[0]?.range === 'yesterday')).toBe(true);

		await rangeSelect.selectOptions('7d');
		await expect.element(screen.getByTestId('a-runs')).toMatchTextContent(/Runs in 7 days/);
		await expect.poll(() => runsSpy.mock.calls.some((c) => c[0]?.range === '7d')).toBe(true);

		await rangeSelect.selectOptions('custom');
		await expect.element(screen.getByTestId('a-runs')).toMatchTextContent(/Runs in these dates/);
		const fromInput = screen.getByTestId('from');
		const toInput = screen.getByTestId('to');
		await fromInput.fill('2026-11-10');
		await toInput.fill('2026-11-12');

		await expect
			.poll(() =>
				runsSpy.mock.calls.some(
					(c) =>
						c[0]?.range === 'custom' &&
						c[0]?.createdFrom === '2026-11-09T23:00:00.000Z' &&
						c[0]?.createdTo === '2026-11-12T23:00:00.000Z'
				)
			)
			.toBe(true);

		await rangeSelect.selectOptions('today');
		await expect.poll(() => urlBox.current.searchParams.has('from')).toBe(false);
		expect(urlBox.current.searchParams.has('to')).toBe(false);
		expect(urlBox.current.searchParams.has('range')).toBe(false);
		await expect.element(screen.getByTestId('from')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('filters by Workflow select and runLabel chip + clear button', async () => {
		const urlBox = $state({ current: new URL('http://localhost/s/marketing/activity') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const run1: RunSummary = {
			id: 'run_1',
			workflowId: 'wf_1',
			workflowName: 'Invoice Sync',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Schedule',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: 'batch-42'
		};
		const emptyPage: Page<RunSummary> = {
			content: [],
			number: 0,
			size: 50,
			totalElements: 0,
			totalPages: 0,
			first: true,
			last: true,
			numberOfElements: 0
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: {
				...emptyPage,
				content: [
					{
						id: 'wf_1',
						name: 'Invoice Sync',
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
					{
						id: 'wf_2',
						name: 'Lead Import',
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
						runsToday: 0,
						updated: '2026-11-27T00:00:00Z'
					}
				],
				totalElements: 2,
				numberOfElements: 2
			},
			cursor: '1'
		});
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({
			data: { ...emptyPage, content: [run1], totalElements: 1, numberOfElements: 1 },
			cursor: '1'
		});
		const summarySpy = vi
			.spyOn(core, 'runSummary')
			.mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		const wfSelect = screen.getByTestId('workflow-filter');
		await expect.element(screen.getByRole('option', { name: 'Lead Import' })).toBeInTheDocument();

		await wfSelect.selectOptions('wf_2');
		await expect.poll(() => runsSpy.mock.calls.some((c) => c[0]?.workflowId === 'wf_2')).toBe(true);
		expect(summarySpy).toHaveBeenCalledWith(expect.objectContaining({ workflowId: 'wf_2' }));

		await wfSelect.selectOptions('');
		await expect.poll(() => urlBox.current.searchParams.has('workflow')).toBe(false);

		// Click runLabel chip in row
		await screen.getByTestId('run-label').click();
		await expect.element(screen.getByTestId('label-filter')).toMatchTextContent(/Label: batch-42/);
		await expect
			.poll(() => runsSpy.mock.calls.some((c) => c[0]?.runLabel === 'batch-42'))
			.toBe(true);

		// Clear label filter
		await screen.getByRole('button', { name: 'Clear the label filter' }).click();
		await expect.element(screen.getByTestId('label-filter')).not.toBeInTheDocument();
		expect(urlBox.current.searchParams.has('label')).toBe(false);
		await screen.unmount();
	});

	it('copies run id with "Copied" feedback without navigating, and supports Show more + LoadError retry', async () => {
		vi.useFakeTimers();
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});
		const run1: RunSummary = {
			id: 'run_copy_1',
			workflowId: 'wf_1',
			workflowName: 'Daily invoice sync',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Schedule',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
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
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });
		const runsSpy = vi
			.spyOn(core, 'runs')
			.mockRejectedValueOnce(new Error('Network down'))
			.mockImplementation((q) =>
				Promise.resolve({
					data: {
						content: [run1],
						number: 0,
						size: q?.size ?? 50,
						totalElements: 75,
						totalPages: 2,
						first: true,
						last: false,
						numberOfElements: 1
					},
					cursor: '2'
				})
			);

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(screen.getByTestId('load-error')).toBeVisible();
		await expect.element(screen.getByText('Activity could not be loaded right now.')).toBeVisible();

		await screen.getByRole('button', { name: 'Try again' }).click();
		const copyBtn = screen.getByTestId('copy-run-id');
		await expect.element(copyBtn).toBeVisible();

		await copyBtn.click();
		expect(writeText).toHaveBeenCalledWith('run_copy_1');
		expect(mockGoto).not.toHaveBeenCalled();
		await expect.element(copyBtn).toHaveTextContent('Copied');

		await vi.advanceTimersByTimeAsync(1500);
		await expect.element(copyBtn).toHaveTextContent('Copy id');

		const showMore = screen.getByRole('button', { name: 'Show more' });
		await expect.element(showMore).toBeVisible();
		await showMore.click();
		await expect.poll(() => runsSpy.mock.calls.some((c) => c[0]?.size === 100)).toBe(true);
		await screen.unmount();
	});

	it('shows each run with its label, runs waiting their turn and starts turned away (16)', async () => {
		const now = Date.now();
		const iso = (minutesAgo: number) => new Date(now - minutesAgo * 60_000).toISOString();
		const base: RunSummary = {
			id: 'run_ok',
			workflowId: 'wf_orders',
			workflowName: 'Order lifecycle',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Shopify',
			startedAt: iso(1),
			durationMs: 900,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: 'ORD-1000'
		};
		const held = {
			...base,
			id: 'run_held',
			status: 'failed' as const,
			durationMs: 0,
			runLabel: 'ORD-1001',
			statusText:
				"The run never started: run label 'ORD-1001' is held by run run_holder, and this workflow does not start another run for a label while one holds it"
		};
		const used = {
			...base,
			id: 'run_used_away',
			workflowId: 'wf_welcome',
			status: 'failed' as const,
			runLabel: 'welcome-c-2291',
			statusText:
				"The run never started: a run with label 'welcome-c-2291' has completed, and this workflow completes each label once"
		};
		const failed = {
			...base,
			id: 'run_failed',
			status: 'failed' as const,
			statusText: 'Failed at step 2: timeout'
		};
		// The list's summary will carry the phase once the server sends it.
		const waiting = {
			...base,
			id: 'run_waiting',
			status: 'running' as const,
			durationMs: null,
			runLabel: 'ORD-1001',
			executionPhase: 'waiting_for_label',
			waitingFor: { label: 'ORD-1001', holder: 'run_holder', ahead: 0 }
		} as RunSummary;
		const page = (content: RunSummary[]): Page<RunSummary> => ({
			content,
			number: 0,
			size: 50,
			totalElements: content.length,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: content.length
		});
		const urlBox = $state({ current: new URL('http://localhost/s/marketing/activity') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: page([]) as never, cursor: '1' });
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });
		const holderStart = iso(5);
		vi.spyOn(core, 'run').mockResolvedValue({
			data: { ...base, id: 'run_holder', startedAt: holderStart, status: 'running' } as never,
			cursor: '1'
		});
		const runsSpy = vi.spyOn(core, 'runs').mockImplementation((q) =>
			Promise.resolve(
				q.runLabel === 'welcome-c-2291'
					? {
							data: page([{ ...base, id: 'run_first', startedAt: '2026-11-12T09:00:00Z' }]),
							cursor: '1'
						}
					: { data: page([waiting, held, used, failed, base]), cursor: '1' }
			)
		);

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		const rowOf = (id: string) =>
			screen.container.querySelector(`[data-testid="run-row"][data-run="${id}"]`) as HTMLElement;
		await expect.poll(() => rowOf('run_held')).toBeTruthy();

		// Every run shows its label.
		expect(rowOf('run_ok').querySelector('[data-testid="run-label"]')?.textContent?.trim()).toBe(
			'ORD-1000'
		);

		// Turned away: grey, muted, with its reason; not red.
		const awayRow = rowOf('run_held');
		expect(awayRow.hasAttribute('data-turned-away')).toBe(true);
		expect(awayRow.className).toContain('text-muted');
		const awayStatus = awayRow.querySelector('td[data-testid="run-status"]')!;
		expect(awayStatus.textContent).toContain('Turned away');
		expect(awayStatus.querySelector('[data-tone="failed"]')).toBeNull();
		expect(awayRow.querySelector('[data-testid="turned-away-reason"]')?.textContent?.trim()).toBe(
			'ORD-1001 was in use by another run'
		);
		await expect
			.poll(() =>
				rowOf('run_used_away')
					.querySelector('[data-testid="turned-away-reason"]')
					?.textContent?.trim()
			)
			.toBe('welcome-c-2291 already ran, on 12 Nov');

		// Waiting its turn: amber ring and its place in line behind the run it waits for.
		const waitRow = rowOf('run_waiting');
		expect(waitRow.querySelector('td[data-testid="run-status"]')?.textContent).toContain(
			'Waiting its turn'
		);
		const time = new Intl.DateTimeFormat('en-GB', {
			hour: '2-digit',
			minute: '2-digit',
			timeZone: 'Europe/Berlin'
		}).format(new Date(holderStart));
		// Five minutes ago is yesterday just after midnight, when the line names its day too.
		const berlinDay = (at: Date) =>
			new Intl.DateTimeFormat('en-GB', { dateStyle: 'short', timeZone: 'Europe/Berlin' }).format(
				at
			);
		const day = new Intl.DateTimeFormat('en-GB', {
			day: 'numeric',
			month: 'short',
			timeZone: 'Europe/Berlin'
		}).format(new Date(holderStart));
		const when =
			berlinDay(new Date(holderStart)) === berlinDay(new Date()) ? time : `${day} ${time}`;
		await expect
			.poll(() => waitRow.querySelector('[data-testid="waiting-line"]')?.textContent?.trim())
			.toBe(`Behind the ${when} run · 1st in line`);
		expect(waitRow.textContent).not.toContain('run_holder');

		// Failed leaves turned-away runs out; Turned away shows only them, asking the server for turned_away.
		await screen.getByRole('radio', { name: 'Failed' }).click();
		await expect.poll(() => rowOf('run_held')).toBeNull();
		expect(rowOf('run_failed')).toBeTruthy();
		await screen.getByRole('radio', { name: 'Turned away' }).click();
		await expect.poll(() => rowOf('run_failed')).toBeNull();
		expect(rowOf('run_held')).toBeTruthy();
		expect(rowOf('run_used_away')).toBeTruthy();
		// Turned away says what it filters, in words rather than a name alone (SYN-985).
		await expect
			.element(screen.getByTestId('turned-away-explained'))
			.toMatchTextContent(/another run for the same record was still under way/);
		// The rows filter at once; the refetch asking for turned_away runs follows.
		await expect
			.poll(
				() =>
					runsSpy.mock.calls
						.map(([q]) => q)
						.filter((q) => !q.runLabel)
						.at(-1)?.show
			)
			.toBe('turned_away');
		await screen.unmount();
	});

	it('shows the workspace name instead of Not in a space when no child spaces exist (SYN-984)', async () => {
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: [SPACES[0]], dimensions: [] },
			cursor: '1'
		});
		await reloadSpaces();

		const rootRun: RunSummary = {
			id: 'run_root',
			workflowId: 'wf_root',
			workflowName: 'Daily Order Check',
			spaceId: 'sp_top',
			spacePath: '',
			startedBy: 'Manual',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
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
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [rootRun],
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
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_top' } });
		const row = screen.getByTestId('run-row');
		await expect.element(row).toBeVisible();
		expect(row.element().textContent).toContain('Acme');
		expect(row.element().textContent).not.toContain('Not in a space');
		await screen.unmount();
	});

	it('shows the workspace name instead of Not in a space when the workspace also has child spaces (SYN-984)', async () => {
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: [] },
			cursor: '1'
		});
		await reloadSpaces();

		const rootRun: RunSummary = {
			id: 'run_root',
			workflowId: 'wf_root',
			workflowName: 'Daily Order Check',
			spaceId: 'sp_top',
			spacePath: '',
			startedBy: 'Manual',
			startedAt: new Date().toISOString(),
			durationMs: 120,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null
		};
		vi.spyOn(core, 'workflows').mockResolvedValue({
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
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [rootRun],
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
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_top' } });
		const row = screen.getByTestId('run-row');
		await expect.element(row).toBeVisible();
		expect(row.element().textContent).toContain('Acme');
		expect(row.element().textContent).not.toContain('Not in a space');
		await screen.unmount();
	});

	it("lists only the space's hand-offs from Overview's link, counts them by status, and clears back to every run (SYN-970)", async () => {
		mockPageUrl.current = new URL('http://localhost/s/marketing/activity?handoffs=1');
		const page = (n: number): Page<RunSummary> => ({
			content: [],
			number: 0,
			size: 50,
			totalElements: n,
			totalPages: n ? 1 : 0,
			first: true,
			last: true,
			numberOfElements: 0
		});
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: { ...page(0), content: [] },
			cursor: '1'
		});
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({ data: page(3), cursor: '1' });
		const summarySpy = vi
			.spyOn(core, 'runSummary')
			.mockResolvedValue({ data: { ...summary(), total: 3 }, cursor: '1' });

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		await expect.element(screen.getByTestId('a-handoffs')).toMatchTextContent(/Hand-offs today/);
		await expect
			.element(screen.getByText('Runs that workflows in Marketing handed to another space.'))
			.toBeVisible();
		await expect.element(screen.getByTestId('a-handoffs')).toMatchTextContent(/3/);
		await expect.element(screen.getByTestId('a-failed')).toMatchTextContent(/1/);
		await expect.element(screen.getByTestId('a-runs')).not.toBeInTheDocument();
		// Hand-offs run in other spaces: read across the workspace, from Marketing.
		expect(runsSpy.mock.calls.at(-1)?.[0]).toMatchObject({
			spaceId: 'sp_top',
			range: 'today',
			handoffFromSpaceId: 'sp_mkt'
		});
		// The figures count the same runs the list does.
		await expect.poll(() => summarySpy.mock.calls.length).toBeGreaterThan(0);
		expect(summarySpy.mock.calls.at(-1)?.[0]).toMatchObject({
			spaceId: 'sp_top',
			handoffFromSpaceId: 'sp_mkt'
		});

		await expect.element(screen.getByTestId('handoffs-filter')).toBeVisible();
		await screen.getByRole('button', { name: 'Show every run, not only hand-offs' }).click();
		await expect
			.poll(() =>
				(mockGoto.mock.calls.at(-1)?.[0] as URL | undefined)?.searchParams.has('handoffs')
			)
			.toBe(false);
		await screen.unmount();
	});

	it('renders ActivityAiStrip with 16px rhythm and filters by Evals (F11 + F14)', async () => {
		const urlBox = $state({ current: new URL('http://localhost/s/marketing/activity') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});

		const evalRun: RunSummary = {
			id: 'run_eval',
			workflowId: 'wf_eval',
			workflowName: 'Document extraction eval',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Manual',
			startedAt: new Date().toISOString(),
			durationMs: 900,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null
		};
		const normalRun: RunSummary = {
			id: 'run_normal',
			workflowId: 'wf_normal',
			workflowName: 'Monthly sales report',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			startedBy: 'Manual',
			startedAt: new Date().toISOString(),
			durationMs: 21,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null
		};
		const page = (content: RunSummary[]): Page<RunSummary> => ({
			content,
			number: 0,
			size: 50,
			totalElements: content.length,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: content.length
		});

		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: {
				...page([]),
				content: [
					{
						id: 'wf_eval',
						name: 'Document extraction eval',
						slug: 'document-extraction-eval',
						spaceId: 'sp_mkt',
						spacePath: 'Marketing',
						tags: [],
						shares: [],
						owner: null,
						start: null,
						stepCount: 3,
						needsConnection: null,
						samplesReceived: 0,
						lastRun: null,
						latestFailedRunId: null,
						status: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						runsToday: 1,
						updated: '2026-12-19T12:00:00Z'
					},
					{
						id: 'wf_normal',
						name: 'Monthly sales report',
						slug: 'monthly-sales-report',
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
						runsToday: 1,
						updated: '2026-12-19T12:00:00Z'
					}
				],
				totalElements: 2,
				numberOfElements: 2
			},
			cursor: '1'
		});
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: page([normalRun, evalRun]),
			cursor: '1'
		});
		vi.spyOn(core, 'runSummary').mockResolvedValue({ data: summary(), cursor: '1' });
		vi.spyOn(core, 'spaceAiUsage').mockResolvedValue({
			spaceId: 'sp_mkt',
			cut: null,
			since: '2026-12-13T00:00:00Z',
			until: '2026-12-20T00:00:00Z',
			totals: {
				runsCount: 12,
				calls: 36,
				promptTokens: 100_000,
				completionTokens: 20_000,
				cacheReadTokens: 80_000,
				cacheWriteTokens: 0,
				totalTokens: 120_000,
				estimatedCostUsd: 0.42
			},
			byModel: [],
			byWorkflow: []
		});
		vi.spyOn(core, 'run').mockImplementation((id) =>
			Promise.resolve({
				data: {
					...(id === 'run_eval' ? evalRun : normalRun),
					version: 5,
					usedVersion: 5,
					startedByAt: evalRun.startedAt,
					failedStep: null,
					retriedAt: null,
					retriedFromStep: null,
					terminationType: 'normal_completion',
					executionPhase: null,
					queueDurationSeconds: 0,
					maxMemoryMb: 64,
					outputs:
						id === 'run_eval'
							? {
									cases: 1,
									fields: 12,
									correct: 12,
									accuracy: 1,
									failed: 0,
									results: [{ fields: 12, wrong: [], failure: null }]
								}
							: { total: 42 }
				},
				cursor: '1'
			})
		);

		const screen = await render(ActivityView, { scope: { spaceId: 'sp_mkt' } });
		const strip = screen.getByTestId('activity-ai-strip');
		await expect.element(strip).toBeVisible();
		await expect
			.element(screen.getByTestId('activity-ai-usage-line'))
			.toHaveTextContent('12 agent runs · 120K tokens · 80% cached');
		await expect
			.element(screen.getByTestId('activity-latest-eval-line'))
			.toMatchTextContent(/12 \/ 12 passed · v5/);

		// Verify exact 16px rhythm above and below ActivityAiStrip
		await expect.element(screen.getByRole('region', { name: 'Activity' })).toBeVisible();
		const filtersEl = screen.getByTestId('activity-filters').element();
		const stripEl = strip.element();
		const tableWrap = screen.getByRole('region', { name: 'Activity' }).element();
		expect(getComputedStyle(stripEl).marginTop).toBe('16px');
		expect(getComputedStyle(tableWrap).marginTop).toBe('16px');
		const gapAbove = Math.round(
			stripEl.getBoundingClientRect().top - filtersEl.getBoundingClientRect().bottom
		);
		const gapBelow = Math.round(
			tableWrap.getBoundingClientRect().top - stripEl.getBoundingClientRect().bottom
		);
		expect(gapAbove).toBe(16);
		expect(gapBelow).toBe(16);

		// Click Evals radio filter -> filters rows to eval workflows
		await screen.getByRole('radio', { name: 'Evals' }).click();
		await expect.poll(() => screen.getByTestId('run-row').elements().length).toBe(1);
		await expect.element(screen.getByTestId('run-row')).toHaveAttribute('data-run', 'run_eval');

		// Switch range to 7d and verify timestamp link aria-label includes visible date + time
		await screen.getByTestId('range').selectOptions('7d');
		await expect
			.poll(() =>
				vi
					.mocked(core.spaceAiUsage)
					.mock.calls.some(([, q]) => q?.since !== undefined && q?.until === undefined)
			)
			.toBe(true);
		await expect
			.poll(() => screen.container.querySelector('tbody a')?.textContent ?? '')
			.toMatch(/\d+\s+\w+\s+\d{2}:\d{2}:\d{2}/);
		const timeLink = screen.container.querySelector<HTMLAnchorElement>('tbody a')!;
		const visibleLabel = timeLink.innerText.replace(/\s+/g, ' ').trim();
		expect(visibleLabel).toMatch(/\d+\s+\w+\s+\d{2}:\d{2}:\d{2}/);
		expect(timeLink.getAttribute('aria-label')).toContain(`at ${visibleLabel}`);

		// Selecting a workflow forwards workflowId to spaceAiUsage
		await screen.getByTestId('workflow-filter').selectOptions('wf_eval');
		await expect
			.poll(() =>
				vi.mocked(core.spaceAiUsage).mock.calls.some(([, q]) => q?.workflowId === 'wf_eval')
			)
			.toBe(true);

		await screen.unmount();
	});
});
