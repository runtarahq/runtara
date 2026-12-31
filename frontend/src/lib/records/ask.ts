// Asking the server about records. Queries take turns per workspace (runtara
// docs/workflow-records.md), so the console asks one at a time, and when the server is busy
// (429) it waits and asks again, saying so, rather than showing an error.
import { ApiRequestError, core } from '#lib/api/client.js';
import type { RunQueryResult, SchemaField, WorkflowState } from '#lib/api/types.js';
import type { Query } from './query';

let chain: Promise<unknown> = Promise.resolve();
let retryMs = 1500;
const MAX_TRIES = 12;

/** Tests shorten the wait between tries. */
export function setRetryDelay(ms: number) {
	retryMs = ms;
}

/** A query that was no longer wanted by the time its turn came. */
export class Stale extends Error {
	constructor() {
		super('stale');
	}
}

export interface AskOptions {
	/** Called with true while the server is busy and the query waits to try again. */
	onBusy?: (busy: boolean) => void;
	/** True when the answer is no longer wanted: the query is skipped. */
	stale?: () => boolean;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function isBusy(e: unknown): boolean {
	return e instanceof ApiRequestError && e.status === 429;
}

export function ask(workflow: string, query: Query, o: AskOptions = {}): Promise<RunQueryResult> {
	const run = async () => {
		for (let i = 0; ; i++) {
			if (o.stale?.()) throw new Stale();
			try {
				const { data } = await core.queryRuns({ workflow, query });
				o.onBusy?.(false);
				return data;
			} catch (e) {
				if (!isBusy(e) || i >= MAX_TRIES) {
					o.onBusy?.(false);
					throw e;
				}
				o.onBusy?.(true);
				await sleep(retryMs);
			}
		}
	};
	const next = chain.then(run, run);
	chain = next.catch(() => undefined);
	return next;
}

let states: { at: number; data: Promise<WorkflowState[]> } | null = null;

/** Every workflow's declared state, shared for a few seconds between the screens that need it. */
export function stateSchemas(): Promise<WorkflowState[]> {
	if (!states || Date.now() - states.at > 10_000) {
		const data = core.runStates().then((r) => r.data ?? []);
		states = { at: Date.now(), data };
		data.catch(() => (states = null));
	}
	return states.data;
}

export function forgetStateSchemas() {
	states = null;
}

/** One workflow's declared state fields (empty when it declares none). */
export async function stateSchemaOf(workflowId: string): Promise<Record<string, SchemaField>> {
	const all = await stateSchemas();
	return all.find((w) => w.workflowId === workflowId)?.stateSchema ?? {};
}
