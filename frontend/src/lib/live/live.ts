// One live client for the app: the stream connection plus the subscription manager.
import { authHeaders, live as liveApi, requestContext } from '#lib/api/client.js';
import type { LiveEvent } from '#lib/api/types.js';
import { LiveConnection, type ConnectionState } from './connection';
import { SubscriptionManager } from './subscriptions';

export interface LiveClient {
	readonly manager: SubscriptionManager;
	readonly connection: LiveConnection;
	readonly clientId: string;
	start(): void;
	stop(): void;
	onState(fn: (s: ConnectionState) => void): () => void;
	/** Every event, for debugging only. */
	onAny(fn: (e: LiveEvent) => void): () => void;
}

export interface LiveClientOptions {
	clientId?: string;
	fetch?: typeof fetch;
	backoffMs?: number[];
	staleMs?: number;
	debounceMs?: number;
}

function newClientId(): string {
	// Per-tab in-memory UUID so duplicating a browser tab never shares a clientId.
	return crypto.randomUUID();
}

export function createLiveClient(o: LiveClientOptions = {}): LiveClient {
	const clientId = o.clientId ?? newClientId();
	const stateFns = new Set<(s: ConnectionState) => void>();
	const anyFns = new Set<(e: LiveEvent) => void>();
	const manager = new SubscriptionManager({
		debounceMs: o.debounceMs,
		sendTopics: async (topics) => {
			await liveApi.setTopics(clientId, topics);
		}
	});
	const connection = new LiveConnection({
		clientId,
		fetch: o.fetch,
		backoffMs: o.backoffMs,
		staleMs: o.staleMs,
		streamUrl: liveApi.streamUrl,
		headers: authHeaders,
		onUnavailable: () => requestContext().onUnavailable?.(),
		onUnauthorized: async () => (await requestContext().onUnauthorized?.()) ?? false,
		onForbidden: (code) => {
			if (code === 'NOT_A_MEMBER') requestContext().onNotMember?.();
		},
		onReady: (ready) => manager.handleReady(ready),
		onEvent: (e) => {
			for (const fn of anyFns) fn(e);
			manager.handleEvent(e);
		},
		onState: (s) => {
			if (s !== 'live') manager.handleDisconnect();
			for (const fn of stateFns) fn(s);
		}
	});

	let listeners: (() => void) | null = null;
	return {
		manager,
		connection,
		clientId,
		start() {
			connection.start();
			if (typeof window !== 'undefined' && !listeners) {
				const wake = () => connection.reconnectNow();
				const offline = () => connection.drop();
				const vis = () => document.visibilityState === 'visible' && wake();
				window.addEventListener('online', wake);
				window.addEventListener('offline', offline);
				document.addEventListener('visibilitychange', vis);
				listeners = () => {
					window.removeEventListener('online', wake);
					window.removeEventListener('offline', offline);
					document.removeEventListener('visibilitychange', vis);
				};
			}
		},
		stop() {
			connection.stop();
			manager.handleDisconnect();
			listeners?.();
			listeners = null;
		},
		onState(fn) {
			stateFns.add(fn);
			return () => stateFns.delete(fn);
		},
		onAny(fn) {
			anyFns.add(fn);
			return () => anyFns.delete(fn);
		}
	};
}
