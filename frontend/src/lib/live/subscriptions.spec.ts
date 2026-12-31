import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LiveEvent } from '#lib/api/types.js';
import { SubscriptionManager } from './subscriptions';

const event = (topics: string[], cursor = '000000000005', refetch?: boolean): LiveEvent =>
	({
		cursor,
		type: 'rollup.changed',
		at: '',
		topics,
		data: { rollup: {} },
		refetch
	}) as unknown as LiveEvent;
const ready = (resumed: boolean, topics: string[] = []) => ({
	clientId: 'c',
	cursor: '0',
	resumed,
	topics
});

describe('subscription manager', () => {
	let sent: string[][];
	let m: SubscriptionManager;
	const noop = { onEvent: () => {}, onResync: () => {} };
	beforeEach(() => {
		vi.useFakeTimers();
		sent = [];
		m = new SubscriptionManager({
			debounceMs: 50,
			sendTopics: (t) => {
				sent.push(t);
				return Promise.resolve();
			}
		});
	});
	afterEach(() => vi.useRealTimers());

	it('sends the whole set, debounced, once connected; nothing subscribes to everything', async () => {
		m.subscribe(['rollup:a'], noop);
		m.subscribe(['rollup:b', 'rollup:a'], noop);
		await vi.advanceTimersByTimeAsync(60);
		expect(sent).toEqual([]); // not connected yet
		m.handleReady(ready(false));
		await vi.advanceTimersByTimeAsync(0);
		expect(sent).toEqual([['rollup:a', 'rollup:b']]);
	});

	it('counts references: a topic stays while any area on screen holds it', async () => {
		m.handleReady(ready(false));
		const a = m.subscribe(['rollup:a'], noop);
		const b = m.subscribe(['rollup:a', 'activity:a'], noop);
		await vi.advanceTimersByTimeAsync(60);
		b();
		await vi.advanceTimersByTimeAsync(60);
		expect(sent.at(-1)).toEqual(['rollup:a']);
		a();
		a(); // twice is harmless
		await vi.advanceTimersByTimeAsync(60);
		expect(sent.at(-1)).toEqual([]);
	});

	it('a component leaving the screen and coming back re-subscribes (visibility)', async () => {
		m.handleReady(ready(false));
		let off = m.subscribe(['rollup:card'], noop);
		await vi.advanceTimersByTimeAsync(60);
		off(); // scrolled out
		await vi.advanceTimersByTimeAsync(60);
		off = m.subscribe(['rollup:card'], noop); // back in view
		await vi.advanceTimersByTimeAsync(60);
		// The first ready sends the (empty) set; then the card's comings and goings.
		expect(sent).toEqual([[], ['rollup:card'], [], ['rollup:card']]);
		off();
	});

	it('delivers an event once per area whose topics it matched', () => {
		const a = vi.fn();
		const b = vi.fn();
		const c = vi.fn();
		m.subscribe(['rollup:a', 'activity:a'], { onEvent: a, onResync: () => {} });
		m.subscribe(['rollup:b'], { onEvent: b, onResync: () => {} });
		m.subscribe(['rollup:a'], { onEvent: c, onResync: () => {} });
		m.handleEvent(event(['rollup:a', 'activity:a']));
		expect(a).toHaveBeenCalledTimes(1);
		expect(b).not.toHaveBeenCalled();
		expect(c).toHaveBeenCalledTimes(1);
	});

	it('a refetch hint or a resync asks the matching areas to refetch', () => {
		const r1 = vi.fn();
		const r2 = vi.fn();
		m.subscribe(['rollup:a'], { onEvent: () => {}, onResync: r1 });
		m.subscribe(['rollup:b'], { onEvent: () => {}, onResync: r2 });
		m.handleEvent(event(['rollup:a'], '1', true));
		m.handleEvent({
			cursor: '2',
			type: 'resync',
			at: '',
			topics: [],
			data: { topics: ['rollup:b'] }
		});
		expect(r1).toHaveBeenCalledTimes(1);
		expect(r2).toHaveBeenCalledTimes(1);
	});

	it('after a reconnect that could not resume, it re-sends and every area refetches', async () => {
		const r = vi.fn();
		m.subscribe(['rollup:a'], { onEvent: () => {}, onResync: r });
		m.handleReady(ready(false));
		await vi.advanceTimersByTimeAsync(60);
		r.mockClear();
		m.handleDisconnect();
		m.handleReady(ready(false));
		await vi.advanceTimersByTimeAsync(0);
		expect(r).toHaveBeenCalledTimes(1);
		expect(sent.at(-1)).toEqual(['rollup:a']);
	});

	it('after a resumed reconnect, only areas the server did not know about refetch', async () => {
		const known = vi.fn();
		const added = vi.fn();
		m.subscribe(['rollup:a'], { onEvent: () => {}, onResync: known });
		m.handleReady(ready(false));
		await vi.advanceTimersByTimeAsync(60);
		known.mockClear();
		m.handleDisconnect();
		m.subscribe(['rollup:b'], { onEvent: () => {}, onResync: added }); // appeared while down
		m.handleReady(ready(true, ['rollup:a']));
		await vi.advanceTimersByTimeAsync(0);
		expect(known).not.toHaveBeenCalled();
		expect(added).toHaveBeenCalledTimes(1);
		expect(sent.at(-1)).toEqual(['rollup:a', 'rollup:b']);
	});

	it('synced() waits until the server holds the topics', async () => {
		m.handleReady(ready(false));
		m.subscribe(['rollup:a'], noop);
		let done = false;
		void m.synced(['rollup:a']).then(() => (done = true));
		await vi.advanceTimersByTimeAsync(10);
		expect(done).toBe(false);
		await vi.advanceTimersByTimeAsync(60);
		expect(done).toBe(true);
	});

	it('synced() does not trust a set that a request in flight is replacing', async () => {
		const pending: (() => void)[] = [];
		const settle = async () => {
			while (pending.length) {
				pending.shift()!();
				await vi.advanceTimersByTimeAsync(0);
			}
		};
		const slow = new SubscriptionManager({
			debounceMs: 50,
			sendTopics: (t) => {
				sent.push(t);
				return new Promise<void>((r) => pending.push(r));
			}
		});
		slow.handleReady(ready(false));
		const off = slow.subscribe(['rollup:a'], noop);
		await vi.advanceTimersByTimeAsync(60);
		await settle();
		expect(sent.at(-1)).toEqual(['rollup:a']);
		// The area restarts: it lets go, the removal goes out, and it subscribes again.
		off();
		await vi.advanceTimersByTimeAsync(60);
		expect(sent.at(-1)).toEqual([]);
		slow.subscribe(['rollup:a'], noop);
		let done = false;
		void slow.synced(['rollup:a']).then(() => (done = true));
		await vi.advanceTimersByTimeAsync(60);
		expect(done).toBe(false); // the removal is still in flight
		pending.shift()!();
		await vi.advanceTimersByTimeAsync(0);
		expect(sent.at(-1)).toEqual(['rollup:a']);
		expect(done).toBe(false); // the server does not hold it again yet
		await settle();
		expect(done).toBe(true);
	});

	it('clears synced() timers on early release and releases waiters when sendTopics rejects without retry', async () => {
		let shouldFail = true;
		const failing = new SubscriptionManager({
			debounceMs: 20,
			sendTopics: () => {
				if (shouldFail) return Promise.reject(new Error('unknown_client'));
				return Promise.resolve();
			}
		});
		failing.handleReady(ready(false));
		failing.subscribe(['rollup:a'], noop);

		let resolved = false;
		void failing.synced(['rollup:a']).then(() => {
			resolved = true;
		});
		await vi.advanceTimersByTimeAsync(25);
		expect(resolved).toBe(true);
		expect(vi.getTimerCount()).toBe(0);

		shouldFail = false;
		failing.subscribe(['rollup:b'], noop);
		let resolvedOk = false;
		void failing.synced(['rollup:b']).then(() => {
			resolvedOk = true;
		});
		await vi.advanceTimersByTimeAsync(25);
		expect(resolvedOk).toBe(true);
		expect(vi.getTimerCount()).toBe(0);
	});
});
