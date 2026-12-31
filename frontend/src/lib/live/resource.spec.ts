import { describe, expect, it, vi } from 'vitest';
import type { LiveEvent } from '#lib/api/types.js';
import { LiveResource, minCursor, REFETCH } from './resource';
import { SubscriptionManager } from './subscriptions';

const ev = (cursor: string, n: number): LiveEvent =>
	({
		cursor,
		type: 'rollup.changed',
		at: '',
		topics: ['rollup:a'],
		data: { rollup: { runsToday: n } }
	}) as unknown as LiveEvent;

describe('live resource (snapshot and stream agree)', () => {
	it('holds events while loading and applies only those newer than the snapshot', async () => {
		const m = new SubscriptionManager({ sendTopics: async () => {} });
		let resolve!: (v: { data: number; cursor: string }) => void;
		const seen: number[] = [];
		const r = new LiveResource<number>(m, {
			topics: ['rollup:a'],
			load: () => new Promise((res) => (resolve = res)),
			apply: (_d, e) => (e.type === 'rollup.changed' ? e.data.rollup.runsToday : _d),
			onData: (d) => seen.push(d)
		});
		r.start();
		await Promise.resolve();
		m.handleEvent(ev('000000000004', 4)); // already in the snapshot
		m.handleEvent(ev('000000000006', 6)); // newer
		resolve({ data: 5, cursor: '000000000005' });
		await vi.waitFor(() => expect(seen).toEqual([6]));
		m.handleEvent(ev('000000000006', 6)); // replayed twice: ignored
		m.handleEvent(ev('000000000007', 7));
		expect(seen).toEqual([6, 7]);
		r.stop();
		m.handleEvent(ev('000000000008', 8)); // gone from the screen: nothing applies
		expect(seen).toEqual([6, 7]);
		expect(m.topics()).toEqual([]);
	});

	it('refetches when an event cannot be applied in place', async () => {
		const m = new SubscriptionManager({ sendTopics: async () => {} });
		const load = vi.fn(() => Promise.resolve({ data: 1, cursor: '000000000001' }));
		const r = new LiveResource<number>(m, {
			topics: ['rollup:a'],
			load,
			apply: () => REFETCH,
			onData: () => {}
		});
		r.start();
		await vi.waitFor(() => expect(load).toHaveBeenCalledTimes(1));
		m.handleEvent(ev('000000000002', 2));
		await vi.waitFor(() => expect(load).toHaveBeenCalledTimes(2));
		r.stop();
	});

	it('clears buffer and notifies onError on load failure, ignores events until retry, and recovers on refresh()', async () => {
		const m = new SubscriptionManager({ sendTopics: async () => {} });
		const loadingStates: boolean[] = [];
		const errors: unknown[] = [];
		const seen: number[] = [];

		let rejectFirst!: (err: Error) => void;
		const load = vi
			.fn<() => Promise<{ data: number; cursor: string }>>()
			.mockImplementationOnce(
				() =>
					new Promise((_, reject) => {
						rejectFirst = reject;
					})
			)
			.mockResolvedValueOnce({ data: 42, cursor: '000000000005' });

		const r = new LiveResource<number>(m, {
			topics: ['rollup:a'],
			load,
			apply: (_d, e) => (e.type === 'rollup.changed' ? e.data.rollup.runsToday : _d),
			onData: (d) => seen.push(d),
			onError: (err) => errors.push(err),
			onLoading: (l) => loadingStates.push(l)
		});

		r.start();
		await Promise.resolve();
		// Event arriving during failing load is buffered and discarded on error
		m.handleEvent(ev('000000000002', 99));

		const failure = new Error('load-failed');
		rejectFirst(failure);
		await vi.waitFor(() => expect(errors).toEqual([failure]));

		expect(loadingStates).toEqual([true, false]);
		expect(seen).toEqual([]);

		// While data is still null after failed load, incoming events are ignored
		m.handleEvent(ev('000000000003', 100));
		expect(seen).toEqual([]);

		// Subsequent refresh() succeeds cleanly without applying discarded buffer
		await r.refresh();
		expect(seen).toEqual([42]);
		expect(loadingStates).toEqual([true, false, true, false]);
		r.stop();
	});

	it('suppresses onError and trailing onLoading(false) when stopped during a pending rejecting load', async () => {
		const m = new SubscriptionManager({ sendTopics: async () => {} });
		const loadingStates: boolean[] = [];
		const errors: unknown[] = [];
		let rejectLoad!: (err: Error) => void;

		const r = new LiveResource<number>(m, {
			topics: ['rollup:a'],
			load: () =>
				new Promise((_, reject) => {
					rejectLoad = reject;
				}),
			onData: () => {},
			onError: (err) => errors.push(err),
			onLoading: (l) => loadingStates.push(l)
		});

		r.start();
		await Promise.resolve();
		expect(loadingStates).toEqual([true]);

		r.stop();
		rejectLoad(new Error('late-failure'));
		await Promise.resolve();
		await Promise.resolve();

		expect(errors).toEqual([]);
		expect(loadingStates).toEqual([true]);
		expect(m.topics()).toEqual([]);
	});

	it('minCursor returns earliest non-empty cursor, ignores null/undefined, and yields "" on missing header', () => {
		expect(minCursor('000000000005', '000000000003')).toBe('000000000003');
		expect(minCursor('000000000005', '000000000003', undefined, null)).toBe('000000000003');
		expect(minCursor('000000000005', '000000000002', '000000000009')).toBe('000000000002');
		expect(minCursor('000000000005', '')).toBe('');
		expect(minCursor(undefined, null)).toBe('');
	});
});
