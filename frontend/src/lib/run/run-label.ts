// Runs and their labels (spec 16, "Runs waiting for their label, and runs turned away"): a run
// waiting its turn, a start turned away, and the run either one is about. A run is named by who
// started it and when, never by its id (01).
import type { RunDetail, RunFilter, RunSummary, TerminationType } from '#lib/api/types.js';
import { clock } from '#lib/domain/format.js';
import { personName } from '#lib/app/people.svelte.js';

/**
 * A run as a list or the detail gives it. The list's summary leaves out the label fields today
 * (runtara `RunSummary`), so each is optional here and read when the server sends it.
 */
export type LabelledRun = RunSummary & {
	terminationType?: TerminationType | null;
	executionPhase?: RunDetail['executionPhase'];
	waitingFor?: RunDetail['waitingFor'];
	error?: string | null;
};

export interface TurnedAway {
	/** `held`: another run had the label (Turn it away, or Only once while one runs). `used`: Only once. */
	why: 'held' | 'used';
	label: string;
	/** The run that held the label, when the server named it. */
	holder: string | null;
}

// The engine's refusals (runtara-environment `StartRejection`), as the server passes them on.
const HELD = /run label '(.*)' is held by run ([^\s,]+)/;
const USED = /a run with label '(.*)' has completed/;

/** Why a start was turned away for its label, or null when it was not. */
export function turnedAway(run: LabelledRun): TurnedAway | null {
	const text = `${run.statusText ?? ''} ${run.error ?? ''}`;
	const held = HELD.exec(text);
	const used = held ? null : USED.exec(text);
	if (run.terminationType !== 'label_refused' && !held && !used) return null;
	if (run.status !== 'failed' && run.terminationType !== 'label_refused') return null;
	if (used) return { why: 'used', label: run.runLabel || used[1], holder: null };
	return { why: 'held', label: run.runLabel || held?.[1] || '', holder: held?.[2] ?? null };
}

export function isTurnedAway(run: LabelledRun): boolean {
	return turnedAway(run) !== null;
}

export function isWaitingTurn(run: LabelledRun): boolean {
	return run.executionPhase === 'waiting_for_label';
}

/** 1 → "1st", 2 → "2nd", 11 → "11th", 23 → "23rd". */
export function ordinal(n: number): string {
	const mod100 = n % 100;
	if (mod100 >= 11 && mod100 <= 13) return `${n}th`;
	switch (n % 10) {
		case 1:
			return `${n}st`;
		case 2:
			return `${n}nd`;
		case 3:
			return `${n}rd`;
		default:
			return `${n}th`;
	}
}

/** "12 Nov". */
export function dayWords(iso: string, timeZone?: string): string {
	return new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', timeZone }).format(
		new Date(iso)
	);
}

function ymd(iso: string, timeZone?: string): string {
	return new Intl.DateTimeFormat('en-CA', { timeZone }).format(new Date(iso));
}

/** "10:58" today, "12 Nov 10:58" another day. */
export function whenWords(iso: string, timeZone?: string, now = Date.now()): string {
	const time = clock(iso, timeZone);
	return ymd(iso, timeZone) === ymd(new Date(now).toISOString(), timeZone)
		? time
		: `${dayWords(iso, timeZone)} ${time}`;
}

/** Who started a run, as the subject of "… started at 10:58"; null when a person did, by hand. */
export function starterWords(startedBy: string | null | undefined): string | null {
	const raw = (startedBy ?? '').trim();
	switch (raw.toLowerCase()) {
		case '':
		case 'manual':
		case 'by hand':
			return null;
		case 'schedule':
		case 'scheduled':
			return 'the schedule';
		case 'webhook':
			return 'a start address';
		case 'child_run':
			return 'another workflow';
		default:
			return raw;
	}
}

/** Who started a run, for a column: the person's name, else what started it ("Schedule"). */
export function starterColumn(run: Pick<RunSummary, 'startedBy' | 'startedByUser'>): string {
	const person = personName(run.startedByUser);
	if (person) return person;
	const words = starterWords(run.startedBy);
	if (!words) return run.startedByUser ? 'Someone' : 'By hand';
	const bare = words.replace(/^(the|a|an) /, '');
	return bare.charAt(0).toUpperCase() + bare.slice(1);
}

/**
 * A run in a sentence: "the run Shopify started at 10:58", "the run started by hand at 10:58",
 * "a run Shopify started on 12 Nov at 10:58" (`article: 'a'`).
 */
export function runPhrase(
	run: Pick<RunSummary, 'startedBy' | 'startedAt' | 'startedByUser'>,
	opts: { timeZone?: string; now?: number; article?: 'the' | 'a' } = {}
): string {
	const when = whenWords(run.startedAt, opts.timeZone, opts.now);
	const at = when.includes(' ') ? `on ${when.replace(/ (\d\d:\d\d)$/, ' at $1')}` : `at ${when}`;
	const who = personName(run.startedByUser) ?? starterWords(run.startedBy);
	const article = opts.article ?? 'the';
	return who ? `${article} run ${who} started ${at}` : `${article} run started by hand ${at}`;
}

/** "the 10:58 run", "the 12 Nov 10:58 run". */
export function shortRunName(
	run: Pick<RunSummary, 'startedAt'>,
	timeZone?: string,
	now?: number
): string {
	return `the ${whenWords(run.startedAt, timeZone, now)} run`;
}

/** "Behind the 10:58 run · 1st in line"; without the holder, "1st in line". */
export function waitingLine(
	holder: Pick<RunSummary, 'startedAt'> | null,
	ahead: number,
	timeZone?: string,
	now?: number
): string {
	const place = `${ordinal(ahead + 1)} in line`;
	if (!holder) return place;
	const name = shortRunName(holder, timeZone, now);
	return `Behind ${name} · ${place}`;
}

/** The reason under a turned-away row: "ORD-1001 was in use by another run". */
export function turnedAwayReason(t: TurnedAway, usedOn?: string | null, timeZone?: string): string {
	if (t.why === 'used') {
		return usedOn
			? `${t.label} already ran, on ${dayWords(usedOn, timeZone)}`
			: `${t.label} already ran`;
	}
	return `${t.label} was in use by another run`;
}

/** Run detail's Ended row. */
export function turnedAwayEnded(t: TurnedAway): string {
	return t.why === 'used' ? 'Turned away: label already done' : 'Turned away: label in use';
}

/** Run detail's explanation for a run turned away. */
export function turnedAwayExplanation(
	t: TurnedAway,
	other: Pick<RunSummary, 'startedBy' | 'startedAt'> | null,
	timeZone?: string,
	now?: number
): string {
	const tail = 'Nothing ran and nothing changed. This is not a failure of the workflow.';
	if (t.why === 'used') {
		const when = other ? `, on ${dayWords(other.startedAt, timeZone)}` : '';
		return `Turned away because ${t.label} already ran${when}. This workflow runs each label only once (Only once). ${tail}`;
	}
	const by = other ? `, by ${runPhrase(other, { timeZone, now, article: 'a' })}` : '';
	return `Turned away because ${t.label} was already being worked on${by}. This workflow turns away a second run for the same label while one is in progress. ${tail}`;
}

/** Run detail's explanation for a run waiting its turn. */
export function waitingExplanation(
	label: string,
	holder: Pick<RunSummary, 'startedBy' | 'startedAt'> | null,
	ahead: number,
	timeZone?: string,
	now?: number
): string {
	const by = holder ? `by ${runPhrase(holder, { timeZone, now })}` : 'by another run';
	const next =
		ahead === 0
			? 'This run is next.'
			: `${ahead === 1 ? '1 run is' : `${ahead} runs are`} ahead of it.`;
	return `Waiting its turn: ${label} is being worked on ${by}. ${next} It starts when they finish, with the data they leave. Waiting has no time limit.`;
}

/** "The run Shopify started at 10:58, still running". */
export function holderWords(
	holder: Pick<RunSummary, 'startedBy' | 'startedAt' | 'status'>,
	timeZone?: string,
	now?: number
): string {
	const phrase = runPhrase(holder, { timeZone, now });
	const name = phrase.charAt(0).toUpperCase() + phrase.slice(1);
	const live =
		holder.status === 'running' || holder.status === 'retrying'
			? 'still running'
			: holder.status === 'suspended' || holder.status === 'paused'
				? 'waiting'
				: null;
	return live ? `${name}, ${live}` : name;
}

/** Where a record lives: its page under the workflow's Records. */
export function recordHref(workflowId: string, label: string): string {
	return `/workflows/${encodeURIComponent(workflowId)}/records/${encodeURIComponent(label)}`;
}

// ---------------------------------------------------------------------------
// Activity's status filter: Turned away is its own value, off by default in Failed (16).
// ---------------------------------------------------------------------------

export type ActivityShow = RunFilter | 'turned_away' | 'evals';

/** What Activity asks the server for: only Evals has no server-side filter and reads All. */
export function serverShow(show: ActivityShow): RunFilter {
	return show === 'evals' ? 'all' : show;
}

/** Whether a listed run stays in the view: turned-away runs only under Turned away and All. */
export function keepForShow(run: LabelledRun, show: ActivityShow): boolean {
	if (show === 'turned_away') return isTurnedAway(run);
	if (show === 'failed') return !isTurnedAway(run);
	return true;
}
