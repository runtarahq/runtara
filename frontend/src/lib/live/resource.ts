// Live data for one UI area (13-api.md 3.4, "Snapshot and stream agree"):
// subscribe first, then fetch; hold events until the data arrives and apply
// only those newer than its Live-Cursor.
import type { Cursor, LiveEvent } from '#lib/api/types.js';
import type { Result } from '#lib/api/client.js';
import type { SubscriptionManager } from './subscriptions';

/** Returned by an apply function that cannot update in place. */
export const REFETCH = Symbol('refetch');

/**
 * Returns the minimum Live-Cursor across multiple snapshot results (13-api.md §3.4).
 * `null`/`undefined` entries (skipped optional requests) are ignored; an empty
 * string (`''`, missing header) yields `''` so buffered events are not skipped.
 */
export function minCursor(...cursors: Array<Cursor | null | undefined>): Cursor {
	let min: Cursor | null = null;
	for (const c of cursors) {
		if (c == null) continue;
		if (c === '') return '';
		if (min === null || c < min) min = c;
	}
	return min ?? '';
}

export interface ResourceOptions<D> {
	topics: string[];
	load(): Promise<Result<D>>;
	/** Applies an event to the data: return the new data, the same data, or REFETCH. */
	apply?(data: D, event: LiveEvent): D | typeof REFETCH;
	onData(data: D): void;
	onError?(error: unknown): void;
	onLoading?(loading: boolean): void;
}

export class LiveResource<D> {
	private data: D | null = null;
	private cursor: Cursor = '';
	private buffer: LiveEvent[] | null = null;
	private unsubscribe: (() => void) | null = null;
	private generation = 0;

	constructor(
		private manager: SubscriptionManager,
		private o: ResourceOptions<D>
	) {}

	start() {
		if (this.unsubscribe) return;
		this.unsubscribe = this.manager.subscribe(this.o.topics, {
			onEvent: (e) => this.event(e),
			onResync: () => void this.refresh()
		});
		void this.refresh();
	}

	stop() {
		this.unsubscribe?.();
		this.unsubscribe = null;
		this.generation++;
		this.buffer = null;
	}

	async refresh(): Promise<void> {
		const gen = ++this.generation;
		this.buffer = [];
		this.o.onLoading?.(true);
		try {
			await this.manager.synced(this.o.topics);
			if (gen !== this.generation) return;
			const { data, cursor } = await this.o.load();
			if (gen !== this.generation) return;
			const held = this.buffer ?? [];
			this.buffer = null;
			this.data = data;
			this.cursor = cursor;
			for (const e of held) if (this.apply(e) === 'refetch') return;
			// Report the data with the held events applied, not the bare snapshot.
			const latest: D | null = this.data;
			if (latest !== null) this.o.onData(latest);
		} catch (err) {
			if (gen !== this.generation) return;
			this.buffer = null;
			this.o.onError?.(err);
		} finally {
			if (gen === this.generation) this.o.onLoading?.(false);
		}
	}

	private event(e: LiveEvent) {
		if (this.buffer) {
			this.buffer.push(e);
			return;
		}
		if (this.data === null) return;
		if (this.apply(e) === 'applied') this.o.onData(this.data);
	}

	/** Applies one event: skipped when the data already includes it; refetch when it cannot apply in place. */
	private apply(e: LiveEvent): 'applied' | 'skipped' | 'refetch' {
		if (this.cursor && e.cursor <= this.cursor) return 'skipped';
		if (!this.o.apply) {
			void this.refresh();
			return 'refetch';
		}
		const next = this.o.apply(this.data as D, e);
		if (next === REFETCH) {
			void this.refresh();
			return 'refetch';
		}
		this.data = next;
		this.cursor = e.cursor;
		return 'applied';
	}
}
