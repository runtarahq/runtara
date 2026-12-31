// Scoped subscriptions (13-api.md 3.2): UI areas declare the topics they show;
// the manager keeps a reference-counted set and sends the whole set when it changes.
import type { LiveEvent, LiveEventMap } from '#lib/api/types.js';

export interface Subscriber {
	onEvent(event: LiveEvent): void;
	/** Missed events cannot be replayed: refetch this area's data. */
	onResync(): void;
}

interface Entry {
	topics: string[];
	sub: Subscriber;
}

interface Waiter {
	topics: string[];
	resolve(): void;
	timer: ReturnType<typeof setTimeout>;
}

export interface ManagerOptions {
	/** Sends the full topic set to the server. Rejects when the client is unknown. */
	sendTopics(topics: string[]): Promise<void>;
	debounceMs?: number;
}

export class SubscriptionManager {
	private entries = new Set<Entry>();
	private counts = new Map<string, number>();
	private connected = false;
	private sent: string | null = null;
	private timer: ReturnType<typeof setTimeout> | null = null;
	private sending: Promise<void> | null = null;
	private dirty = false;
	private waiters: Waiter[] = [];

	constructor(private o: ManagerOptions) {}

	/** Subscribes an area to topics; returns its unsubscribe. */
	subscribe(topics: string[], sub: Subscriber): () => void {
		const entry: Entry = { topics: [...new Set(topics)], sub };
		this.entries.add(entry);
		for (const t of entry.topics) this.counts.set(t, (this.counts.get(t) ?? 0) + 1);
		this.schedule();
		let done = false;
		return () => {
			if (done) return;
			done = true;
			this.entries.delete(entry);
			for (const t of entry.topics) {
				const n = (this.counts.get(t) ?? 1) - 1;
				if (n <= 0) this.counts.delete(t);
				else this.counts.set(t, n);
			}
			this.schedule();
		};
	}

	/** Whether the underlying SSE stream has completed handshake and is connected. */
	get isConnected(): boolean {
		return this.connected;
	}

	/** The topics some area on screen holds now. */
	topics(): string[] {
		return [...this.counts.keys()].sort();
	}

	/**
	 * Resolves once the server holds all these topics, so data fetched afterwards
	 * cannot miss an event. Resolves at once while disconnected: the next ready
	 * refetches every area anyway.
	 */
	synced(topics: string[]): Promise<void> {
		if (!this.connected || this.has(topics)) return Promise.resolve();
		return new Promise((resolve) => {
			const waiter: Waiter = {
				topics,
				resolve: () => {
					clearTimeout(waiter.timer);
					resolve();
				},
				timer: setTimeout(() => {
					const idx = this.waiters.indexOf(waiter);
					if (idx !== -1) this.waiters.splice(idx, 1);
					resolve();
				}, 3000)
			};
			this.waiters.push(waiter);
		});
	}

	/** The stream is ready. When not resumed, re-send everything and refetch every area. */
	handleReady(ready: LiveEventMap['ready']) {
		this.connected = true;
		if (!ready.resumed) {
			this.sent = null;
			this.flush();
			for (const e of [...this.entries]) e.sub.onResync();
			return;
		}
		const server = new Set(ready.topics);
		this.sent = [...server].sort().join('\n');
		if (this.sent === this.topics().join('\n')) {
			this.release();
			return;
		}
		this.flush();
		// Areas that subscribed while the stream was down missed events: refetch them.
		for (const e of [...this.entries]) if (e.topics.some((t) => !server.has(t))) e.sub.onResync();
	}

	handleDisconnect() {
		this.connected = false;
		this.release();
	}

	/** The server holds these topics, and no change to its set is pending or in flight. */
	private has(topics: string[]): boolean {
		if (this.sent === null || this.sending || this.timer) return false;
		const sent = new Set(this.sent.split('\n'));
		return topics.every((t) => sent.has(t));
	}

	private release(forceAll = false) {
		const keep: Waiter[] = [];
		for (const w of this.waiters) {
			if (forceAll || !this.connected || this.has(w.topics)) w.resolve();
			else keep.push(w);
		}
		this.waiters = keep;
	}

	handleEvent(event: LiveEvent) {
		if (event.type === 'resync') {
			const hit = new Set(event.data.topics);
			for (const e of [...this.entries]) if (e.topics.some((t) => hit.has(t))) e.sub.onResync();
			return;
		}
		const topics = new Set(event.topics);
		for (const e of [...this.entries]) {
			if (!e.topics.some((t) => topics.has(t))) continue;
			if (event.refetch) e.sub.onResync();
			else e.sub.onEvent(event);
		}
	}

	private schedule() {
		if (this.timer) clearTimeout(this.timer);
		this.timer = setTimeout(() => {
			this.timer = null;
			this.flush();
		}, this.o.debounceMs ?? 50);
	}

	private flush() {
		if (!this.connected) return;
		const want = this.topics();
		const key = want.join('\n');
		if (key === this.sent && !this.sending) {
			this.release();
			return;
		}
		if (this.sending) {
			this.dirty = true;
			return;
		}
		let failed = false;
		this.sending = this.o
			.sendTopics(want)
			.then(
				() => {
					this.sent = key;
				},
				() => {
					// Unknown client or offline: the next ready re-sends.
					this.sent = null;
					failed = true;
				}
			)
			.finally(() => {
				this.sending = null;
				if (this.dirty) {
					this.dirty = false;
					this.flush();
				}
				this.release(failed && !this.sending && !this.timer);
			});
	}
}
