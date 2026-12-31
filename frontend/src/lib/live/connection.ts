// The live stream connection (13-api.md 3.4): one per tab. Reads SSE over fetch,
// watches for silence, reconnects with backoff and resumes from the last cursor.
import type { LiveEvent, LiveEventMap } from '#lib/api/types.js';
import { createSseParser } from './sse';

export type ConnectionState = 'connecting' | 'live' | 'reconnecting' | 'idle';

export interface ConnectionOptions {
	clientId: string;
	streamUrl(clientId: string, lastEventId: string | null): string;
	onReady(ready: LiveEventMap['ready']): void;
	onEvent(event: LiveEvent): void;
	onState(state: ConnectionState): void;
	onUnavailable?: () => void;
	onUnauthorized?: () => Promise<boolean>;
	onForbidden?: (code?: string) => void;
	fetch?: typeof fetch;
	/** Extra request headers (the access token). */
	headers?: () => Promise<Record<string, string>>;
	/** Delays between attempts; the last one repeats (1 s, 2 s, 5 s, 10 s, then 30 s). */
	backoffMs?: number[];
	/** Silence after which the stream counts as dropped. */
	staleMs?: number;
	jitter?: number;
	random?: () => number;
}

export class LiveConnection {
	state: ConnectionState = 'connecting';
	lastCursor: string | null = null;
	private abort: AbortController | null = null;
	private reader: ReadableStreamDefaultReader<string> | null = null;
	private attempt = 0;
	private serverRetryMs: number | null = null;
	private retryTimer: ReturnType<typeof setTimeout> | null = null;
	private watchdog: ReturnType<typeof setTimeout> | null = null;
	private stopped = true;
	private readonly backoff: number[];
	private readonly staleMs: number;

	constructor(private o: ConnectionOptions) {
		this.backoff = o.backoffMs ?? [1000, 2000, 5000, 10000, 30000];
		this.staleMs = o.staleMs ?? 35_000;
	}

	start() {
		if (!this.stopped) return;
		this.stopped = false;
		void this.connect();
	}

	stop() {
		this.stopped = true;
		this.serverRetryMs = null;
		this.clearTimers();
		const r = this.reader;
		this.reader = null;
		if (r) {
			this.abort = null;
			void r.cancel().catch(() => undefined);
		} else {
			this.abort?.abort();
			this.abort = null;
		}
	}

	/** Try now (the tab became visible, or the browser came back online). */
	reconnectNow() {
		if (this.stopped || this.state === 'live') return;
		if (this.state === 'connecting' && this.abort !== null) return;
		if (this.retryTimer) clearTimeout(this.retryTimer);
		this.retryTimer = null;
		if (this.abort !== null) {
			this.abort.abort();
			this.abort = null;
		}
		void this.connect();
	}

	/** Cuts the current stream and reconnects (used when the stream goes silent). */
	drop() {
		if (this.stopped) return;
		this.abort?.abort();
		this.abort = null;
		this.scheduleRetry();
	}

	private setState(s: ConnectionState) {
		if (this.state === s) return;
		this.state = s;
		this.o.onState(s);
	}

	private touch() {
		if (this.watchdog) clearTimeout(this.watchdog);
		this.watchdog = setTimeout(() => this.drop(), this.staleMs);
	}

	private clearTimers() {
		if (this.retryTimer) clearTimeout(this.retryTimer);
		if (this.watchdog) clearTimeout(this.watchdog);
		this.retryTimer = null;
		this.watchdog = null;
	}

	private async connect(retriedAuth = false) {
		this.abort?.abort();
		const abort = new AbortController();
		this.abort = abort;
		const f = this.o.fetch ?? fetch;
		try {
			const res = await f(this.o.streamUrl(this.o.clientId, this.lastCursor), {
				headers: {
					...(this.o.headers ? await this.o.headers() : {}),
					Accept: 'text/event-stream',
					...(this.lastCursor ? { 'Last-Event-ID': this.lastCursor } : {})
				},
				signal: abort.signal
			});
			if (abort !== this.abort || this.stopped) return;
			if (res.status === 404) {
				if (this.state === 'reconnecting') this.setState('idle');
				this.stop();
				return;
			}
			if (res.status === 503) {
				if (this.state === 'reconnecting') this.setState('idle');
				this.stop();
				this.o.onUnavailable?.();
				return;
			}
			if (res.status === 401) {
				const recovered =
					!retriedAuth && this.o.onUnauthorized ? await this.o.onUnauthorized() : false;
				if (abort !== this.abort || this.stopped) return;
				if (recovered) {
					this.abort = null;
					void this.connect(true);
					return;
				}
				if (this.state === 'reconnecting') this.setState('idle');
				this.stop();
				return;
			}
			if (res.status === 403) {
				const body = (await res.json().catch(() => null)) as {
					code?: unknown;
					error?: unknown;
				} | null;
				if (abort !== this.abort || this.stopped) return;
				const code =
					typeof body?.code === 'string'
						? body.code
						: typeof body?.error === 'string'
							? body.error
							: undefined;
				this.setState('idle');
				this.stop();
				this.o.onForbidden?.(code);
				return;
			}
			if (!res.ok || !res.body) throw new Error(`stream ${res.status}`);
			this.touch();
			const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
			this.reader = reader;
			const parser = createSseParser({
				onComment: () => this.touch(),
				onRetry: (ms) => {
					if (Number.isFinite(ms) && ms >= 0) this.serverRetryMs = ms;
				},
				onMessage: (m) => {
					this.touch();
					let e: LiveEvent;
					try {
						e = JSON.parse(m.data) as LiveEvent;
					} catch {
						return;
					}
					if (e.type === 'ready') {
						if (e.data.cursor && (!this.lastCursor || e.data.cursor > this.lastCursor)) {
							this.lastCursor = e.data.cursor;
						}
						this.attempt = 0;
						this.setState('live');
						this.o.onReady(e.data);
						return;
					}
					if (m.id) this.lastCursor = m.id;
					this.o.onEvent(e);
				}
			});
			try {
				for (;;) {
					const { value, done } = await reader.read();
					if (done) break;
					parser.push(value);
				}
			} finally {
				if (this.reader === reader) this.reader = null;
			}
			throw new Error('stream ended');
		} catch {
			if (abort !== this.abort || this.stopped) return; // replaced or stopped on purpose
			this.abort = null;
			this.scheduleRetry();
		}
	}

	private scheduleRetry() {
		if (this.stopped) return;
		if (this.watchdog) clearTimeout(this.watchdog);
		this.watchdog = null;
		this.setState('reconnecting');
		const base =
			this.attempt === 0 && this.serverRetryMs !== null
				? this.serverRetryMs
				: this.backoff[Math.min(this.attempt, this.backoff.length - 1)];
		const jitter = (this.o.jitter ?? 0.2) * base * (this.o.random ?? Math.random)();
		this.attempt++;
		if (this.retryTimer) clearTimeout(this.retryTimer);
		this.retryTimer = setTimeout(() => {
			this.retryTimer = null;
			void this.connect();
		}, base + jitter);
	}
}
