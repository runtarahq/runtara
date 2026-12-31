// Svelte glue for live data. An area calls useLive() with its topics, how to
// load its data and how to apply an event. It subscribes while the component is
// mounted and `active` (visible), and unsubscribes when it leaves.
import type { LiveEvent } from '#lib/api/types.js';
import type { Result } from '#lib/api/client.js';
import type { ConnectionState } from './connection';
import type { LiveClient } from './live';
import { LiveResource, REFETCH } from './resource';

export { REFETCH };

let client: LiveClient | null = null;

export const liveState = $state<{ connection: ConnectionState }>({ connection: 'connecting' });

export function installLiveClient(c: LiveClient) {
	client = c;
	c.onState((s) => (liveState.connection = s));
	liveState.connection = c.connection.state;
}

export function liveClient(): LiveClient {
	if (!client) throw new Error('The live client is not installed');
	return client;
}

export interface UseLiveOptions<D> {
	topics: string[];
	load(): Promise<Result<D>>;
	apply?(data: D, event: LiveEvent): D | typeof REFETCH;
	/** False while off screen: no subscription, no fetch. */
	active?: boolean;
	/** When this changes, clear stale `data` and `error` before starting the next load. */
	key?: unknown;
}

export interface LiveData<D> {
	readonly data: D | null;
	readonly loading: boolean;
	readonly error: unknown;
	refresh(): Promise<void>;
}

/**
 * Reactive live data. `options` is read inside an effect: when its topics,
 * load or active change, the area re-subscribes and refetches.
 */
export function useLive<D>(options: () => UseLiveOptions<D>): LiveData<D> {
	let data = $state<D | null>(null);
	let loading = $state(true);
	let error = $state<unknown>(null);
	let resource: LiveResource<D> | null = null;
	let hasKey = false;
	let lastKey: unknown;

	$effect(() => {
		const o = options();
		if ('key' in o) {
			if (hasKey && o.key !== lastKey) {
				data = null;
				loading = true;
				error = null;
			}
			hasKey = true;
			lastKey = o.key;
		}
		if (o.active === false) return;
		let loadedThisRun = false;
		error = null;
		const r = new LiveResource<D>(liveClient().manager, {
			topics: o.topics,
			load: () => o.load(),
			apply: o.apply ? (d, e) => o.apply!(d, e) : undefined,
			onData: (d) => {
				loadedThisRun = true;
				data = d;
				error = null;
			},
			onError: (e) => {
				error = e;
				if (!loadedThisRun) data = null;
			},
			onLoading: (l) => (loading = l)
		});
		resource = r;
		r.start();
		return () => {
			r.stop();
			if (resource === r) resource = null;
		};
	});

	return {
		get data() {
			return data;
		},
		get loading() {
			return loading;
		},
		get error() {
			return error;
		},
		refresh: () => resource?.refresh() ?? Promise.resolve()
	};
}

/** Attachment: sets `visible` from an IntersectionObserver, so off-screen areas hold no subscription. */
export function observeVisible(set: (v: boolean) => void) {
	return (node: Element) => {
		if (typeof IntersectionObserver === 'undefined') {
			set(true);
			return;
		}
		const io = new IntersectionObserver((entries) => set(entries.some((e) => e.isIntersecting)), {
			rootMargin: '100px'
		});
		io.observe(node);
		return () => io.disconnect();
	};
}
