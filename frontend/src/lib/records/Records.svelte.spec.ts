/* eslint-disable @typescript-eslint/require-await -- the stubs answer like the client, with promises */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { Decision, RunQueryRequest, RunQueryResult, SchemaField } from '#lib/api/types.js';
import { session } from '#lib/app/session.svelte.js';
import { forgetStateSchemas, setRetryDelay } from './ask';
import FilterBuilder from './FilterBuilder.svelte';
import NeedsYou from './NeedsYou.svelte';
import RecordPage from './RecordPage.svelte';
import RecordsTable from './RecordsTable.svelte';
import RecordsView from './RecordsView.svelte';
import { recordColumns } from './schema';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPage = $state({ url: new URL('http://localhost/workflows/wf_1/records'), params: {} });
vi.mock('$app/navigation', () => ({ goto: (...a: unknown[]) => mockGoto(...a) }));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockPage.url;
		},
		get params() {
			return mockPage.params;
		}
	}
}));

const SCHEMA: Record<string, SchemaField> = {
	stage: {
		type: 'string',
		label: 'Stage',
		enum: ['new', 'paid'],
		description: 'Where the order is.'
	},
	total: { type: 'number', label: 'Total' },
	items: { type: 'array', items: { type: 'string' } },
	carrier: { type: 'string', label: 'Carrier' }
};
const cols = recordColumns(SCHEMA);
const ROWS = [
	{
		runId: 'r1',
		label: 'order-4711',
		status: 'failed',
		updatedAt: new Date().toISOString(),
		state: { stage: 'paid', total: 1500, items: ['Lamp', 'Shelf', 'Rope'] }
	},
	{
		runId: 'r2',
		label: 'order-4712',
		status: 'suspended',
		updatedAt: new Date().toISOString(),
		state: { stage: 'new', total: '12.50' }
	},
	{ runId: 'r3', label: 'order-4713', status: 'completed', updatedAt: null, state: {} }
];

function result(
	columns: string[],
	rows: unknown[][],
	total?: number
): { data: RunQueryResult; cursor: string } {
	return {
		data: { columns, rows, hasMore: false, ...(total !== undefined ? { total } : {}) },
		cursor: '1'
	};
}
const asRows = (rows: Record<string, unknown>[]) => {
	const columns = ['runId', 'label', 'status', 'createdAt', 'startedAt', 'updatedAt', 'state'];
	return result(
		columns,
		rows.map((r) => columns.map((c) => r[c] ?? null)),
		rows.length
	);
};

/** The element's text, whitespace collapsed, comes to contain `text`. */
function hasText(loc: { query(): Element | null }, text: string) {
	return expect.poll(() => (loc.query()?.textContent ?? '').replace(/\s+/g, ' ')).toContain(text);
}

beforeEach(() => {
	vi.restoreAllMocks();
	mockGoto.mockClear();
	forgetStateSchemas();
	setRetryDelay(20);
	mockPage.url = new URL('http://localhost/workflows/wf_1/records');
	session.me = {
		org_id: 'org_acme',
		user_id: 'u1',
		email: 'ada@acme.example',
		name: 'Ada',
		role: 'owner',
		scope: 'all',
		permissions: {}
	};
});
afterEach(() => setRetryDelay(1500));

describe('RecordsTable', () => {
	it('shows labels, cells, status with Retry or Answer, and no run ids', async () => {
		const onretry = vi.fn();
		const screen = await render(RecordsTable, {
			workflowId: 'wf_1',
			columns: cols,
			rows: ROWS,
			mayAct: true,
			onretry
		});
		const table = screen.getByTestId('records-table');
		await expect.element(table).toBeVisible();
		await expect
			.element(screen.getByRole('link', { name: 'order-4711' }))
			.toHaveAttribute('href', '/workflows/wf_1/records/order-4711');
		await expect.element(table.getByText('1,500.00')).toBeVisible();
		await expect.element(table.getByText('+1')).toBeVisible();
		await expect.element(table.getByText('Waiting for an answer')).toBeVisible();
		// A total an older version saved as text, on its pale ground.
		await expect.element(table.getByText('12.50')).toHaveAttribute('data-cell', 'other');
		await expect
			.element(screen.getByTestId('answer'))
			.toHaveAttribute('href', '/workflows/wf_1/records/order-4712');
		await screen.getByTestId('retry').click();
		expect(onretry).toHaveBeenCalledWith(ROWS[0]);
		expect(table.element().textContent).not.toContain('r1');
		expect(table.element().textContent).not.toContain('state.');
		expect(table.element().querySelectorAll('th[title]')[1]?.getAttribute('title')).toBe(
			'Where the order is.'
		);
	});
});

describe('NeedsYou', () => {
	it('lists what needs you and what is in progress; each part narrows the table', async () => {
		const onneed = vi.fn();
		const screen = await render(NeedsYou, {
			counts: { failed: 1, waiting: 1, running: 1, queued: 2, finished: 3 },
			total: 8,
			need: 'failed',
			onneed
		});
		await expect.element(screen.getByText('Needs you')).toBeVisible();
		await hasText(screen.getByTestId('need-failed'), '1 failed');
		await expect.element(screen.getByTestId('need-failed')).toHaveAttribute('aria-pressed', 'true');
		await hasText(screen.getByTestId('need-waiting'), '1 waiting for your answer');
		await hasText(screen.getByTestId('need-queued'), '2 waiting their turn');
		await screen.getByTestId('need-running').click();
		expect(onneed).toHaveBeenCalledWith('running');
		await screen.getByTestId('show-all').click();
		expect(onneed).toHaveBeenLastCalledWith(null);
	});

	it('says plainly when all is well', async () => {
		const screen = await render(NeedsYou, {
			counts: { finished: 3 },
			total: 3,
			need: null,
			onneed: () => {}
		});
		await hasText(
			screen.getByTestId('all-well'),
			'Nothing needs you. All 3 records finished their latest run.'
		);
	});
});

describe('FilterBuilder', () => {
	it('catches a number the field cannot take, then adds a valid filter', async () => {
		const onadd = vi.fn();
		const screen = await render(FilterBuilder, { columns: cols, onadd });
		await screen.getByTestId('filter-field').selectOptions('state.total');
		await screen.getByTestId('filter-op').selectOptions('gte');
		await screen.getByTestId('filter-value').fill('lots');
		await screen.getByTestId('filter-add').click();
		await hasText(screen.getByTestId('filter-error'), 'Enter a number, like 1500.');
		expect(onadd).not.toHaveBeenCalled();
		await hasText(screen.getByTestId('type-note'), 'Number filters skip values saved as text.');
		await screen.getByTestId('filter-value').fill('1500');
		await screen.getByTestId('filter-add').click();
		expect(onadd).toHaveBeenCalledWith({ path: 'state.total', op: 'gte', value: '1500' });
	});
});

describe('RecordsView', () => {
	function stubServer(
		answer: (req: RunQueryRequest) => Promise<{ data: RunQueryResult; cursor: string }>
	) {
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{
					workflowId: 'wf_1',
					slug: 'orders',
					name: 'Orders',
					description: null,
					stateSchema: SCHEMA
				}
			],
			cursor: '1'
		});
		return vi.spyOn(core, 'queryRuns').mockImplementation(answer);
	}

	it('shows the records, the What needs you line and the count', async () => {
		const q = stubServer(async (req) =>
			req.query.groupBy
				? result(
						['status', 'count'],
						[
							['failed', 1],
							['suspended', 1],
							['completed', 1]
						]
					)
				: asRows(ROWS)
		);
		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await hasText(screen.getByTestId('records-count'), '3 records');
		await hasText(screen.getByTestId('need-failed'), '1 failed');
		await expect.element(screen.getByTestId('record-row').first()).toBeVisible();
		await hasText(screen.getByTestId('legend'), 'No value yet');
		const rowsReq = q.mock.calls.map((c) => c[0]).find((r) => !r.query.groupBy)!;
		expect(rowsReq).toMatchObject({
			workflow: 'wf_1',
			query: { latestPerLabel: true, count: true, limit: 50 }
		});
	});

	it('narrows by the filters in the address and says when nothing matches', async () => {
		mockPage.url = new URL(
			'http://localhost/workflows/wf_1/records?f=' +
				encodeURIComponent('["state.total","gte","9000"]')
		);
		stubServer(async (req) =>
			req.query.groupBy ? result(['status', 'count'], [['completed', 3]]) : asRows([])
		);
		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await hasText(screen.getByTestId('no-match'), 'No records match these filters.');
		await hasText(screen.getByTestId('no-match'), 'Total ≥ 9,000.00');
		await hasText(screen.getByTestId('filter-chip'), 'Total ≥ 9,000.00');
		await screen.getByTestId('clear-filters-empty').click();
		expect(String(mockGoto.mock.calls.at(-1)?.[0])).toBe('http://localhost/workflows/wf_1/records');
	});

	it('says No records yet, with how often the workflow ran without a label', async () => {
		stubServer(async (req) =>
			req.query.groupBy ? result(['status', 'count'], []) : result(['runId'], [['x']], 312)
		);
		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await expect.element(screen.getByText('No records yet.')).toBeVisible();
		await hasText(
			screen.getByTestId('unlabelled-runs'),
			'This workflow has run 312 times, all without a label.'
		);
		await expect.element(screen.getByTestId('run-with-label')).toBeVisible();
	});

	it('when the server is busy, says so and asks again', async () => {
		let busyTimes = 3;
		stubServer(async (req) => {
			if (!req.query.groupBy && busyTimes-- > 0) throw new ApiRequestError(429, 'busy', 'busy');
			return req.query.groupBy ? result(['status', 'count'], [['completed', 3]]) : asRows(ROWS);
		});
		setRetryDelay(150);
		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await hasText(screen.getByTestId('busy'), 'Too many queries right now, retrying…');
		await expect.element(screen.getByTestId('record-row').first()).toBeVisible();
		await expect.element(screen.getByTestId('busy')).not.toBeInTheDocument();
	});

	it('shows a band when the workflow declares no fields', async () => {
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: [], cursor: '1' });
		vi.spyOn(core, 'queryRuns').mockImplementation(async (req) =>
			req.query.groupBy ? result(['status', 'count'], [['completed', 1]]) : asRows([ROWS[2]])
		);
		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await hasText(screen.getByTestId('no-fields'), "hasn't said which fields");
		await expect.element(screen.getByRole('link', { name: 'Choose fields' })).toBeVisible();
	});
});

describe('RecordPage', () => {
	it('leads with the question, then data and history; answering says what was said', async () => {
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({
			data: {
				workflow: { id: 'wf_1', name: 'Order lifecycle', spaceId: 'sp' },
				steps: [],
				version: 1
			} as never,
			cursor: '1'
		});
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{ workflowId: 'wf_1', slug: null, name: null, description: null, stateSchema: SCHEMA }
			],
			cursor: '1'
		});
		const now = new Date().toISOString();
		vi.spyOn(core, 'queryRuns').mockImplementation(async (req) =>
			req.query.latestPerLabel
				? result(
						[
							'runId',
							'label',
							'status',
							'createdAt',
							'startedAt',
							'finishedAt',
							'updatedAt',
							'state'
						],
						[
							[
								'r2',
								'order-4708',
								'suspended',
								now,
								now,
								null,
								now,
								{ stage: 'paid', carrier: 'DHL', old: 'x' }
							]
						]
					)
				: result(
						['runId', 'status', 'createdAt', 'startedAt', 'finishedAt', 'updatedAt', 'state'],
						[
							['r2', 'suspended', now, now, null, now, { stage: 'paid', carrier: 'DHL' }],
							['r1', 'completed', now, now, now, now, { stage: 'new' }]
						],
						2
					)
		);
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: { content: [], totalElements: 0 } as never,
			cursor: '1'
		});
		vi.spyOn(core, 'run').mockResolvedValue({ data: { decisionId: 'd1' } as never, cursor: '1' });
		const decision = {
			id: 'd1',
			question: 'Ship order-4708 in two parts?',
			why: null,
			facts: [],
			status: 'open',
			answer: {
				kind: 'choice',
				field: 'decision',
				default: null,
				options: [
					{ value: 'split', label: 'Ship in two parts', effect: null },
					{ value: 'wait', label: 'Wait', effect: null }
				]
			}
		} as unknown as Decision;
		vi.spyOn(core, 'decision').mockResolvedValue({ data: decision, cursor: '1' });
		const answer = vi.spyOn(core, 'answer').mockResolvedValue({ data: {} as never, cursor: '1' });

		const screen = await render(RecordPage, { workflowId: 'wf_1', label: 'order-4708' });
		await hasText(screen.getByTestId('record-of'), 'Record of Order lifecycle');
		await expect.element(screen.getByRole('heading', { name: 'order-4708' })).toBeVisible();
		await hasText(screen.getByTestId('record-line'), 'Paid · DHL · updated just now');
		await hasText(screen.getByTestId('question'), 'Ship order-4708 in two parts?');
		await expect.element(screen.getByText('HISTORY · 2 RUNS, NEWEST FIRST')).toBeVisible();
		await expect.element(screen.getByText('Moved it to Paid, changed 1 more')).toBeVisible();
		await hasText(screen.getByTestId('older-fields'), 'Also saved by an older version: Old x.');
		await screen.getByRole('radio', { name: 'Raw' }).click();
		await hasText(screen.getByTestId('record-raw'), '"carrier": "DHL"');

		await screen.getByRole('button', { name: /Ship in two parts/ }).click();
		expect(answer).toHaveBeenCalledWith(decision, { decision: 'split' });
		await hasText(
			screen.getByTestId('answered'),
			'You answered “Ship in two parts”. The run carries on from here.'
		);
	});

	it('gates record removal on invocation_history:delete and calls core.removeRecords from RecordsView and RecordPage (P1-18)', async () => {
		// 1. Without invocation_history:delete permission, removal UI is hidden in RecordsView.
		session.me = {
			org_id: 'org_acme',
			user_id: 'u2',
			email: 'member@acme.example',
			name: 'Member',
			role: 'member',
			scope: 'all',
			permissions: { 'invocation_history:read': 'allow' }
		};
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{
					workflowId: 'wf_1',
					slug: 'orders',
					name: 'Orders',
					description: null,
					stateSchema: SCHEMA
				}
			],
			cursor: '1'
		});
		vi.spyOn(core, 'queryRuns').mockImplementation(async (req) =>
			req.query.groupBy ? result(['status', 'count'], [['completed', 3]]) : asRows(ROWS)
		);

		const gatedScreen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await expect.element(gatedScreen.getByTestId('record-row').first()).toBeVisible();
		expect(gatedScreen.container.querySelector('[data-testid="remove-record"]')).toBeNull();
		expect(gatedScreen.container.querySelector('[data-testid="select-record"]')).toBeNull();
		await gatedScreen.unmount();

		// 2. With invocation_history:delete, bulk selection + confirmation dialog calls core.removeRecords.
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: { 'invocation_history:delete': 'allow' }
		};
		const removeSpy = vi.spyOn(core, 'removeRecords').mockResolvedValue({
			removed: [
				{ label: 'order-4711', generation: 1, draining: 0 },
				{ label: 'order-4712', generation: 2, draining: 1 }
			]
		});

		const viewScreen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await expect.element(viewScreen.getByTestId('record-row').first()).toBeVisible();
		await viewScreen.getByTestId('select-record').nth(0).click();
		await viewScreen.getByTestId('select-record').nth(1).click();
		await viewScreen.getByTestId('remove-selected-records').click();
		await expect.element(viewScreen.getByTestId('remove-records-dialog')).toBeVisible();
		await viewScreen.getByTestId('remove-records-purge').click();
		await viewScreen.getByTestId('confirm-remove-records').click();

		expect(removeSpy).toHaveBeenCalledWith({
			workflow: 'wf_1',
			labels: ['order-4711', 'order-4712'],
			purge: true
		});
		await hasText(
			viewScreen.getByTestId('row-note'),
			'Removed 2 records (1 active run finishing).'
		);
		await viewScreen.unmount();

		// 3. RecordPage removal button calls core.removeRecords and navigates back to /records.
		removeSpy.mockClear();
		mockGoto.mockClear();
		removeSpy.mockResolvedValue({
			removed: [{ label: 'order-4711', generation: 1, draining: 0 }]
		});
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({
			data: {
				workflow: { id: 'wf_1', name: 'Orders', spaceId: 'sp' },
				steps: [],
				version: 1
			} as never,
			cursor: '1'
		});
		const now = new Date().toISOString();
		vi.spyOn(core, 'queryRuns').mockImplementation(async (req) =>
			req.query.latestPerLabel
				? result(
						[
							'runId',
							'label',
							'status',
							'createdAt',
							'startedAt',
							'finishedAt',
							'updatedAt',
							'state'
						],
						[['r1', 'order-4711', 'completed', now, now, now, now, { stage: 'paid' }]]
					)
				: result(
						['runId', 'status', 'createdAt', 'startedAt', 'finishedAt', 'updatedAt', 'state'],
						[],
						0
					)
		);
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: { content: [], totalElements: 0 } as never,
			cursor: '1'
		});
		vi.spyOn(core, 'run').mockResolvedValue({ data: { decisionId: null } as never, cursor: '1' });

		const pageScreen = await render(RecordPage, { workflowId: 'wf_1', label: 'order-4711' });
		await expect.element(pageScreen.getByTestId('remove-record-btn')).toBeVisible();
		await pageScreen.getByTestId('remove-record-btn').click();
		await expect.element(pageScreen.getByTestId('remove-record-dialog')).toBeVisible();
		await pageScreen.getByTestId('confirm-remove-record').click();

		expect(removeSpy).toHaveBeenCalledWith({
			workflow: 'wf_1',
			labels: ['order-4711'],
			purge: false
		});
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_1/records');
		await pageScreen.unmount();
	});

	it('supports clickable sorting, new filter ops, count_distinct, and unnest (R2-6)', async () => {
		mockGoto.mockImplementation(async (u: unknown) => {
			if (u instanceof URL) mockPage.url = u;
		});
		const richSchema: Record<string, SchemaField> = {
			...SCHEMA,
			parcels: {
				type: 'array',
				label: 'Parcels',
				items: {
					type: 'object',
					properties: {
						sku: { type: 'string', label: 'SKU' },
						qty: { type: 'integer', label: 'Qty' }
					}
				}
			}
		};
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{
					workflowId: 'wf_1',
					slug: 'orders',
					name: 'Orders',
					description: null,
					stateSchema: richSchema
				}
			],
			cursor: '1'
		});
		const qSpy = vi.spyOn(core, 'queryRuns').mockImplementation(async (req) => {
			if (req.query.groupBy && req.query.groupBy[0] === 'status') {
				return result(['status', 'count'], [['completed', 1]]);
			}
			if (req.query.groupBy) {
				return result(['state.stage', 'count', 'value'], [['paid', 2, 2]]);
			}
			return result(
				['runId', 'label', 'status', 'createdAt', 'startedAt', 'updatedAt', 'state', 'item'],
				[
					[
						'r1',
						'order-4711',
						'completed',
						new Date().toISOString(),
						new Date().toISOString(),
						new Date().toISOString(),
						{ stage: 'paid', total: 1500 },
						{ sku: 'SKU-99', qty: 3 }
					]
				],
				1
			);
		});

		const screen = await render(RecordsView, {
			workflowId: 'wf_1',
			workflowName: 'Orders',
			spaceId: 'sp'
		});
		await expect.element(screen.getByTestId('record-row').first()).toBeVisible();

		// Clickable sort header cycles desc -> url param
		await screen.getByTestId('sort-state.total').click();
		expect(String(mockGoto.mock.calls.at(-1)?.[0])).toContain('sort=state.total%3Adesc');

		// FilterBuilder includes IN / ENDS / [*] wildcard subfield
		await screen.getByTestId('add-filter').click();
		await screen.getByTestId('filter-field').selectOptions('state.parcels[*].sku');
		await screen.getByTestId('filter-op').selectOptions('in');
		await screen.getByTestId('filter-value').fill('SKU-1, SKU-99');
		await screen.getByTestId('filter-add').click();
		expect(String(mockGoto.mock.calls.at(-1)?.[0])).toContain('state.parcels%5B*%5D.sku');

		// Group + Distinct count on scalar text column
		await screen.getByTestId('group').click();
		await screen.getByTestId('group-state.stage').click();
		await expect.element(screen.getByTestId('agg-fn')).toBeVisible();
		await screen.getByTestId('agg-fn').selectOptions('count_distinct');
		expect(String(mockGoto.mock.calls.at(-1)?.[0])).toContain('agg=count_distinct');

		// Unnest rendering (Group popover is still open, so uncheck group-state.stage to return to table view)
		await screen.getByTestId('group-state.stage').click();
		await screen.getByTestId('group').click();
		await screen.getByTestId('unnest-select').selectOptions('state.parcels');
		await expect
			.poll(() => qSpy.mock.calls.some((c) => c[0].query.unnest === 'state.parcels'))
			.toBe(true);
		await expect.element(screen.getByTestId('records-table')).toMatchTextContent(/SKU-99/);
		await screen.unmount();
	});
});
