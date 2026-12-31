// Sorting and filtering spaces on an overview (05): the same for cards and table.
import type { Rollup, Space, SpaceRow } from '#lib/api/types.js';

export type SpaceSort = 'attention' | 'runs' | 'name';
export type SpaceShow = 'all' | 'attention';

export function needsAttention(r: Rollup): boolean {
	return r.failing > 0 || r.waiting > 0;
}

/** Attention: failing, then waiting, then busiest. Runs: busiest first. A–Z by name. */
export function sortSpaces(rows: SpaceRow[], sort: SpaceSort): SpaceRow[] {
	const byName = (a: SpaceRow, b: SpaceRow) => a.space.name.localeCompare(b.space.name);
	const out = [...rows];
	if (sort === 'name') return out.sort(byName);
	if (sort === 'runs')
		return out.sort((a, b) => b.rollup.runsToday - a.rollup.runsToday || byName(a, b));
	return out.sort(
		(a, b) =>
			b.rollup.failing - a.rollup.failing ||
			b.rollup.waiting - a.rollup.waiting ||
			b.rollup.runsToday - a.rollup.runsToday ||
			byName(a, b)
	);
}

export function filterSpaces(rows: SpaceRow[], show: SpaceShow): SpaceRow[] {
	return show === 'attention' ? rows.filter((r) => needsAttention(r.rollup)) : rows;
}

/** "Finance · Create invoice · 49", plus " + N" for more targets (05). */
export function handsWorkTo(r: Rollup): string | null {
	const [first, ...rest] = r.handsWorkTo;
	if (!first) return null;
	const head = `${first.toSpaceName} · ${first.workflowName} · ${first.countToday}`;
	return rest.length ? `${head} + ${rest.length}` : head;
}

/** An overview with one space replaced where it is listed (its icon changed). */
export function withSpace<D extends { children: SpaceRow[] }>(d: D, space: Space): D {
	if (!d.children.some((c) => c.space.id === space.id)) return d;
	return { ...d, children: d.children.map((c) => (c.space.id === space.id ? { ...c, space } : c)) };
}
