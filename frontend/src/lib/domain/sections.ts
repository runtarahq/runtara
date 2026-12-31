// Overview sections (06): at most five items, the most recently active; anything
// with a problem is always shown, above the cap.

export interface Capped<T> {
	shown: T[];
	total: number;
	hasMore: boolean;
}

export function capSection<T>(
	items: T[],
	opts: { isProblem: (t: T) => boolean; activeAt: (t: T) => string | null; cap?: number }
): Capped<T> {
	const cap = opts.cap ?? 5;
	const byActivity = [...items].sort((a, b) => compareRecent(opts.activeAt(a), opts.activeAt(b)));
	const problems = byActivity.filter(opts.isProblem);
	const rest = byActivity.filter((t) => !opts.isProblem(t));
	const room = Math.max(0, cap - problems.length);
	const shown = [...problems, ...rest.slice(0, room)];
	return { shown, total: items.length, hasMore: shown.length < items.length };
}

/** Most recent first; never-active last. */
export function compareRecent(a: string | null, b: string | null): number {
	if (a === b) return 0;
	if (a === null) return 1;
	if (b === null) return -1;
	return a < b ? 1 : -1;
}
