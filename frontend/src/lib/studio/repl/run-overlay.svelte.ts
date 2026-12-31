import { ApiRequestError, core } from '#lib/api/client.js';
import type { LiveEvent, RunDetail, RunStep } from '#lib/api/types.js';
import { isAiStep } from '#lib/domain/ai-step.js';
import {
	appendStreamChunk,
	emptyStreamState,
	hydrateStreamFromEvents,
	type AiStreamState
} from '#lib/domain/ai-stream.js';
import { topics } from '#lib/domain/topics.js';
import type { LiveClient } from '#lib/live/live.js';
import { minCursor, LiveResource, REFETCH } from '#lib/live/resource.js';
import { liveClient } from '#lib/live/use-live.svelte.js';

interface RunOverlaySnapshot {
	run: RunDetail;
	steps: RunStep[];
	stream: AiStreamState;
	streamCursor: string;
}

export interface RunOverlayOptions {
	pollIntervalMs?: number;
	maxPollAttempts?: number;
}

const DEFAULT_POLL_INTERVAL_MS = 500;
const DEFAULT_MAX_POLL_ATTEMPTS = 60;

const TERMINAL_RUN_STATUSES = new Set(['failed', 'cancelled', 'canceled', 'completed', 'sample']);

function isNonTerminalRunStatus(status: string | null | undefined): boolean {
	if (!status) return false;
	return !TERMINAL_RUN_STATUSES.has(status.toLowerCase());
}

/** The run's steps by id; ids are never parsed. */
function indexSteps(steps: RunStep[]): Record<string, RunStep> {
	const map: Record<string, RunStep> = {};
	for (const step of steps) {
		map[step.stepId] = step;
	}
	return map;
}

function upsertStep(steps: RunStep[], next: RunStep): RunStep[] {
	let found = false;
	const updated = steps.map((s) => {
		if (s.stepId === next.stepId) {
			found = true;
			return next;
		}
		return s;
	});
	return found ? updated : [...updated, next];
}

export class RunOverlayController {
	runId = $state<string | null>(null);
	runDetail = $state.raw<RunDetail | null>(null);
	stepsById = $state.raw<Record<string, RunStep> | null>(null);
	streamByTurn = $state.raw<AiStreamState>(emptyStreamState());
	loading = $state<boolean>(false);
	notFound = $state<boolean>(false);
	error = $state<string | null>(null);

	private resource: LiveResource<RunOverlaySnapshot> | null = null;
	private live: LiveClient | null = null;
	private unsubscribeLiveState: (() => void) | null = null;
	private pollTimer: ReturnType<typeof setTimeout> | null = null;
	private pollAttempts = 0;
	private pollInFlight = false;
	private activeRunKey: string | null = null;
	private seq = 0;
	private snapshotGen = 0;
	private readonly pollIntervalMs: number;
	private readonly maxPollAttempts: number;

	constructor(options: RunOverlayOptions = {}) {
		this.pollIntervalMs = options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS;
		this.maxPollAttempts = options.maxPollAttempts ?? DEFAULT_MAX_POLL_ATTEMPTS;
	}

	setRunId(nextRunId: string | null): void {
		const normalized = nextRunId?.trim() || null;
		if (normalized === this.runId && (normalized === null || this.activeRunKey === normalized)) {
			return;
		}

		this.stopSubscription();
		this.seq += 1;
		const mySeq = this.seq;
		this.runId = normalized;
		this.activeRunKey = normalized;
		this.runDetail = null;
		this.stepsById = null;
		this.streamByTurn = emptyStreamState();
		this.notFound = false;
		this.error = null;

		if (!normalized) {
			this.loading = false;
			return;
		}

		this.loading = true;

		const client = (() => {
			try {
				return liveClient();
			} catch {
				return null;
			}
		})();

		if (client) {
			this.live = client;
			this.unsubscribeLiveState = client.onState((state) => {
				if (mySeq !== this.seq) return;
				if (state === 'live') {
					this.clearPollTimer();
				} else {
					this.maybeScheduleFallbackPoll(normalized, mySeq);
				}
			});
			const res = new LiveResource<RunOverlaySnapshot>(client.manager, {
				topics: [topics.run(normalized)],
				load: async () => {
					const run = await core.run(normalized);
					const steps = await core.steps(run.data.workflowId, normalized);
					let stream = emptyStreamState();
					let streamCursor = '';
					if (steps.data.steps.some((s) => isAiStep(s))) {
						const evRes = await core
							.stepEvents(run.data.workflowId, normalized, {
								subtype: 'ai.output',
								sortOrder: 'asc',
								limit: 1000
							})
							.catch(() => null);
						if (evRes) {
							stream = hydrateStreamFromEvents(evRes.data.events);
							streamCursor = evRes.cursor ?? '';
						}
					}
					return {
						data: { run: run.data, steps: steps.data.steps, stream, streamCursor },
						cursor: minCursor(run.cursor, steps.cursor)
					};
				},
				apply: (d: RunOverlaySnapshot, e: LiveEvent): RunOverlaySnapshot | typeof REFETCH => {
					if (e.type === 'run.changed' && e.data.run.id === normalized) {
						if (e.data.run.status !== d.run.status) {
							return REFETCH;
						}
						return {
							...d,
							run: {
								...d.run,
								...e.data.run
							}
						};
					}
					if (e.type === 'run.step' && e.data.runId === normalized) {
						return {
							...d,
							steps: upsertStep(d.steps, e.data.step)
						};
					}
					if (e.type === 'run.output' && e.data.runId === normalized) {
						if (d.streamCursor && e.cursor && e.cursor <= d.streamCursor) {
							return d;
						}
						return {
							...d,
							stream: appendStreamChunk(d.stream, e.data.output)
						};
					}
					return d;
				},
				onData: (snapshot) => {
					if (mySeq !== this.seq) return;
					this.snapshotGen += 1;
					this.runDetail = snapshot.run;
					this.stepsById = indexSteps(snapshot.steps);
					this.streamByTurn = snapshot.stream;
					this.notFound = false;
					this.error = null;
					this.maybeScheduleFallbackPoll(normalized, mySeq);
				},
				onError: (err) => {
					if (mySeq !== this.seq) return;
					this.snapshotGen += 1;
					this.clearPollTimer();
					this.runDetail = null;
					this.stepsById = null;
					this.streamByTurn = emptyStreamState();
					this.notFound = err instanceof ApiRequestError && err.status === 404;
					this.error = err instanceof Error ? err.message : String(err);
				},
				onLoading: (isLoading) => {
					if (mySeq !== this.seq) return;
					this.loading = isLoading;
				}
			});
			this.resource = res;
			res.start();
			return;
		}

		void this.loadDirectly(normalized, mySeq);
	}

	private isSseConnected(): boolean {
		return this.live?.manager.isConnected ?? false;
	}

	private shouldPollFallback(): boolean {
		if (!this.runDetail) return false;
		return isNonTerminalRunStatus(this.runDetail.status);
	}

	private clearPollTimer(): void {
		if (this.pollTimer !== null) {
			clearTimeout(this.pollTimer);
			this.pollTimer = null;
		}
	}

	private maybeScheduleFallbackPoll(targetRunId: string, mySeq: number): void {
		if (
			mySeq !== this.seq ||
			this.activeRunKey !== targetRunId ||
			this.isSseConnected() ||
			!this.shouldPollFallback() ||
			this.pollTimer !== null ||
			this.pollInFlight ||
			this.pollAttempts >= this.maxPollAttempts
		) {
			return;
		}
		this.pollTimer = setTimeout(() => {
			this.pollTimer = null;
			void this.pollOnce(targetRunId, mySeq);
		}, this.pollIntervalMs);
	}

	private async pollOnce(targetRunId: string, mySeq: number): Promise<void> {
		if (
			mySeq !== this.seq ||
			this.activeRunKey !== targetRunId ||
			this.isSseConnected() ||
			!this.shouldPollFallback() ||
			this.pollInFlight ||
			this.pollAttempts >= this.maxPollAttempts
		) {
			return;
		}
		const mySnapshotGen = this.snapshotGen;
		this.pollInFlight = true;
		this.pollAttempts += 1;
		try {
			const runRes = await core.run(targetRunId);
			if (mySeq !== this.seq || this.isSseConnected() || mySnapshotGen !== this.snapshotGen) {
				return;
			}
			const stepsRes = await core.steps(runRes.data.workflowId, targetRunId);
			if (mySeq !== this.seq || this.isSseConnected() || mySnapshotGen !== this.snapshotGen) {
				return;
			}
			this.snapshotGen += 1;
			this.runDetail = runRes.data;
			this.stepsById = indexSteps(stepsRes.data.steps);
			this.notFound = false;
			this.error = null;
		} catch (err) {
			if (mySeq !== this.seq || this.isSseConnected() || mySnapshotGen !== this.snapshotGen) {
				return;
			}
			if (err instanceof ApiRequestError && err.status === 404) {
				this.snapshotGen += 1;
				this.runDetail = null;
				this.stepsById = null;
				this.notFound = true;
				this.error = err.message;
				return;
			}
			// Preserve existing snapshot on transient polling error; bounded retries continue.
		} finally {
			if (mySeq === this.seq) {
				this.pollInFlight = false;
				this.maybeScheduleFallbackPoll(targetRunId, mySeq);
			}
		}
	}

	private async loadDirectly(targetRunId: string, mySeq: number): Promise<void> {
		try {
			const runRes = await core.run(targetRunId);
			if (mySeq !== this.seq) return;
			const stepsRes = await core.steps(runRes.data.workflowId, targetRunId);
			if (mySeq !== this.seq) return;
			this.snapshotGen += 1;
			this.runDetail = runRes.data;
			this.stepsById = indexSteps(stepsRes.data.steps);
			this.notFound = false;
			this.error = null;
			this.maybeScheduleFallbackPoll(targetRunId, mySeq);
		} catch (err) {
			if (mySeq !== this.seq) return;
			this.snapshotGen += 1;
			this.runDetail = null;
			this.stepsById = null;
			this.notFound = err instanceof ApiRequestError && err.status === 404;
			this.error = err instanceof Error ? err.message : String(err);
		} finally {
			if (mySeq === this.seq) this.loading = false;
		}
	}

	private stopSubscription(): void {
		this.clearPollTimer();
		this.pollAttempts = 0;
		this.pollInFlight = false;
		this.snapshotGen += 1;
		if (this.unsubscribeLiveState) {
			this.unsubscribeLiveState();
			this.unsubscribeLiveState = null;
		}
		this.live = null;
		if (this.resource) {
			this.resource.stop();
			this.resource = null;
		}
		this.activeRunKey = null;
	}

	clear(): void {
		this.setRunId(null);
	}

	destroy(): void {
		this.stopSubscription();
		this.seq += 1;
	}
}
