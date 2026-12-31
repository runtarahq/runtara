import { afterEach, describe, expect, it, vi } from 'vitest';
import { core } from '#lib/api/client.js';
import type { Page, WorkflowState, WorkflowSummary } from '#lib/api/types.js';
import { countRecordStores, loadRecordStores } from './record-stores';

function wf(id: string, name: string, lastRun = false): WorkflowSummary {
	return {
		id,
		name,
		spaceId: 'sp_mkt',
		spacePath: 'Marketing',
		tags: [],
		shares: [],
		owner: null,
		start: null,
		stepCount: 1,
		needsConnection: null,
		samplesReceived: 0,
		lastRun: lastRun ? { id: `run_${id}`, at: '2026-11-27T00:00:00Z', status: 'completed' } : null,
		latestFailedRunId: null,
		status: { tone: 'ok', text: 'Running' },
		needsAttention: false,
		runsToday: 0,
		updated: '2026-11-27T00:00:00Z'
	};
}

function pageOf<T>(content: T[]): Page<T> {
	return {
		content,
		number: 0,
		size: 500,
		totalElements: content.length,
		totalPages: 1,
		first: true,
		last: true,
		numberOfElements: content.length
	};
}

describe('record-stores (P1-18)', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('reads recordCount and updatedAt directly from runStates without firing POST /runs/query calls', async () => {
		const states: WorkflowState[] = [
			{
				workflowId: 'wf_orders',
				slug: 'orders',
				name: 'Orders',
				description: null,
				stateSchema: { customer: { type: 'string', label: 'Customer' } },
				recordCount: 12,
				updatedAt: '2026-11-28T10:00:00Z'
			},
			{
				workflowId: 'wf_zero',
				slug: 'zero',
				name: 'Zero',
				description: null,
				stateSchema: { stage: { type: 'string' } },
				recordCount: 0,
				updatedAt: null
			},
			{
				workflowId: 'wf_untyped',
				slug: null,
				name: null,
				description: null,
				stateSchema: {},
				recordCount: 3,
				updatedAt: '2026-11-28T09:00:00Z'
			},
			{
				workflowId: 'wf_unavailable',
				slug: 'unavail',
				name: 'Unavail',
				description: null,
				stateSchema: { id: { type: 'string', label: 'Id' } },
				recordCount: null,
				updatedAt: null
			}
		];
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: states, cursor: '1' });
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: pageOf([
				wf('wf_orders', 'Orders', true),
				wf('wf_zero', 'Zero', true),
				wf('wf_untyped', 'Untyped', false),
				wf('wf_unavailable', 'Unavailable', true)
			]),
			cursor: '1'
		});
		const querySpy = vi.spyOn(core, 'queryRuns');

		const cache = {};
		const res = await loadRecordStores({ spaceId: 'sp_mkt' }, 'default', cache);
		const countRes = await countRecordStores({ spaceId: 'sp_mkt' }, cache);

		expect(querySpy).not.toHaveBeenCalled();
		expect(countRes.data).toBe(3);
		expect(res.data.content.map((r) => [r.workflow.id, r.records, r.updatedAt, r.fields])).toEqual([
			['wf_orders', 12, '2026-11-28T10:00:00Z', ['Customer']],
			['wf_untyped', 3, '2026-11-28T09:00:00Z', []],
			['wf_unavailable', null, null, ['Id']]
		]);
	});

	it('falls back to POST /runs/query only when state.recordCount is undefined', async () => {
		vi.spyOn(core, 'runStates').mockResolvedValue({
			data: [
				{
					workflowId: 'wf_legacy',
					slug: null,
					name: null,
					description: null,
					stateSchema: { stage: { type: 'string', label: 'Stage' } }
				}
			],
			cursor: '1'
		});
		vi.spyOn(core, 'workflows').mockResolvedValue({
			data: pageOf([wf('wf_legacy', 'Legacy', true)]),
			cursor: '1'
		});
		const querySpy = vi.spyOn(core, 'queryRuns').mockResolvedValue({
			data: {
				columns: ['updatedAt'],
				rows: [['2026-11-28T08:00:00Z']],
				total: 7,
				hasMore: false
			},
			cursor: '1'
		});

		const res = await loadRecordStores({ spaceId: 'sp_mkt' }, 'default');
		expect(querySpy).toHaveBeenCalledTimes(1);
		expect(res.data.content).toHaveLength(1);
		expect(res.data.content[0]).toMatchObject({
			records: 7,
			updatedAt: '2026-11-28T08:00:00Z',
			fields: ['Stage']
		});
	});
});
