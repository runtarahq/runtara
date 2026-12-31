// A record's status is its latest run's, in the console's run words (10, 16).
import type { Tone } from '#lib/api/types.js';

export type RecordStatus =
	'failed' | 'waiting' | 'running' | 'queued' | 'starting' | 'finished' | 'stopped' | 'other';

/** The engine's words (`completed`, `suspended`, …) for each console status. */
export const ENGINE_WORDS: Record<Exclude<RecordStatus, 'other'>, string[]> = {
	failed: ['failed'],
	waiting: ['suspended', 'paused'],
	running: ['running', 'retrying'],
	queued: ['queued', 'waiting', 'waiting_for_label'],
	starting: ['pending'],
	finished: ['completed'],
	stopped: ['cancelled']
};

export function recordStatus(engine: unknown): RecordStatus {
	const s = (typeof engine === 'string' ? engine : '').toLowerCase();
	for (const [k, words] of Object.entries(ENGINE_WORDS))
		if (words.includes(s)) return k as RecordStatus;
	return 'other';
}

const WORDS: Record<RecordStatus, { tone: Tone; text: string }> = {
	failed: { tone: 'failed', text: 'Failed' },
	waiting: { tone: 'waiting', text: 'Waiting for an answer' },
	running: { tone: 'running', text: 'Running' },
	queued: { tone: 'waiting', text: 'Waiting its turn' },
	starting: { tone: 'running', text: 'Starting' },
	finished: { tone: 'ok', text: 'Finished' },
	stopped: { tone: 'muted', text: 'Stopped' },
	other: { tone: 'muted', text: 'Unknown' }
};

export function recordStatusLabel(s: RecordStatus): { tone: Tone; text: string } {
	return WORDS[s];
}

/** The parts of the What needs you line (16), in their order. */
export const NEEDS_YOU: {
	key: RecordStatus;
	group: 'needs' | 'progress';
	words: (n: number) => string;
}[] = [
	{ key: 'failed', group: 'needs', words: (n) => `${n} failed` },
	{ key: 'waiting', group: 'needs', words: (n) => `${n} waiting for your answer` },
	{ key: 'running', group: 'progress', words: (n) => `${n} running` },
	{ key: 'starting', group: 'progress', words: (n) => `${n} starting` },
	{
		key: 'queued',
		group: 'progress',
		words: (n) => `${n} waiting ${n === 1 ? 'its' : 'their'} turn`
	}
];

/** Counts by console status from a `groupBy: ['status']` answer. */
export function countsByStatus(rows: unknown[][]): Partial<Record<RecordStatus, number>> {
	const out: Partial<Record<RecordStatus, number>> = {};
	for (const [status, n] of rows) {
		const k = recordStatus(status);
		out[k] = (out[k] ?? 0) + Number(n ?? 0);
	}
	return out;
}
