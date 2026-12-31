import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { live as liveApi } from '#lib/api/client.js';
import type { LiveEvent } from '#lib/api/types.js';
import { createLiveClient } from './live';
import { installLiveClient, observeVisible, useLive, type LiveData } from './use-live.svelte';

describe('useLive', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(() => {
		vi.restoreAllMocks();
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(() => {
		liveClient.stop();
		vi.unstubAllGlobals();
	});

	it('clears stale error, data, and resets loading when key changes concurrently with active: false (A3)', async () => {
		let key = $state('a');
		let active = $state(true);
		const load = vi.fn((k: string) =>
			k === 'b'
				? Promise.reject(new Error('fail-on-b'))
				: Promise.resolve({ data: `ok-${k}`, cursor: '1' })
		);

		let res!: LiveData<string>;
		const stop = $effect.root(() => {
			res = useLive(() => {
				const k = key;
				return {
					topics: [`item:${k}`],
					key: k,
					active,
					load: () => load(k)
				};
			});
		});

		try {
			flushSync();
			await vi.waitFor(() => expect(res.data).toBe('ok-a'));
			expect(res.loading).toBe(false);
			expect(res.error).toBeNull();

			// Switch to key 'b' which rejects.
			key = 'b';
			flushSync();
			await vi.waitFor(() => expect(res.error).toBeInstanceOf(Error));
			expect((res.error as Error).message).toBe('fail-on-b');
			expect(res.data).toBeNull();
			expect(res.loading).toBe(false);

			// Switch to key 'c' while deactivating simultaneously: error must be cleared immediately.
			const callsBeforeInactive = load.mock.calls.length;
			key = 'c';
			active = false;
			flushSync();
			expect(res.error).toBeNull();
			expect(res.data).toBeNull();
			expect(res.loading).toBe(true);
			expect(load.mock.calls.length).toBe(callsBeforeInactive);

			// Re-activating resumes cleanly for key 'c'.
			active = true;
			flushSync();
			await vi.waitFor(() => expect(res.data).toBe('ok-c'));
			expect(res.error).toBeNull();
			expect(res.loading).toBe(false);
		} finally {
			stop();
		}
	});

	it('clears stale error when key changes while already inactive', async () => {
		let key = $state('b');
		let active = $state(true);
		const load = vi.fn((k: string) =>
			k === 'b'
				? Promise.reject(new Error('fail-on-b'))
				: Promise.resolve({ data: `ok-${k}`, cursor: '1' })
		);

		let res!: LiveData<string>;
		const stop = $effect.root(() => {
			res = useLive(() => {
				const k = key;
				return {
					topics: [`item:${k}`],
					key: k,
					active,
					load: () => load(k)
				};
			});
		});

		try {
			flushSync();
			await vi.waitFor(() => expect(res.error).toBeInstanceOf(Error));

			active = false;
			flushSync();
			expect((res.error as Error).message).toBe('fail-on-b');

			key = 'c';
			flushSync();
			expect(res.error).toBeNull();
			expect(res.data).toBeNull();
			expect(res.loading).toBe(true);
		} finally {
			stop();
		}
	});

	it('updates topics, reloads, applies live events, and supports refresh() on reactive options() changes', async () => {
		let spaceId = $state('sp_1');
		let version = 0;
		const load = vi.fn((sp: string) => {
			version += 1;
			return Promise.resolve({ data: `${sp}:v${version}`, cursor: '000000000001' });
		});

		let res!: LiveData<string>;
		const stop = $effect.root(() => {
			res = useLive(() => {
				const sp = spaceId;
				return {
					topics: [`rollup:${sp}`],
					load: () => load(sp),
					apply: (d: string, e: LiveEvent) =>
						e.type === 'rollup.changed' ? `${d}+ev(${e.cursor})` : d
				};
			});
		});

		try {
			flushSync();
			await vi.waitFor(() => expect(res.data).toBe('sp_1:v1'));
			expect(liveClient.manager.topics()).toEqual(['rollup:sp_1']);

			// Live event applies in place
			liveClient.manager.handleEvent({
				cursor: '000000000002',
				type: 'rollup.changed',
				at: '',
				topics: ['rollup:sp_1'],
				data: { rollup: {} }
			} as unknown as LiveEvent);
			expect(res.data).toBe('sp_1:v1+ev(000000000002)');

			// Manual refresh reloads current options
			await res.refresh();
			expect(res.data).toBe('sp_1:v2');

			// Reactive options() change switches subscription and reloads
			spaceId = 'sp_2';
			flushSync();
			await vi.waitFor(() => expect(res.data).toBe('sp_2:v3'));
			expect(liveClient.manager.topics()).toEqual(['rollup:sp_2']);
		} finally {
			stop();
		}
		expect(liveClient.manager.topics()).toEqual([]);
	});

	it('skips fetch and subscription when active is false, and unsubscribes on deactivation', async () => {
		let active = $state(false);
		const load = vi.fn(() => Promise.resolve({ data: 'loaded', cursor: '000000000001' }));

		let res!: LiveData<string>;
		const stop = $effect.root(() => {
			res = useLive(() => ({
				topics: ['rollup:sp_1'],
				active,
				load
			}));
		});

		try {
			flushSync();
			expect(load).not.toHaveBeenCalled();
			expect(liveClient.manager.topics()).toEqual([]);
			await res.refresh();
			expect(load).not.toHaveBeenCalled();

			active = true;
			flushSync();
			await vi.waitFor(() => expect(res.data).toBe('loaded'));
			expect(liveClient.manager.topics()).toEqual(['rollup:sp_1']);

			active = false;
			flushSync();
			expect(liveClient.manager.topics()).toEqual([]);
		} finally {
			stop();
		}
	});

	it('onError keeps data when loadedThisRun is true on refresh, and clears data when loadedThisRun is false', async () => {
		let spaceId = $state('sp_1');
		let shouldFail = false;
		const load = vi.fn((sp: string) =>
			shouldFail
				? Promise.reject(new Error(`err-${sp}`))
				: Promise.resolve({ data: `ok-${sp}`, cursor: '000000000001' })
		);

		let res!: LiveData<string>;
		const stop = $effect.root(() => {
			res = useLive(() => {
				const sp = spaceId;
				return {
					topics: [`rollup:${sp}`],
					load: () => load(sp)
				};
			});
		});

		try {
			// Initial failure (loadedThisRun === false): data stays null
			shouldFail = true;
			flushSync();
			await vi.waitFor(() => expect(res.error).toBeInstanceOf(Error));
			expect(res.data).toBeNull();

			// Subsequent refresh succeeds in same run -> loadedThisRun becomes true
			shouldFail = false;
			await res.refresh();
			expect(res.data).toBe('ok-sp_1');
			expect(res.error).toBeNull();

			// Refresh failure in same run (loadedThisRun === true): data is preserved!
			shouldFail = true;
			await res.refresh();
			expect((res.error as Error).message).toBe('err-sp_1');
			expect(res.data).toBe('ok-sp_1');

			// Reactive param change starts a new run (loadedThisRun === false): failure clears stale data
			spaceId = 'sp_2';
			flushSync();
			await vi.waitFor(() => expect((res.error as Error | null)?.message).toBe('err-sp_2'));
			expect(res.data).toBeNull();
		} finally {
			stop();
		}
	});

	it('observeVisible falls back to set(true) when IntersectionObserver is undefined and drives active observers', () => {
		const el = document.createElement('div');
		const setFallback = vi.fn();
		vi.stubGlobal('IntersectionObserver', undefined);
		const cleanupFallback = observeVisible(setFallback)(el);
		expect(setFallback).toHaveBeenCalledTimes(1);
		expect(setFallback).toHaveBeenCalledWith(true);
		expect(cleanupFallback).toBeUndefined();

		let callback!: (entries: { isIntersecting: boolean }[]) => void;
		let receivedOpts: IntersectionObserverInit | undefined;
		const observeMock = vi.fn();
		const disconnectMock = vi.fn();
		const MockIntersectionObserver = vi.fn(function (
			cb: (entries: { isIntersecting: boolean }[]) => void,
			opts?: IntersectionObserverInit
		) {
			callback = cb;
			receivedOpts = opts;
			return {
				observe: observeMock,
				disconnect: disconnectMock
			};
		});
		vi.stubGlobal('IntersectionObserver', MockIntersectionObserver);

		const setActive = vi.fn();
		const cleanup = observeVisible(setActive)(el);
		expect(receivedOpts).toEqual({ rootMargin: '100px' });
		expect(observeMock).toHaveBeenCalledWith(el);

		callback([{ isIntersecting: false }, { isIntersecting: true }]);
		expect(setActive).toHaveBeenLastCalledWith(true);

		callback([{ isIntersecting: false }]);
		expect(setActive).toHaveBeenLastCalledWith(false);

		expect(typeof cleanup).toBe('function');
		cleanup!();
		expect(disconnectMock).toHaveBeenCalledTimes(1);
	});
});
