import { describe, expect, it } from 'vitest';
import type { StepEvent } from '#lib/api/types.js';
import {
	appendStreamChunk,
	emptyStreamState,
	hasStreamContent,
	hydrateStreamFromEvents,
	streamTurns
} from './ai-stream';

describe('ai-stream', () => {
	it('appends chunks per turn and tracks completion', () => {
		let state = emptyStreamState();
		expect(hasStreamContent(state)).toBe(false);

		state = appendStreamChunk(state, { text: 'Hello ', turn: 0 });
		state = appendStreamChunk(state, { text: 'world', turn: 0 });
		state = appendStreamChunk(state, { text: '!', done: true, turn: 0 });
		state = appendStreamChunk(state, { text: 'Turn two...', done: false, turn: 1 });

		expect(hasStreamContent(state)).toBe(true);
		expect(streamTurns(state)).toEqual([
			{ turn: 0, text: 'Hello world!', done: true },
			{ turn: 1, text: 'Turn two...', done: false }
		]);
	});

	it('defaults missing turn to 0 and preserves done once set', () => {
		let state = appendStreamChunk(emptyStreamState(), { text: 'Done.', done: true });
		state = appendStreamChunk(state, { text: '' });
		expect(state[0]).toEqual({ turn: 0, text: 'Done.', done: true });
	});

	it('hydrates from persisted ai.output step events and ignores unrelated subtypes', () => {
		const events: StepEvent[] = [
			{
				id: 1,
				eventType: 'step_log',
				subtype: 'workflow_log',
				payload: { message: 'ignored' },
				createdAt: '2026-12-01T10:00:00Z'
			},
			{
				id: 2,
				eventType: 'ai_output',
				subtype: 'ai.output',
				payload: { turn: 0, text: 'Checking ' },
				createdAt: '2026-12-01T10:00:01Z'
			},
			{
				id: 3,
				eventType: 'ai_output',
				subtype: 'ai.output',
				payload: { turn: 0, text: 'orders.', done: true },
				createdAt: '2026-12-01T10:00:02Z'
			}
		];

		const state = hydrateStreamFromEvents(events);
		expect(streamTurns(state)).toEqual([{ turn: 0, text: 'Checking orders.', done: true }]);
	});

	it('deduplicates repeated StepEvent ids during hydration', () => {
		const events: StepEvent[] = [
			{
				id: 10,
				eventType: 'ai_output',
				subtype: 'ai.output',
				payload: { turn: 0, text: 'Hello ' },
				createdAt: '2026-12-01T10:00:01Z'
			},
			{
				id: 10,
				eventType: 'ai_output',
				subtype: 'ai.output',
				payload: { turn: 0, text: 'Hello ' },
				createdAt: '2026-12-01T10:00:01Z'
			},
			{
				id: 11,
				eventType: 'ai_output',
				subtype: 'ai.output',
				payload: { turn: 0, text: 'world!', done: true },
				createdAt: '2026-12-01T10:00:02Z'
			}
		];

		const state = hydrateStreamFromEvents(events);
		expect(streamTurns(state)).toEqual([{ turn: 0, text: 'Hello world!', done: true }]);
	});
});
