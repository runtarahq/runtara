// Pure accumulator for live AI output streaming (`run.output` SSE + `ai.output` backfill).
import type { RunOutputChunk, StepEvent } from '#lib/api/types.js';

export interface AiTurnStream {
	turn: number;
	text: string;
	done: boolean;
}

export type AiStreamState = Record<number, AiTurnStream>;

export function emptyStreamState(): AiStreamState {
	return {};
}

export function appendStreamChunk(state: AiStreamState, chunk: RunOutputChunk): AiStreamState {
	const turn = typeof chunk.turn === 'number' && Number.isFinite(chunk.turn) ? chunk.turn : 0;
	const prev = state[turn];
	const delta = typeof chunk.text === 'string' ? chunk.text : '';
	const done = chunk.done === true ? true : (prev?.done ?? false);
	const nextText = (prev?.text ?? '') + delta;
	if (prev && prev.text === nextText && prev.done === done) return state;
	return {
		...state,
		[turn]: {
			turn,
			text: nextText,
			done
		}
	};
}

export function hydrateStreamFromEvents(events: StepEvent[]): AiStreamState {
	let state: AiStreamState = {};
	const seenIds = new Set<number>();
	for (const ev of events) {
		if (ev.subtype !== 'ai.output') continue;
		if (typeof ev.id === 'number') {
			if (seenIds.has(ev.id)) continue;
			seenIds.add(ev.id);
		}
		const payload = ev.payload;
		if (!payload || typeof payload !== 'object' || Array.isArray(payload)) continue;
		const rec = payload as Record<string, unknown>;
		state = appendStreamChunk(state, {
			text: typeof rec.text === 'string' ? rec.text : undefined,
			done: typeof rec.done === 'boolean' ? rec.done : undefined,
			turn: typeof rec.turn === 'number' ? rec.turn : undefined
		});
	}
	return state;
}

export function streamTurns(state: AiStreamState): AiTurnStream[] {
	return Object.values(state).sort((a, b) => a.turn - b.turn);
}

export function hasStreamContent(state: AiStreamState): boolean {
	return Object.values(state).some((t) => t.text.length > 0 || !t.done);
}
