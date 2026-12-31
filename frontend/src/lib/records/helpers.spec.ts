import { describe, expect, it } from 'vitest';
import type { SchemaField } from '#lib/api/types.js';
import { cellOf, numberText, plainValue, shortDate } from './cells';
import { checkFilter, describeFilter, filterCondition, refusalWords, spellings } from './filters';
import {
	countKey,
	groupQuery,
	historyQuery,
	recordQuery,
	rowObjects,
	rowsQuery,
	skippedQuery,
	viewCondition
} from './query';
import {
	filterableColumns,
	groupable,
	recordColumns,
	sentenceCase,
	summaryColumns,
	unnestItemColumns,
	unnestableColumns,
	valueAt
} from './schema';
import { ordinal, startWords } from './settings';
import { countsByStatus, recordStatus, recordStatusLabel } from './status';
import { DEFAULT_VIEW, parseView, viewParams, withChange } from './view';
import { aRun, starter, whatItDid } from './words';

const SCHEMA: Record<string, SchemaField> = {
	stage: {
		type: 'string',
		label: 'Stage',
		enum: ['new', 'paid'],
		enumOptions: [{ value: 'paid', label: 'Paid' }]
	},
	customer: {
		type: 'object',
		label: 'Customer',
		properties: { name: { type: 'string', label: 'Customer' }, country: { type: 'string' } }
	},
	total: { type: 'number', label: 'Total', description: 'In EUR.' },
	updates: { type: 'integer' },
	items: { type: 'array', items: { type: 'string' } },
	parcels: { type: 'array', items: { type: 'object' } },
	meta: { type: 'object' },
	paid: { type: 'boolean' },
	shipped_on: { type: 'string', format: 'date' },
	note: { type: 'string' }
};
const cols = recordColumns(SCHEMA);
const col = (p: string) => cols.find((c) => c.path === p)!;

describe('record columns', () => {
	it('one per declared field in schema order; an object one level down gives its fields', () => {
		expect(cols.map((c) => c.path)).toEqual([
			'state.stage',
			'state.customer.name',
			'state.customer.country',
			'state.total',
			'state.updates',
			'state.items',
			'state.parcels',
			'state.meta',
			'state.paid',
			'state.shipped_on',
			'state.note'
		]);
		expect(col('state.customer.country')).toMatchObject({ label: 'Country', parent: 'Customer' });
		expect(col('state.shipped_on')).toMatchObject({ label: 'Shipped on', kind: 'date' });
		expect(col('state.stage').options).toEqual([
			{ value: 'new', label: 'New' },
			{ value: 'paid', label: 'Paid' }
		]);
		expect(col('state.total').description).toBe('In EUR.');
		expect(
			recordColumns({ b: { type: 'string', order: 2 }, a: { type: 'string', order: 1 } }).map(
				(c) => c.label
			)
		).toEqual(['A', 'B']);
	});

	it('names, values and groupable fields', () => {
		expect(sentenceCase('shippedOn')).toBe('Shipped on');
		expect(
			recordColumns({ c: { type: 'string', enum: ['UPS', 'in_transit'] } })[0].options.map(
				(o) => o.label
			)
		).toEqual(['UPS', 'In transit']);
		expect(valueAt({ customer: { name: 'Kessler' } }, ['customer', 'name'])).toBe('Kessler');
		expect(valueAt({ customer: 'x' }, ['customer', 'name'])).toBeUndefined();
		expect(groupable(cols).map((c) => c.label)).toEqual([
			'Stage',
			'Customer',
			'Country',
			'Paid',
			'Note'
		]);
		expect(summaryColumns(cols).map((c) => c.label)).toEqual(['Stage', 'Customer']);
	});
});

describe('cells', () => {
	it('numbers with two decimals, whole numbers for integers', () => {
		expect(cellOf(1500, col('state.total'))).toEqual({
			kind: 'text',
			text: '1,500.00',
			numeric: true
		});
		expect(cellOf(3, col('state.updates'))).toMatchObject({ text: '3' });
		expect(numberText(2.5)).toBe('2.50');
	});
	it('no value is a faint dash with a tooltip; another type says so', () => {
		expect(cellOf('', col('state.note'))).toEqual({ kind: 'none', tip: 'Note has no value yet.' });
		expect(cellOf([], col('state.items')).kind).toBe('none');
		const other = cellOf('1,240.00', col('state.total'));
		expect(other).toMatchObject({ kind: 'other', text: '1,240.00' });
		expect(other.kind === 'other' && other.tip).toBe(
			'An older version saved this as text, so sums and number filters skip it.'
		);
	});
	it('dates, yes / no, choices, chips, counts and fields', () => {
		const d = cellOf('2026-12-01T10:58:00Z', col('state.shipped_on'), 'UTC');
		expect(d).toMatchObject({ kind: 'text' });
		expect(d.kind === 'text' && d.tip).toContain('10:58');
		expect(shortDate('2025-12-01T10:00:00Z', 'UTC', new Date('2026-06-01'))).toBe('1 Dec 2025');
		expect(shortDate('2026-12-01T10:00:00Z', 'UTC', new Date('2026-06-01'))).toBe('1 Dec');
		expect(cellOf('2026-12-03', col('state.shipped_on'), 'America/Los_Angeles')).toMatchObject({
			tip: '3 Dec 2026'
		});
		expect(cellOf(true, col('state.paid'))).toMatchObject({ text: 'Yes' });
		expect(cellOf('paid', col('state.stage'))).toMatchObject({ text: 'Paid' });
		expect(cellOf(['a', 'b', 'c', 'd'], col('state.items'))).toMatchObject({
			kind: 'chips',
			shown: ['a', 'b'],
			more: 2
		});
		expect(cellOf([{}, {}, {}], col('state.parcels'))).toMatchObject({
			kind: 'count',
			text: '3 items'
		});
		expect(cellOf({ a: 1, b: 2 }, col('state.meta'))).toMatchObject({
			kind: 'fields',
			text: '2 fields'
		});
		expect(plainValue({ parcel: 1, ok: true })).toBe('Parcel: 1 · Ok: Yes');
	});
});

describe('filters', () => {
	it('catches a value the field cannot take before sending', () => {
		expect(checkFilter({ path: 'state.total', op: 'gte', value: 'abc' }, col('state.total'))).toBe(
			'Enter a number, like 1500.'
		);
		expect(
			checkFilter({ path: 'state.total', op: 'gte', value: '1,500' }, col('state.total'))
		).toBeNull();
		expect(
			checkFilter(
				{ path: 'state.total', op: 'between', value: '9', value2: '1' },
				col('state.total')
			)
		).toBe('Put the smaller number first.');
		expect(
			checkFilter({ path: 'state.shipped_on', op: 'after', value: 'x' }, col('state.shipped_on'))
		).toMatch(/Pick a date/);
		expect(
			checkFilter({ path: 'state.note', op: 'contains', value: ' ' }, col('state.note'))
		).toMatch(/Enter/);
		expect(checkFilter({ path: 'state.note', op: 'set' }, col('state.note'))).toBeNull();
	});

	it('maps each operator to the server condition', () => {
		const c = (f: Parameters<typeof filterCondition>[0]) => filterCondition(f, col(f.path));
		expect(c({ path: 'state.total', op: 'gte', value: '1,500' })).toEqual({
			op: 'GTE',
			arguments: ['state.total', 1500]
		});
		expect(c({ path: 'state.total', op: 'between', value: '1', value2: '2' })).toEqual({
			op: 'AND',
			arguments: [
				{ op: 'GTE', arguments: ['state.total', 1] },
				{ op: 'LTE', arguments: ['state.total', 2] }
			]
		});
		expect(c({ path: 'state.shipped_on', op: 'before', value: '2026-12-01' })).toEqual({
			op: 'LT',
			arguments: ['state.shipped_on', '2026-12-01T00:00:00.000Z']
		});
		expect(c({ path: 'state.note', op: 'notset' })).toEqual({
			op: 'IS_DEFINED',
			arguments: ['state.note', false]
		});
		expect(c({ path: 'state.note', op: 'empty' })).toEqual({
			op: 'IS_EMPTY',
			arguments: ['state.note']
		});
		expect(c({ path: 'state.paid', op: 'no' })).toEqual({
			op: 'EQ',
			arguments: ['state.paid', false]
		});
		expect(c({ path: 'state.items', op: 'has', value: 'Lamp' })).toEqual({
			op: 'CONTAINS',
			arguments: ['state.items', 'Lamp']
		});
		expect(c({ path: 'state.note', op: 'contains', value: 'lamp' })).toEqual({
			op: 'OR',
			arguments: [
				{ op: 'CONTAINS', arguments: ['state.note', 'lamp'] },
				{ op: 'CONTAINS', arguments: ['state.note', 'LAMP'] },
				{ op: 'CONTAINS', arguments: ['state.note', 'Lamp'] }
			]
		});
		expect(spellings('kessler outdoor')).toContain('Kessler Outdoor');
	});

	it('writes filters out in words, and refusals never raw', () => {
		expect(
			describeFilter({ path: 'state.total', op: 'gte', value: '1500' }, col('state.total'))
		).toBe('Total ≥ 1,500.00');
		expect(
			describeFilter({ path: 'state.stage', op: 'is', value: 'paid' }, col('state.stage'))
		).toBe('Stage is Paid');
		expect(describeFilter({ path: 'state.note', op: 'notset' }, col('state.note'))).toBe(
			'Note is not set'
		);
		expect(
			describeFilter({ path: 'state.note', op: 'contains', value: 'x' }, col('state.note'))
		).toBe('Note contains “x”');
		expect(refusalWords('CONTAINS reads text, and state.total is not')).toBe(
			'Contains and starts with work on text only.'
		);
		expect(refusalWords('weird')).not.toContain('weird');
	});

	it('supports ends, ne, gt, lt, notempty, in/notin with validation, and [*] array wildcards (R2-6)', () => {
		const fCols = filterableColumns({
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
		});
		const fCol = (p: string) => fCols.find((c) => c.path === p)!;

		expect(fCol('state.parcels[*].sku')).toMatchObject({
			label: 'SKU',
			parent: 'Parcels (any item)',
			kind: 'text'
		});
		expect(fCol('state.items[*]')).toMatchObject({
			label: 'Item',
			kind: 'text'
		});

		// Validation for in / notin
		expect(checkFilter({ path: 'state.total', op: 'in', value: '' }, col('state.total'))).toMatch(
			/numbers/
		);
		expect(
			checkFilter({ path: 'state.total', op: 'in', value: '10, nope' }, col('state.total'))
		).toMatch(/valid numbers/);
		expect(
			checkFilter(
				{ path: 'state.note', op: 'in', value: Array(1001).fill('a').join(',') },
				col('state.note')
			)
		).toMatch(/1000/);
		expect(
			checkFilter({ path: 'state.total', op: 'notin', value: '10, 20\n30' }, col('state.total'))
		).toBeNull();

		// Condition mapping
		expect(
			filterCondition({ path: 'state.note', op: 'ends', value: 'foo' }, col('state.note'))
		).toEqual({
			op: 'OR',
			arguments: [
				{ op: 'ENDS_WITH', arguments: ['state.note', 'foo'] },
				{ op: 'ENDS_WITH', arguments: ['state.note', 'FOO'] },
				{ op: 'ENDS_WITH', arguments: ['state.note', 'Foo'] }
			]
		});
		expect(
			filterCondition({ path: 'state.total', op: 'ne', value: '0' }, col('state.total'))
		).toEqual({ op: 'NE', arguments: ['state.total', 0] });
		expect(
			filterCondition({ path: 'state.total', op: 'gt', value: '10' }, col('state.total'))
		).toEqual({ op: 'GT', arguments: ['state.total', 10] });
		expect(
			filterCondition({ path: 'state.total', op: 'lt', value: '99' }, col('state.total'))
		).toEqual({ op: 'LT', arguments: ['state.total', 99] });
		expect(filterCondition({ path: 'state.items', op: 'notempty' }, col('state.items'))).toEqual({
			op: 'IS_NOT_EMPTY',
			arguments: ['state.items']
		});
		expect(
			filterCondition({ path: 'state.total', op: 'in', value: '10, 20' }, col('state.total'))
		).toEqual({ op: 'IN', arguments: ['state.total', [10, 20]] });
		expect(
			filterCondition({ path: 'state.note', op: 'notin', value: 'a\nb' }, col('state.note'))
		).toEqual({ op: 'NOT_IN', arguments: ['state.note', ['a', 'b']] });
		expect(
			filterCondition(
				{ path: 'state.parcels[*].sku', op: 'is', value: 'SKU-1' },
				fCol('state.parcels[*].sku')
			)
		).toEqual({ op: 'EQ', arguments: ['state.parcels[*].sku', 'SKU-1'] });
	});
});

describe('view in the address', () => {
	it('round-trips every part of the view and leaves defaults out', () => {
		const v = {
			...DEFAULT_VIEW,
			every: true,
			need: 'failed' as const,
			q: 'order-47',
			filters: [
				{ path: 'state.total', op: 'between' as const, value: '1', value2: '2' },
				{ path: 'state.note', op: 'set' as const }
			],
			match: 'any' as const,
			group: ['state.stage'],
			agg: { fn: 'count_distinct' as const, path: 'state.note' },
			sort: { path: 'state.total', desc: true },
			unnest: 'state.parcels',
			hidden: ['state.meta'],
			size: 100 as const,
			page: 2
		};
		const p = viewParams(v);
		expect(parseView(new URLSearchParams(p.toString()))).toEqual(v);
		expect(viewParams(DEFAULT_VIEW).toString()).toBe('');
		expect(parseView(new URLSearchParams('size=7&need=nope&f=bad&f=["x","zz"]'))).toEqual(
			DEFAULT_VIEW
		);
	});
	it('a narrowing or sort/unnest change goes back to the first page; columns keep it', () => {
		const v = { ...DEFAULT_VIEW, page: 3 };
		expect(withChange(v, { q: 'x' }).page).toBe(0);
		expect(withChange(v, { sort: { path: 'label', desc: false } }).page).toBe(0);
		expect(withChange(v, { unnest: 'state.parcels' }).page).toBe(0);
		expect(withChange(v, { hidden: ['a'] }).page).toBe(3);
		expect(withChange(v, { page: 4 }).page).toBe(4);
	});
});

describe('queries', () => {
	it('rows: latest per label, search, needs-you and filters, paged, count on demand', () => {
		const v = {
			...DEFAULT_VIEW,
			q: 'ord',
			need: 'queued' as const,
			filters: [
				{ path: 'state.total', op: 'gte' as const, value: '100' },
				{ path: 'state.total', op: 'gte' as const, value: 'oops' }
			],
			page: 1
		};
		const q = rowsQuery(v, cols, true);
		expect(q).toMatchObject({ latestPerLabel: true, limit: 50, offset: 50, count: true });
		expect(q.orderBy?.[0]).toEqual({ path: 'updatedAt', desc: true });
		const cond = viewCondition(v, cols)!;
		expect(cond.op).toBe('AND');
		expect(cond.arguments).toContainEqual({
			op: 'IN',
			arguments: ['status', ['queued', 'waiting', 'waiting_for_label']]
		});
		expect(cond.arguments).toContainEqual({ op: 'GTE', arguments: ['state.total', 100] });
		expect(JSON.stringify(cond)).not.toContain('oops');
		expect(rowsQuery(DEFAULT_VIEW, cols, false).count).toBeUndefined();
		expect(rowsQuery({ ...DEFAULT_VIEW, every: true }, cols, false)).toMatchObject({
			latestPerLabel: false,
			condition: { op: 'IS_DEFINED', arguments: ['label', true] },
			orderBy: [{ path: 'createdAt', desc: true }]
		});
		expect(countKey({ ...v, page: 9 })).toBe(countKey(v));
		expect(countKey({ ...v, sort: { path: 'state.total', desc: true } })).toBe(countKey(v));
		expect(countKey({ ...v, unnest: 'state.parcels' })).not.toBe(countKey(v));
	});
	it('supports sort orderBy, unnest, and count_distinct without skippedQuery (R2-6)', () => {
		const sorted = rowsQuery(
			{ ...DEFAULT_VIEW, sort: { path: 'state.total', desc: true }, unnest: 'state.parcels' },
			cols,
			false
		);
		expect(sorted.unnest).toBe('state.parcels');
		expect(sorted.select).toContain('item');
		expect(sorted.orderBy).toEqual([{ path: 'state.total', desc: true }]);

		const distinctGroup = {
			...DEFAULT_VIEW,
			group: ['state.stage'],
			agg: { fn: 'count_distinct' as const, path: 'state.note' }
		};
		expect(groupQuery(distinctGroup, cols)).toMatchObject({
			aggregates: [
				{ fn: 'count', as: 'count' },
				{ fn: 'count_distinct', path: 'state.note', as: 'value' }
			]
		});
		expect(skippedQuery(distinctGroup, cols)).toBeNull();

		const richSchema: Record<string, SchemaField> = {
			...SCHEMA,
			parcels: {
				type: 'array',
				label: 'Parcels',
				items: { type: 'object', properties: { sku: { type: 'string', label: 'SKU' } } }
			}
		};
		expect(unnestableColumns(richSchema).map((c) => c.path)).toEqual([
			'state.items',
			'state.parcels'
		]);
		expect(unnestItemColumns(richSchema, 'state.parcels')[0]).toMatchObject({
			path: 'item.sku',
			label: 'SKU',
			parent: 'Parcels'
		});
		expect(unnestItemColumns(richSchema, 'state.items')[0]).toMatchObject({
			path: 'item',
			kind: 'text'
		});
	});
	it('groups, skipped values, one record and its history', () => {
		const v = {
			...DEFAULT_VIEW,
			group: ['state.stage'],
			agg: { fn: 'avg' as const, path: 'state.total' }
		};
		expect(groupQuery(v, cols)).toMatchObject({
			groupBy: ['state.stage'],
			aggregates: [
				{ fn: 'count', as: 'count' },
				{ fn: 'avg', path: 'state.total', as: 'value' }
			],
			orderBy: [{ path: 'count', desc: true }]
		});
		expect(JSON.stringify(skippedQuery(v, cols))).toContain('"NOT"');
		expect(skippedQuery({ ...v, agg: null }, cols)).toBeNull();
		expect(recordQuery('a')).toMatchObject({
			latestPerLabel: true,
			condition: { op: 'EQ', arguments: ['label', 'a'] }
		});
		expect(historyQuery('a')).toMatchObject({ latestPerLabel: false, count: true });
		expect(rowObjects({ columns: ['a', 'b'], rows: [[1, 2]], hasMore: false })).toEqual([
			{ a: 1, b: 2 }
		]);
	});
});

describe('statuses and words', () => {
	it('engine words become the console run words', () => {
		expect(recordStatus('completed')).toBe('finished');
		expect(recordStatus('suspended')).toBe('waiting');
		expect(recordStatusLabel(recordStatus('suspended')).text).toBe('Waiting for an answer');
		expect(recordStatus('cancelled')).toBe('stopped');
		expect(
			countsByStatus([
				['completed', 3],
				['failed', 1],
				['pending', 2]
			])
		).toEqual({ finished: 3, failed: 1, starting: 2 });
	});
	it('names a run by who started it and when', () => {
		expect(starter('manual')).toBeNull();
		expect(starter('Shopify · order created')).toBe('Shopify');
		expect(starter('From Sales · order placed')).toBe('Sales');
		expect(starter('Every hour')).toBe('the schedule');
		expect(aRun('manual', '2026-11-30T10:58:00Z', 'UTC')).toBe('A run started by hand at 10:58');
		expect(aRun('Shopify · order created', '2026-11-30T10:58:00Z', 'UTC')).toBe(
			'A run Shopify started at 10:58'
		);
	});
	it('says what a run did to its record', () => {
		expect(whatItDid(undefined, { stage: 'new' }, cols)).toBe('Created it');
		expect(whatItDid({ stage: 'new', total: 1 }, { stage: 'paid', total: 2 }, cols)).toBe(
			'Moved it to Paid, changed 1 more'
		);
		expect(whatItDid({ total: 1 }, { total: 2, paid: true }, cols)).toBe('Changed Total and Paid');
		expect(whatItDid({ total: 1 }, { total: 1 }, cols)).toBe('Changed nothing');
	});
	it('says what starting a run will do under the settings', () => {
		const s = {
			labelConcurrency: 'queue' as const,
			carryStateForward: true,
			keepLatestPerLabel: false,
			labelRequired: false
		};
		const o = { label: 'order-1', inProgress: true, queued: 2, hasFinished: true };
		expect(startWords(s, o)).toContain('so this one waits too: 3rd in line.');
		expect(startWords({ ...s, labelConcurrency: 'allow' }, o)).toContain(
			'It runs at once, beside the run in progress.'
		);
		expect(startWords({ ...s, labelConcurrency: 'refuse' }, o)).toContain('would be turned away');
		expect(startWords({ ...s, labelConcurrency: 'once' }, { ...o, inProgress: false })).toContain(
			'already ran'
		);
		expect(startWords(null, o)).toContain('order-1');
		expect([1, 2, 3, 4, 11, 22].map(ordinal)).toEqual(['1st', '2nd', '3rd', '4th', '11th', '22nd']);
	});
});
