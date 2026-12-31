// The Records view lives in the page address, so a link shares it (16, "Saved views").
import type { Filter, FilterOp } from './filters';
import { OP_WORDS } from './filters';
import type { RecordStatus } from './status';

export type AggregateFn = 'count_distinct' | 'sum' | 'avg' | 'min' | 'max';
export const PAGE_SIZES = [50, 100, 500, 1000] as const;
export type PageSize = (typeof PAGE_SIZES)[number];
export const NEEDS: RecordStatus[] = ['failed', 'waiting', 'running', 'starting', 'queued'];

export interface RecordsSort {
	path: string;
	desc: boolean;
}

export interface RecordsView {
	/** Every run instead of one row per label. */
	every: boolean;
	/** A part of the What needs you line, narrowing the table. */
	need: RecordStatus | null;
	q: string;
	filters: Filter[];
	match: 'all' | 'any';
	group: string[];
	agg: { fn: AggregateFn; path: string } | null;
	sort: RecordsSort | null;
	unnest: string | null;
	hidden: string[];
	size: PageSize;
	page: number;
}

export const DEFAULT_VIEW: RecordsView = {
	every: false,
	need: null,
	q: '',
	filters: [],
	match: 'all',
	group: [],
	agg: null,
	sort: null,
	unnest: null,
	hidden: [],
	size: 50,
	page: 0
};

const AGGS: AggregateFn[] = ['count_distinct', 'sum', 'avg', 'min', 'max'];
const list = (s: string | null) => (s ? s.split(',').filter(Boolean) : []);

function parseSort(raw: string | null): RecordsSort | null {
	if (!raw) return null;
	const idx = raw.lastIndexOf(':');
	if (idx <= 0) return null;
	const path = raw.slice(0, idx).trim();
	const dir = raw.slice(idx + 1).trim();
	if (!path || (dir !== 'asc' && dir !== 'desc')) return null;
	return { path, desc: dir === 'desc' };
}

function parseFilter(raw: string): Filter | null {
	try {
		const a = JSON.parse(raw) as unknown;
		if (!Array.isArray(a) || typeof a[0] !== 'string' || typeof a[1] !== 'string') return null;
		if (!(a[1] in OP_WORDS)) return null;
		const f: Filter = { path: a[0], op: a[1] as FilterOp };
		if (a[2] !== undefined && a[2] !== null) f.value = String(a[2]);
		if (a[3] !== undefined && a[3] !== null) f.value2 = String(a[3]);
		return f;
	} catch {
		return null;
	}
}

export function parseView(p: Pick<URLSearchParams, 'get' | 'getAll'>): RecordsView {
	const size = Number(p.get('size'));
	const page = Number(p.get('page'));
	const [fn, path] = (p.get('agg') ?? '').split(':');
	const need = p.get('need') as RecordStatus | null;
	const unnestRaw = p.get('unnest')?.trim() ?? '';
	return {
		every: p.get('runs') === 'every',
		need: need && NEEDS.includes(need) ? need : null,
		q: p.get('q') ?? '',
		filters: p.getAll('f').flatMap((raw) => parseFilter(raw) ?? []),
		match: p.get('match') === 'any' ? 'any' : 'all',
		group: list(p.get('group')),
		agg: AGGS.includes(fn as AggregateFn) && path ? { fn: fn as AggregateFn, path } : null,
		sort: parseSort(p.get('sort')),
		unnest: unnestRaw.startsWith('state.') ? unnestRaw : null,
		hidden: list(p.get('hide')),
		size: (PAGE_SIZES as readonly number[]).includes(size) ? (size as PageSize) : 50,
		page: Number.isInteger(page) && page > 1 ? page - 1 : 0
	};
}

/** The view's search parameters, leaving out what is the default. */
export function viewParams(v: RecordsView): URLSearchParams {
	const p = new URLSearchParams();
	if (v.every) p.set('runs', 'every');
	if (v.need) p.set('need', v.need);
	if (v.q.trim()) p.set('q', v.q.trim());
	for (const f of v.filters) {
		const a: unknown[] = [f.path, f.op];
		if (f.value !== undefined) a.push(f.value);
		if (f.value2 !== undefined) a.push(f.value2);
		p.append('f', JSON.stringify(a));
	}
	if (v.match === 'any' && v.filters.length > 1) p.set('match', 'any');
	if (v.group.length) p.set('group', v.group.join(','));
	if (v.group.length && v.agg) p.set('agg', `${v.agg.fn}:${v.agg.path}`);
	if (v.sort) p.set('sort', `${v.sort.path}:${v.sort.desc ? 'desc' : 'asc'}`);
	if (v.unnest) p.set('unnest', v.unnest);
	if (v.hidden.length) p.set('hide', v.hidden.join(','));
	if (v.size !== 50) p.set('size', String(v.size));
	if (v.page > 0) p.set('page', String(v.page + 1));
	return p;
}

/** A change that narrows or reshapes the table starts again at its first page. */
export function withChange(v: RecordsView, change: Partial<RecordsView>): RecordsView {
	const keepsPage = Object.keys(change).every((k) => k === 'page' || k === 'hidden');
	return { ...v, ...change, page: keepsPage ? (change.page ?? v.page) : 0 };
}

/** Anything narrowing the records (not paging or columns). */
export function isNarrowed(v: RecordsView): boolean {
	return !!(v.q.trim() || v.filters.length || v.need);
}
