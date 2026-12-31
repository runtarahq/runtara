// The queries the Records screens ask (runtara docs/workflow-records.md): rows, counts, groups,
// one record and its history. Built from the view; paths are `state.<field>` or run columns.
import type { RunQueryRequest, RunQueryResult } from '#lib/api/types.js';
import type { Column } from './schema';
import type { Condition } from './filters';
import { allOf, anyOf, checkFilter, containsText, filterCondition } from './filters';
import { ENGINE_WORDS } from './status';
import type { RecordsView } from './view';

export type Query = RunQueryRequest['query'];

const LABELLED: Condition = { op: 'IS_DEFINED', arguments: ['label', true] };

/** The view's narrowing: search, the What needs you choice and the filters. */
export function viewCondition(v: RecordsView, cols: Column[]): Condition | undefined {
	const parts: Condition[] = [];
	if (v.every) parts.push(LABELLED);
	if (v.q.trim()) parts.push(containsText('label', v.q));
	if (v.need && v.need !== 'other') {
		const words = ENGINE_WORDS[v.need];
		parts.push(
			words.length === 1
				? { op: 'EQ', arguments: ['status', words[0]] }
				: { op: 'IN', arguments: ['status', words] }
		);
	}
	const byPath = new Map(cols.map((c) => [c.path, c]));
	const filters = v.filters.flatMap((f) => {
		const col = byPath.get(f.path);
		return col && !checkFilter(f, col) ? [filterCondition(f, col)] : [];
	});
	if (filters.length) parts.push(v.match === 'any' ? anyOf(filters) : allOf(filters)!);
	return allOf(parts);
}

/** One page of rows; `count` asks for the total (once per change of the query, 16). */
export function rowsQuery(v: RecordsView, cols: Column[], count: boolean): Query {
	const condition = viewCondition(v, cols);
	const defaultOrder = v.every
		? [{ path: 'createdAt', desc: true }]
		: [
				{ path: 'updatedAt', desc: true },
				{ path: 'label', desc: false }
			];
	return {
		latestPerLabel: !v.every,
		...(condition ? { condition } : {}),
		...(v.unnest ? { unnest: v.unnest } : {}),
		select: v.unnest
			? ['runId', 'label', 'status', 'createdAt', 'startedAt', 'updatedAt', 'state', 'item']
			: ['runId', 'label', 'status', 'createdAt', 'startedAt', 'updatedAt', 'state'],
		orderBy: v.sort ? [{ path: v.sort.path, desc: v.sort.desc }] : defaultOrder,
		limit: v.size,
		offset: v.page * v.size,
		...(count ? { count: true } : {})
	};
}

/** What the total depends on: the query without its page or sort. */
export function countKey(v: RecordsView): string {
	return JSON.stringify([
		v.every,
		v.need,
		v.q.trim(),
		v.filters,
		v.match,
		v.group,
		v.agg,
		v.unnest
	]);
}

/** One row per group, with its count and the chosen aggregate, largest first. */
export function groupQuery(v: RecordsView, cols: Column[]): Query {
	const condition = viewCondition(v, cols);
	return {
		latestPerLabel: !v.every,
		...(condition ? { condition } : {}),
		...(v.unnest ? { unnest: v.unnest } : {}),
		groupBy: v.group,
		aggregates: [
			{ fn: 'count', as: 'count' },
			...(v.agg ? [{ fn: v.agg.fn, path: v.agg.path, as: 'value' }] : [])
		],
		orderBy: [{ path: 'count', desc: true }],
		limit: 1000
	};
}

/** Per group, how many values of the aggregated field are not numbers (left out of sums). */
export function skippedQuery(v: RecordsView, cols: Column[]): Query | null {
	if (!v.agg || v.agg.fn === 'count_distinct') return null;
	const p = v.agg.path;
	const base = viewCondition(v, cols);
	const notNumber: Condition = {
		op: 'AND',
		arguments: [
			{ op: 'IS_DEFINED', arguments: [p, true] },
			{ op: 'NOT', arguments: [{ op: 'GTE', arguments: [p, -1e300] }] }
		]
	};
	return {
		latestPerLabel: !v.every,
		...(v.unnest ? { unnest: v.unnest } : {}),
		condition: base ? { op: 'AND', arguments: [base, notNumber] } : notNumber,
		groupBy: v.group,
		aggregates: [{ fn: 'count', as: 'skipped' }],
		limit: 1000
	};
}

/** The latest runs' statuses, for the What needs you line. */
export function statusQuery(): Query {
	return {
		latestPerLabel: true,
		groupBy: ['status'],
		aggregates: [{ fn: 'count', as: 'count' }],
		limit: 100
	};
}

/** How many records (labels) there are, for the tab. */
export function recordCountQuery(): Query {
	return { latestPerLabel: true, select: ['label'], limit: 1, count: true };
}

/** How many runs the workflow has, labelled or not (for No records yet). */
export function runCountQuery(): Query {
	return { latestPerLabel: false, select: ['runId'], limit: 1, count: true };
}

/** One record: its label's latest run. */
export function recordQuery(label: string): Query {
	return {
		latestPerLabel: true,
		condition: { op: 'EQ', arguments: ['label', label] },
		select: [
			'runId',
			'label',
			'status',
			'createdAt',
			'startedAt',
			'finishedAt',
			'updatedAt',
			'state'
		],
		limit: 1
	};
}

/** A record's runs, newest first. */
export function historyQuery(label: string): Query {
	return {
		latestPerLabel: false,
		condition: { op: 'EQ', arguments: ['label', label] },
		select: ['runId', 'status', 'createdAt', 'startedAt', 'finishedAt', 'updatedAt', 'state'],
		orderBy: [{ path: 'createdAt', desc: true }],
		limit: 100,
		count: true
	};
}

/** Rows as objects keyed by column. */
export function rowObjects(r: RunQueryResult): Record<string, unknown>[] {
	return r.rows.map((row) => Object.fromEntries(r.columns.map((c, i) => [c, row[i]])));
}
