import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import type { LiveEvent, Rollup, RunSummary } from '#lib/api/types.js';
import { configureRequests, live as liveApi } from '#lib/api/client.js';
import { topics } from '#lib/domain/topics.js';
import { createLiveClient, type LiveClient } from './live';
import { LiveResource } from './resource';

interface StreamHandle {
	clientId: string;
	controller: ReadableStreamDefaultController<Uint8Array>;
}

/** Tiny in-memory SSE hub driving `createLiveClient({ fetch })` without MSW or `src/mocks`. */
function createFakeLiveServer() {
	const enc = new TextEncoder();
	let seq = 0;
	let dropped = false;
	let forgot = false;
	const subs = new Map<string, string[]>();
	const streams = new Map<string, StreamHandle>();
	const log: Array<{ cursor: string; event: LiveEvent }> = [];

	const sendSse = (h: StreamHandle, event: string, id: string, data: unknown) => {
		try {
			h.controller.enqueue(
				enc.encode(`id: ${id}\nevent: ${event}\ndata: ${JSON.stringify(data)}\n\n`)
			);
		} catch {
			/* stream closed */
		}
	};

	const nextCursor = () => `c_${String(++seq).padStart(6, '0')}`;

	const fakeFetch: typeof fetch = (input, init) => {
		const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
		const parsed = new URL(raw, 'http://localhost');
		const clientId = parsed.searchParams.get('clientId') ?? 'default';
		const lastEventId = parsed.searchParams.get('lastEventId');

		if (dropped) {
			return Promise.reject(new TypeError('network down'));
		}

		let handle!: StreamHandle;
		const stream = new ReadableStream<Uint8Array>({
			start(controller) {
				handle = { clientId, controller };
				streams.set(clientId, handle);
				const resumed = Boolean(lastEventId && !forgot && subs.has(clientId));
				const cursor = seq ? `c_${String(seq).padStart(6, '0')}` : 'c_000000';
				sendSse(handle, 'ready', cursor, {
					type: 'ready',
					cursor,
					topics: [],
					data: {
						clientId,
						cursor,
						resumed,
						topics: resumed ? (subs.get(clientId) ?? []) : []
					}
				});
				if (resumed && lastEventId) {
					const active = new Set(subs.get(clientId) ?? []);
					for (const item of log) {
						if (item.cursor > lastEventId && item.event.topics.some((t) => active.has(t))) {
							sendSse(handle, item.event.type, item.cursor, item.event);
						}
					}
				}
				init?.signal?.addEventListener('abort', () => {
					streams.delete(clientId);
					try {
						controller.close();
					} catch {
						/* already closed */
					}
				});
			},
			cancel() {
				streams.delete(clientId);
			}
		});

		return Promise.resolve(
			new Response(stream, {
				status: 200,
				headers: { 'Content-Type': 'text/event-stream' }
			})
		);
	};

	const setTopicsSpy = vi.spyOn(liveApi, 'setTopics').mockImplementation((clientId, list) => {
		if (dropped) return Promise.reject(new Error('offline'));
		subs.set(clientId, [...list]);
		const cursor = seq ? `c_${String(seq).padStart(6, '0')}` : 'c_000000';
		return Promise.resolve({ data: { clientId, topics: [...list], cursor }, cursor });
	});

	return {
		fetch: fakeFetch,
		subscriptions: (clientId: string) => subs.get(clientId) ?? [],
		emit(type: LiveEvent['type'], eventTopics: string[], data: LiveEvent['data']) {
			const cursor = nextCursor();
			const event = { type, cursor, topics: eventTopics, data } as LiveEvent;
			if (!forgot) log.push({ cursor, event });
			for (const [cid, h] of streams) {
				const active = new Set(subs.get(cid) ?? []);
				if (eventTopics.some((t) => active.has(t))) {
					sendSse(h, type, cursor, event);
				}
			}
			return cursor;
		},
		drop(opts?: { forget?: boolean }) {
			dropped = true;
			if (opts?.forget) {
				forgot = true;
				subs.clear();
				log.length = 0;
			}
			for (const h of streams.values()) {
				try {
					h.controller.error(new Error('connection dropped'));
				} catch {
					/* already closed */
				}
			}
			streams.clear();
		},
		restore() {
			dropped = false;
			forgot = false;
		},
		close() {
			this.drop({ forget: true });
			setTopicsSpy.mockRestore();
		}
	};
}

const until = async (fn: () => boolean, ms = 3000) => {
	const t0 = Date.now();
	while (!fn()) {
		if (Date.now() - t0 > ms) throw new Error('timed out');
		await new Promise((r) => setTimeout(r, 10));
	}
};

const emptyRollup = (spaceId: string, runsToday: number): Rollup => ({
	scope: { spaceId },
	runsToday,
	handoffsToday: 0,
	waiting: 0,
	failing: 0,
	running: 0,
	workflows: 1,
	connections: 0,
	spaces: 0,
	status: { tone: 'ok', text: 'Healthy' },
	series24h: Array.from({ length: 24 }, () => 0),
	handsWorkTo: []
});

const makeRun = (id: string): RunSummary => ({
	id,
	workflowId: 'wf_1',
	workflowName: 'Read invoices',
	spaceId: 'sp_vendor_bills',
	spacePath: 'Finance › Payables › Vendor bills',
	startedBy: 'Manual',
	status: 'running',
	statusText: 'Running',
	startedAt: '2026-11-27T10:00:00Z',
	durationMs: null,
	decisionId: null
});

let hub: ReturnType<typeof createFakeLiveServer>;
let client: LiveClient;

beforeAll(() => {
	hub = createFakeLiveServer();
	client = createLiveClient({
		clientId: 'test-tab',
		fetch: hub.fetch,
		backoffMs: [20, 40],
		debounceMs: 5
	});
	client.start();
});

afterEach(() => hub.restore());

afterAll(() => {
	client.stop();
	hub.close();
});

const top = 'sp_top';
const payables = 'sp_payables';

describe('live SSE client', () => {
	it('connects and holds only the topics on screen', async () => {
		await until(() => client.connection.state === 'live');
		const stop = client.manager.subscribe([topics.rollup({ spaceId: top })], {
			onEvent: () => {},
			onResync: () => {}
		});
		await until(() => hub.subscriptions('test-tab').length === 1);
		expect(hub.subscriptions('test-tab')).toEqual([`rollup:${top}`]);
		stop();
		await until(() => hub.subscriptions('test-tab').length === 0);
		expect(hub.subscriptions('test-tab')).toEqual([]);
	});

	it('delivers multi-topic events in cursor order to every subscribed ancestor', async () => {
		const seen: LiveEvent[] = [];
		const watched = [top, 'sp_finance', payables].flatMap((id) => [
			topics.rollup({ spaceId: id }),
			topics.activity({ spaceId: id })
		]);
		const stop = client.manager.subscribe(watched, {
			onEvent: (e) => seen.push(e),
			onResync: () => {}
		});
		await until(() => hub.subscriptions('test-tab').length === watched.length);

		const runId = 'run_deep_1';
		hub.emit(
			'run.started',
			watched.filter((t) => t.startsWith('activity:')),
			{ run: makeRun(runId) }
		);
		for (const id of [top, 'sp_finance', payables]) {
			hub.emit('rollup.changed', [topics.rollup({ spaceId: id })], {
				spaceId: id,
				rollup: emptyRollup(id, 5)
			});
		}

		await until(() => seen.filter((e) => e.type === 'rollup.changed').length >= 3);
		const started = seen.find((e) => e.type === 'run.started');
		expect(started?.topics.sort()).toEqual(watched.filter((t) => t.startsWith('activity')).sort());
		expect((started?.data as { run: RunSummary }).run.id).toBe(runId);
		const cursors = seen.map((e) => e.cursor);
		expect([...cursors].sort()).toEqual(cursors);
		stop();
	});

	it('resumes after a short drop and replays what it missed', async () => {
		const seen: LiveEvent[] = [];
		const resyncs = vi.fn();
		const stop = client.manager.subscribe([topics.activity({ spaceId: top })], {
			onEvent: (e) => seen.push(e),
			onResync: resyncs
		});
		await until(() => hub.subscriptions('test-tab').length === 1);
		hub.drop();
		await until(() => client.connection.state === 'reconnecting');
		const runId = 'run_missed_1';
		hub.emit('run.started', [topics.activity({ spaceId: top })], { run: makeRun(runId) });
		hub.restore();
		await until(() => client.connection.state === 'live');
		await until(() => seen.some((e) => e.type === 'run.started' && e.data.run.id === runId));
		expect(resyncs).not.toHaveBeenCalled();
		stop();
	});

	it('refetches its scope when the server lost its subscriptions', async () => {
		let serverCount = 10;
		const loads = vi.fn();
		const data: number[] = [];
		const r = new LiveResource<number>(client.manager, {
			topics: [topics.rollup({ spaceId: top })],
			load: () => {
				loads();
				return Promise.resolve({ data: serverCount, cursor: 'c_000001' });
			},
			apply: (_d, e) => (e.type === 'rollup.changed' ? e.data.rollup.runsToday : _d),
			onData: (d) => data.push(d)
		});
		r.start();
		await until(() => data.length === 1);
		hub.drop({ forget: true });
		await until(() => client.connection.state === 'reconnecting');
		serverCount += 1;
		hub.restore();
		await until(() => loads.mock.calls.length === 2);
		await until(() => data.length === 2);
		expect(data[1]).toBe(data[0] + 1);
		r.stop();
	});

	it('stop() notifies manager.handleDisconnect() and releases synced() waiters', async () => {
		const c = createLiveClient({
			clientId: 'stop-test',
			fetch: hub.fetch,
			backoffMs: [20, 40],
			debounceMs: 5
		});
		const disconnectSpy = vi.spyOn(c.manager, 'handleDisconnect');
		c.start();
		await until(() => c.connection.state === 'live');
		c.stop();
		expect(disconnectSpy).toHaveBeenCalledTimes(1);
		await expect(c.manager.synced([topics.rollup({ spaceId: top })])).resolves.toBeUndefined();
	});

	it('wires 403 NOT_A_MEMBER to onNotMember and ignores PERMISSION_DENIED without retrying (R5-3)', async () => {
		const onNotMember = vi.fn();
		configureRequests({ onNotMember });
		try {
			const fetch403 = vi
				.fn()
				.mockResolvedValueOnce(
					new Response(JSON.stringify({ code: 'NOT_A_MEMBER' }), {
						status: 403,
						headers: { 'Content-Type': 'application/json' }
					})
				)
				.mockResolvedValueOnce(
					new Response(JSON.stringify({ code: 'PERMISSION_DENIED' }), {
						status: 403,
						headers: { 'Content-Type': 'application/json' }
					})
				);

			const c1 = createLiveClient({
				clientId: 'forbidden-member',
				fetch: fetch403 as unknown as typeof fetch,
				backoffMs: [10],
				debounceMs: 5
			});
			c1.start();
			await until(() => c1.connection.state === 'idle');
			expect(onNotMember).toHaveBeenCalledTimes(1);
			await new Promise((r) => setTimeout(r, 30));
			expect(fetch403).toHaveBeenCalledTimes(1);

			const c2 = createLiveClient({
				clientId: 'forbidden-perm',
				fetch: fetch403 as unknown as typeof fetch,
				backoffMs: [10],
				debounceMs: 5
			});
			c2.start();
			await until(() => c2.connection.state === 'idle');
			await new Promise((r) => setTimeout(r, 30));
			expect(fetch403).toHaveBeenCalledTimes(2);
			expect(onNotMember).toHaveBeenCalledTimes(1);
		} finally {
			configureRequests({ onNotMember: undefined });
		}
	});
});
