import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LiveEvent } from '#lib/api/types.js';
import { LiveConnection, type ConnectionState } from './connection';

/** A scripted stream server: each call to fetch takes the next behaviour. */
function server() {
	const calls: { url: string; lastEventId: string | null }[] = [];
	let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
	let refuse = false;
	const enc = new TextEncoder();
	const fetchFn = vi.fn((url: string, init?: RequestInit): Promise<Response> => {
		const headers = (init?.headers ?? {}) as Record<string, string>;
		calls.push({ url, lastEventId: headers['Last-Event-ID'] ?? null });
		if (refuse) return Promise.reject(new TypeError('Failed to fetch'));
		const body = new ReadableStream<Uint8Array>({ start: (c) => void (controller = c) });
		return Promise.resolve(
			new Response(body, { status: 200, headers: { 'Content-Type': 'text/event-stream' } })
		);
	});
	return {
		calls,
		fetch: fetchFn as unknown as typeof fetch,
		send(text: string) {
			controller!.enqueue(enc.encode(text));
		},
		ready(resumed = false) {
			this.send(
				`event: ready\ndata: ${JSON.stringify({ cursor: '0', type: 'ready', at: '', topics: [], data: { clientId: 'c', cursor: '0', resumed, topics: [] } })}\n\n`
			);
		},
		event(cursor: string) {
			this.send(
				`id: ${cursor}\nevent: run.started\ndata: ${JSON.stringify({ cursor, type: 'run.started', at: '', topics: ['activity:a'], data: {} })}\n\n`
			);
		},
		cut() {
			controller!.error(new Error('dropped'));
		},
		set refuse(v: boolean) {
			refuse = v;
		}
	};
}

describe('live connection', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('connects, delivers events, and after a drop reconnects with backoff from the last cursor', async () => {
		const s = server();
		const states: ConnectionState[] = [];
		const events: LiveEvent[] = [];
		const readies: boolean[] = [];
		const c = new LiveConnection({
			clientId: 'c',
			fetch: s.fetch,
			streamUrl: (id, last) => `/stream?clientId=${id}&lastEventId=${last ?? ''}`,
			onReady: (r) => readies.push(r.resumed),
			onEvent: (e) => events.push(e),
			onState: (st) => states.push(st),
			backoffMs: [1000, 2000, 5000],
			jitter: 0
		});
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		s.ready();
		s.event('000000000007');
		await vi.advanceTimersByTimeAsync(0);
		expect(states).toEqual(['live']);
		expect(events.map((e) => e.cursor)).toEqual(['000000000007']);

		s.refuse = true;
		s.cut();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('reconnecting');
		await vi.advanceTimersByTimeAsync(1000); // first retry fails
		expect(s.calls).toHaveLength(2);
		await vi.advanceTimersByTimeAsync(1999);
		expect(s.calls).toHaveLength(2); // waits 2 s before the next
		s.refuse = false;
		await vi.advanceTimersByTimeAsync(1);
		expect(s.calls).toHaveLength(3);
		expect(s.calls[2].lastEventId).toBe('000000000007');
		s.ready(true);
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('live');
		expect(readies).toEqual([false, true]);
		c.stop();
	});

	it('treats silence as a drop, and reconnects at once when asked (online / visible)', async () => {
		const s = server();
		const c = new LiveConnection({
			clientId: 'c',
			fetch: s.fetch,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: () => {},
			onState: () => {},
			staleMs: 35_000,
			backoffMs: [30_000],
			jitter: 0
		});
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		s.ready();
		await vi.advanceTimersByTimeAsync(20_000);
		s.send(': ping\n\n'); // heartbeats keep it alive
		await vi.advanceTimersByTimeAsync(20_000);
		expect(c.state).toBe('live');
		await vi.advanceTimersByTimeAsync(16_000); // 36 s of silence
		expect(c.state).toBe('reconnecting');
		c.reconnectNow();
		await vi.advanceTimersByTimeAsync(0);
		expect(s.calls).toHaveLength(2);
		c.stop();
	});

	it('records ready.cursor, guards active handshake in reconnectNow, and handles 503 and 401', async () => {
		const statuses: number[] = [];
		let pendingFetch: ((r: Response) => void) | null = null;
		const fetchFn = vi.fn(() => {
			const status = statuses.shift();
			if (status === undefined) {
				return new Promise<Response>((resolve) => {
					pendingFetch = resolve;
				});
			}
			if (status === 200) {
				const enc = new TextEncoder();
				const body = new ReadableStream<Uint8Array>({
					start(ctrl) {
						ctrl.enqueue(
							enc.encode(
								`event: ready\ndata: ${JSON.stringify({ cursor: '000000000012', type: 'ready', at: '', topics: [], data: { clientId: 'c', cursor: '000000000012', resumed: false, topics: [] } })}\n\n`
							)
						);
					}
				});
				return Promise.resolve(new Response(body, { status: 200 }));
			}
			return Promise.resolve(new Response('', { status }));
		});

		const onUnavailable = vi.fn();
		const onUnauthorized = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);

		const c = new LiveConnection({
			clientId: 'c',
			fetch: fetchFn,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: () => {},
			onState: () => {},
			onUnavailable,
			onUnauthorized,
			backoffMs: [100],
			jitter: 0
		});

		// Active handshake guard: reconnectNow() while fetch is pending does not abort/restart
		c.start();
		c.reconnectNow();
		expect(fetchFn).toHaveBeenCalledTimes(1);
		pendingFetch!(new Response('', { status: 401 }));
		// 401 triggers onUnauthorized -> true -> retries immediately and hits 200 with cursor 000000000012
		statuses.push(200);
		await vi.advanceTimersByTimeAsync(0);
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
		expect(c.lastCursor).toBe('000000000012');
		c.stop();

		// 503 calls onUnavailable and stops without retrying
		statuses.push(503);
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		expect(onUnavailable).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(500);
		expect(fetchFn).toHaveBeenCalledTimes(3);

		// 404 stops cleanly without calling onUnavailable or retrying
		const consoleErr = vi.spyOn(console, 'error').mockImplementation(() => {});
		statuses.push(404);
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		await vi.advanceTimersByTimeAsync(5000);
		expect(fetchFn).toHaveBeenCalledTimes(4);
		expect(onUnavailable).toHaveBeenCalledTimes(1);
		expect(consoleErr).not.toHaveBeenCalled();
		consoleErr.mockRestore();
	});

	it('ignores malformed-JSON SSE lines without corrupting lastCursor or stopping the stream', async () => {
		const s = server();
		const events: LiveEvent[] = [];
		const c = new LiveConnection({
			clientId: 'c',
			fetch: s.fetch,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: (e) => events.push(e),
			onState: () => {},
			backoffMs: [100],
			jitter: 0
		});

		c.start();
		await vi.advanceTimersByTimeAsync(0);
		s.ready();
		s.event('000000000007');
		// Malformed JSON line with id 000000000008 must be ignored and not advance lastCursor
		s.send('id: 000000000008\nevent: run.started\ndata: {not-valid-json\n\n');
		await vi.advanceTimersByTimeAsync(0);

		expect(c.state).toBe('live');
		expect(c.lastCursor).toBe('000000000007');
		expect(events.map((e) => e.cursor)).toEqual(['000000000007']);

		// Stream continues processing subsequent valid events
		s.event('000000000009');
		await vi.advanceTimersByTimeAsync(0);
		expect(c.lastCursor).toBe('000000000009');
		expect(events.map((e) => e.cursor)).toEqual(['000000000007', '000000000009']);

		c.stop();
	});

	it('aborts pending fetch on stop() and ignores late resolution or rejection without retrying', async () => {
		let capturedSignal: AbortSignal | null | undefined;
		let resolveFetch!: (r: Response) => void;
		let rejectFetch!: (e: unknown) => void;
		const fetchFn = vi
			.fn()
			.mockImplementationOnce((_url: string, init?: RequestInit) => {
				capturedSignal = init?.signal;
				return new Promise<Response>((resolve) => {
					resolveFetch = resolve;
				});
			})
			.mockImplementationOnce((_url: string, init?: RequestInit) => {
				capturedSignal = init?.signal;
				return new Promise<Response>((_resolve, reject) => {
					rejectFetch = reject;
				});
			});

		const onReady = vi.fn();
		const onEvent = vi.fn();
		const onState = vi.fn();
		const onUnavailable = vi.fn();

		const c = new LiveConnection({
			clientId: 'c',
			fetch: fetchFn,
			streamUrl: () => '/stream',
			onReady,
			onEvent,
			onState,
			onUnavailable,
			backoffMs: [100],
			jitter: 0
		});

		// Case 1: pending fetch resolves after stop()
		c.start();
		expect(capturedSignal?.aborted).toBe(false);
		c.stop();
		expect(capturedSignal?.aborted).toBe(true);
		resolveFetch(new Response('', { status: 503 }));
		await vi.advanceTimersByTimeAsync(10_000);
		expect(c.state).toBe('connecting');
		expect(onReady).not.toHaveBeenCalled();
		expect(onEvent).not.toHaveBeenCalled();
		expect(onState).not.toHaveBeenCalled();
		expect(onUnavailable).not.toHaveBeenCalled();
		expect(fetchFn).toHaveBeenCalledTimes(1);

		// Case 2: pending fetch rejects after stop()
		c.start();
		expect(capturedSignal?.aborted).toBe(false);
		c.stop();
		expect(capturedSignal?.aborted).toBe(true);
		rejectFetch(new DOMException('Aborted', 'AbortError'));
		await vi.advanceTimersByTimeAsync(10_000);
		expect(c.state).toBe('connecting');
		expect(onState).not.toHaveBeenCalled();
		expect(fetchFn).toHaveBeenCalledTimes(2);
	});

	it('cancels active stream reader on stop() without racing signal abort, and clears reader on EOF', async () => {
		let cancelCount = 0;
		let abortCount = 0;
		let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
		const enc = new TextEncoder();

		const fetchFn = vi.fn<typeof fetch>((_url, init) => {
			init?.signal?.addEventListener('abort', () => {
				abortCount += 1;
			});
			const body = new ReadableStream<Uint8Array>({
				start: (ctrl) => {
					controller = ctrl;
				},
				cancel: () => {
					cancelCount += 1;
				}
			});
			return Promise.resolve(
				new Response(body, { status: 200, headers: { 'Content-Type': 'text/event-stream' } })
			);
		});

		const c = new LiveConnection({
			clientId: 'c',
			fetch: fetchFn,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: () => {},
			onState: () => {},
			backoffMs: [1000],
			jitter: 0
		});

		// Case 1: Active stream reader is cancelled via reader.cancel(), not signal.abort()
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		controller!.enqueue(
			enc.encode(
				`event: ready\ndata: ${JSON.stringify({ cursor: '0', type: 'ready', at: '', topics: [], data: { clientId: 'c', cursor: '0', resumed: false, topics: [] } })}\n\n`
			)
		);
		await vi.advanceTimersByTimeAsync(0);
		c.stop();
		await vi.advanceTimersByTimeAsync(0);
		expect(cancelCount).toBe(1);
		expect(abortCount).toBe(0);

		// Case 2: Stream reaches EOF naturally -> reader reference is cleared so later stop() does not re-cancel
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		controller!.close();
		await vi.advanceTimersByTimeAsync(0);
		c.stop();
		await vi.advanceTimersByTimeAsync(0);
		expect(cancelCount).toBe(1);
		expect(abortCount).toBe(0);
	});

	it('stops without retrying on 403 and invokes onForbidden with parsed code or error (R5-3)', async () => {
		const responses = [
			new Response(JSON.stringify({ code: 'NOT_A_MEMBER' }), {
				status: 403,
				headers: { 'Content-Type': 'application/json' }
			}),
			new Response(JSON.stringify({ error: 'NOT_A_MEMBER' }), {
				status: 403,
				headers: { 'Content-Type': 'application/json' }
			}),
			new Response(JSON.stringify({ code: 'PERMISSION_DENIED' }), {
				status: 403,
				headers: { 'Content-Type': 'application/json' }
			}),
			new Response('Forbidden', { status: 403 })
		];
		const fetchFn = vi.fn(() => Promise.resolve(responses.shift()!));
		const states: ConnectionState[] = [];
		const onForbidden = vi.fn();

		const c = new LiveConnection({
			clientId: 'c',
			fetch: fetchFn,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: () => {},
			onState: (s) => states.push(s),
			onForbidden,
			backoffMs: [100],
			jitter: 0
		});

		// 1. 403 with { code: 'NOT_A_MEMBER' }
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('idle');
		expect(onForbidden).toHaveBeenLastCalledWith('NOT_A_MEMBER');
		await vi.advanceTimersByTimeAsync(60_000);
		expect(fetchFn).toHaveBeenCalledTimes(1);

		// 2. 403 with { error: 'NOT_A_MEMBER' }
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('idle');
		expect(onForbidden).toHaveBeenLastCalledWith('NOT_A_MEMBER');
		await vi.advanceTimersByTimeAsync(60_000);
		expect(fetchFn).toHaveBeenCalledTimes(2);

		// 3. 403 with { code: 'PERMISSION_DENIED' }
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('idle');
		expect(onForbidden).toHaveBeenLastCalledWith('PERMISSION_DENIED');
		await vi.advanceTimersByTimeAsync(60_000);
		expect(fetchFn).toHaveBeenCalledTimes(3);

		// 4. 403 with non-JSON body -> undefined code, still stops without retry
		c.start();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('idle');
		expect(onForbidden).toHaveBeenLastCalledWith(undefined);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(fetchFn).toHaveBeenCalledTimes(4);
		expect(states.every((s) => s === 'idle')).toBe(true);
	});

	it('honors server retry: directive on the first reconnect attempt and falls back to backoff afterwards', async () => {
		const s = server();
		const c = new LiveConnection({
			clientId: 'c',
			fetch: s.fetch,
			streamUrl: () => '/stream',
			onReady: () => {},
			onEvent: () => {},
			onState: () => {},
			backoffMs: [500, 3000, 5000],
			jitter: 0
		});

		c.start();
		await vi.advanceTimersByTimeAsync(0);
		s.send('retry: 2000\n\n');
		s.ready();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('live');

		// Drop the connection: first reconnect waits 2000 ms (server retry:), not 500 ms (backoff[0]).
		s.refuse = true;
		s.cut();
		await vi.advanceTimersByTimeAsync(0);
		expect(c.state).toBe('reconnecting');
		await vi.advanceTimersByTimeAsync(1999);
		expect(s.calls).toHaveLength(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(s.calls).toHaveLength(2);

		// Second reconnect falls back to backoff[1] (3000 ms).
		await vi.advanceTimersByTimeAsync(2999);
		expect(s.calls).toHaveLength(2);
		s.refuse = false;
		await vi.advanceTimersByTimeAsync(1);
		expect(s.calls).toHaveLength(3);
		c.stop();
	});
});
