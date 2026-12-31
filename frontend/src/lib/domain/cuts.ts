// Cutting a view (07): what the grouped view and the narrowed view say.
import type { GroupRow } from '#lib/api/types.js';

/** Flattens nested rows with their depth, for one table. */
export function flattenGroups(rows: GroupRow[], depth = 0): { row: GroupRow; depth: number }[] {
	return rows.flatMap((row) => [{ row, depth }, ...flattenGroups(row.children, depth + 1)]);
}

/** The footnote: "EMEA includes everything in DACH, CEE, Nordics and UK. …" */
export function groupFootnote(rows: GroupRow[], noun: string, noneLabel: string): string {
	const parent = rows.find((r) => r.value && r.children.length);
	const parts: string[] = [];
	if (parent) {
		const names = parent.children.map((c) => c.label);
		const list =
			names.length > 1 ? `${names.slice(0, -1).join(', ')} and ${names.at(-1)}` : names[0];
		parts.push(`${parent.label} includes everything in ${list}.`);
	}
	parts.push(`${noneLabel} is work that is not tagged with any ${noun}.`);
	return parts.join(' ');
}

/** "Tagged both Marketing and DACH · 3 workflows · 141 runs today". */
export function cutLine(
	space: string,
	value: string,
	workflows: number,
	runsToday: number
): string {
	const wf = `${workflows} ${workflows === 1 ? 'workflow' : 'workflows'}`;
	const runs = `${runsToday.toLocaleString('en-US')} ${runsToday === 1 ? 'run' : 'runs'} today`;
	return `Tagged both ${space} and ${value} · ${wf} · ${runs}`;
}

/**
 * Long lists in a cut are grouped by the space's own sub-spaces (07): the
 * first segment of where each thing lives; "" is directly in the space.
 * Grouping starts at `min` items and needs more than one group.
 */
export function groupBySubSpace<T extends { spacePath: string }>(
	items: T[],
	min = 8
): { key: string; items: T[] }[] | null {
	if (items.length < min) return null;
	const groups = new Map<string, T[]>();
	for (const it of items) {
		const key = it.spacePath.split(' › ')[0] ?? '';
		groups.set(key, [...(groups.get(key) ?? []), it]);
	}
	if (groups.size < 2) return null;
	return [...groups]
		.sort(([a], [b]) => (a === '' ? -1 : b === '' ? 1 : a.localeCompare(b)))
		.map(([key, list]) => ({ key, items: list }));
}
