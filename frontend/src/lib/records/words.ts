// Runs named by who started them and when, never by id (01, 16), and what a run did to its
// record, in words.
import { clock } from '#lib/domain/format.js';
import { isEmptyValue, plainValue } from './cells';
import type { Column } from './schema';
import { valueAt } from './schema';

/** "Shopify · order created" → "Shopify"; a schedule, an email; by hand → null. */
export function starter(startedBy: string | null | undefined): string | null {
	const s = (startedBy ?? '').trim();
	if (!s || /^(manual|started by hand|by hand|api)$/i.test(s)) return null;
	if (/^every /i.test(s)) return 'the schedule';
	if (/^email\b/i.test(s)) return 'an email';
	if (/^request\b/i.test(s)) return 'a request';
	const head = s
		.split(' · ')[0]
		.replace(/^from /i, '')
		.trim();
	return head || null;
}

/** "A run Shopify started at 10:58", "A run started by hand at 10:58". */
export function aRun(startedBy: string | null | undefined, startedAt: string, tz?: string): string {
	const who = starter(startedBy);
	const at = clock(startedAt, tz);
	return who ? `A run ${who} started at ${at}` : `A run started by hand at ${at}`;
}

/** "Shopify, 10:58", "By hand, 10:58" for a history line. */
export function whoStarted(startedBy: string | null | undefined): string {
	const who = starter(startedBy);
	if (!who) return 'By hand';
	return who.charAt(0).toUpperCase() + who.slice(1);
}

/**
 * What a run did to the record, from its state and the run before it: "created it",
 * "moved it to Paid", "changed Total and Carrier", "changed nothing".
 */
export function whatItDid(prev: unknown, cur: unknown, cols: Column[]): string {
	if (prev === undefined) return cur && Object.keys(cur).length ? 'Created it' : '';
	const changed = cols.filter(
		(c) =>
			JSON.stringify(valueAt(prev, c.keys) ?? null) !== JSON.stringify(valueAt(cur, c.keys) ?? null)
	);
	if (!changed.length) return 'Changed nothing';
	const moved = changed.find((c) => c.kind === 'choice' && !isEmptyValue(valueAt(cur, c.keys)));
	if (moved) {
		const v = valueAt(cur, moved.keys);
		const name = moved.options.find((o) => o.value === String(v))?.label ?? plainValue(v);
		const rest = changed.length - 1;
		return `Moved it to ${name}${rest ? `, changed ${rest} more` : ''}`;
	}
	const names = changed.slice(0, 2).map((c) => c.label);
	const more = changed.length - names.length;
	return `Changed ${names.join(' and ')}${more ? ` and ${more} more` : ''}`;
}
