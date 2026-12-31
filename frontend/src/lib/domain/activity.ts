// Activity rules (09): which runs a filter shows, where a row leads, and the plain-words empty states.
import type { RunFilter, RunRange, RunStatus, RunSummary } from '#lib/api/types.js';
import { isTurnedAway, type LabelledRun } from '#lib/run/run-label.js';

export function matchesRunFilter(status: RunStatus, show: RunFilter): boolean {
	switch (show) {
		case 'all':
			return true;
		case 'turned_away':
			return status === 'failed';
		case 'suspended':
			return status === 'suspended' || status === 'paused';
		case 'running':
			return status === 'running' || status === 'retrying';
		case 'completed':
			return status === 'completed' || status === 'sample';
		default:
			return status === show;
	}
}

/** Whether a run matches an Activity filter, keeping turned-away runs out of Failed. */
export function matchesRunShow(run: LabelledRun, show: RunFilter): boolean {
	if (show === 'turned_away') return isTurnedAway(run);
	if (show === 'failed') return matchesRunFilter(run.status, show) && !isTurnedAway(run);
	return matchesRunFilter(run.status, show);
}

/** A failed row opens run detail; a waiting row opens the decision; others open their run. */
export function runHref(run: RunSummary): string {
	if (run.status === 'suspended' && run.decisionId) return `/waiting?d=${run.decisionId}`;
	return `/runs/${run.id}`;
}

export function noMatches(range: RunRange): string {
	if (range === 'yesterday') return 'No runs like that yesterday.';
	if (range === '7d') return 'No runs like that in the last 7 days.';
	if (range === 'custom') return 'No runs like that in these dates.';
	return 'No runs like that today.';
}

/** Inserts or replaces a run in a newest-first list, keeping only what the filter shows. */
export function applyRun(
	list: RunSummary[],
	run: LabelledRun,
	show: RunFilter,
	isNew: boolean
): RunSummary[] {
	const i = list.findIndex((r) => r.id === run.id);
	const keep = matchesRunShow(run, show);
	if (i === -1) {
		if (!keep) return list;
		if (isNew) return [run, ...list];
		const at = Date.parse(run.startedAt);
		if (Number.isNaN(at)) return [run, ...list];
		const pos = list.findIndex((r) => {
			const rAt = Date.parse(r.startedAt);
			return Number.isNaN(rAt) || rAt <= at;
		});
		if (pos === -1) return [...list, run];
		return [...list.slice(0, pos), run, ...list.slice(pos)];
	}
	if (!keep) return list.filter((r) => r.id !== run.id);
	const next = [...list];
	next[i] = run;
	return next;
}

/** Whether a run belongs in Activity under these filters (search, workflow, label, status, dates). */
export function matchesQuery(
	run: LabelledRun,
	q: {
		show?: RunFilter;
		search?: string;
		workflowId?: string;
		runLabel?: string;
		createdFrom?: string;
		createdTo?: string;
	}
): boolean {
	if (q.show && !matchesRunShow(run, q.show)) return false;
	if (q.workflowId && run.workflowId !== q.workflowId) return false;
	if (q.runLabel && run.runLabel !== q.runLabel) return false;
	const needle = q.search?.trim().toLowerCase();
	if (
		needle &&
		!`${run.runLabel ?? ''} ${run.workflowName} ${run.id}`.toLowerCase().includes(needle)
	)
		return false;
	const at = Date.parse(run.startedAt);
	if (q.createdFrom && at < Date.parse(q.createdFrom)) return false;
	if (q.createdTo && at >= Date.parse(q.createdTo)) return false;
	return true;
}

function startOfDateInZone(
	dateStr: string,
	addDays: number,
	timeZone?: string
): string | undefined {
	const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(dateStr.trim());
	if (!m) return undefined;
	const base = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]) + addDays));
	const y = base.getUTCFullYear();
	const mo = base.getUTCMonth();
	const d = base.getUTCDate();
	if (!timeZone) {
		const local = new Date(y, mo, d, 0, 0, 0, 0);
		return Number.isNaN(local.getTime()) ? undefined : local.toISOString();
	}
	try {
		const fmt = new Intl.DateTimeFormat('en-US', {
			timeZone,
			hour12: false,
			year: 'numeric',
			month: '2-digit',
			day: '2-digit',
			hour: '2-digit',
			minute: '2-digit',
			second: '2-digit'
		});
		const wallUtc = (ms: number) => {
			const parts = fmt.formatToParts(new Date(ms));
			const get = (t: string) => Number(parts.find((p) => p.type === t)?.value ?? 0);
			return Date.UTC(
				get('year'),
				get('month') - 1,
				get('day'),
				get('hour') % 24,
				get('minute'),
				get('second')
			);
		};
		const target = Date.UTC(y, mo, d, 0, 0, 0);
		const t1 = target - (wallUtc(target) - target);
		const t2 = target - (wallUtc(t1) - t1);
		if (wallUtc(t2) === target && wallUtc(t2 - 1000) < target) {
			return new Date(t2).toISOString();
		}
		// Midnight DST transitions (e.g., 00:00 -> 01:00 spring-forward or 01:00 -> 00:00 fall-back):
		// find the earliest second in [target - 24h, target + 24h] whose wall time is >= target.
		let lo = -86_400;
		let hi = 86_400;
		while (lo < hi) {
			const mid = lo + Math.floor((hi - lo) / 2);
			if (wallUtc(target + mid * 1000) >= target) {
				hi = mid;
			} else {
				lo = mid + 1;
			}
		}
		return new Date(target + lo * 1000).toISOString();
	} catch {
		const local = new Date(y, mo, d, 0, 0, 0, 0);
		return Number.isNaN(local.getTime()) ? undefined : local.toISOString();
	}
}

/** A custom range from two dates (yyyy-mm-dd, in the workspace time zone): start of first to end of second. */
export function customRange(
	from: string,
	to: string,
	timeZone?: string
): { createdFrom?: string; createdTo?: string } {
	return {
		createdFrom: from ? startOfDateInZone(from, 0, timeZone) : undefined,
		createdTo: to ? startOfDateInZone(to, 1, timeZone) : undefined
	};
}

/** Instant bounds for `today`, `yesterday`, `7d`, or `custom` in the workspace time zone. */
export function rangeBounds(
	range: RunRange,
	from: string,
	to: string,
	timeZone?: string
): { createdFrom?: string; createdTo?: string } {
	if (range === 'custom') return customRange(from, to, timeZone);
	if (range !== 'today' && range !== 'yesterday' && range !== '7d') return {};
	let todayYmd: string;
	try {
		todayYmd = new Intl.DateTimeFormat('en-CA', {
			timeZone,
			year: 'numeric',
			month: '2-digit',
			day: '2-digit'
		}).format(new Date());
	} catch {
		todayYmd = new Intl.DateTimeFormat('en-CA', {
			year: 'numeric',
			month: '2-digit',
			day: '2-digit'
		}).format(new Date());
	}
	if (range === 'yesterday') {
		return {
			createdFrom: startOfDateInZone(todayYmd, -1, timeZone),
			createdTo: startOfDateInZone(todayYmd, 0, timeZone)
		};
	}
	return {
		createdFrom: startOfDateInZone(todayYmd, range === '7d' ? -6 : 0, timeZone)
	};
}
