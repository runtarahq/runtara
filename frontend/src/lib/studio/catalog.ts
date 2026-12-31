// The Studio's agent catalog, loaded as it is needed (runtara-cloud docs/agent-catalog-api.md,
// A7): the schemas of the capabilities a workflow uses, in one batch, then one more whenever a
// step is added or a capability picked. Browsing and search answer summaries only and never
// enter the validator.
import { SvelteMap } from 'svelte/reactivity';
import { core } from '#lib/api/client.js';
import type { AgentCapabilityInfo, CapabilityRef } from '#lib/api/types.js';
import type { FlowGraphView } from './types';
import {
	addAgentCapabilitiesToCatalog,
	ensureWasmLoaded,
	hasCapabilitySchema,
	isAgentCatalogComplete,
	isAgentCatalogLoaded
} from './wasm';

/** At most this many capabilities per `POST /capabilities/schemas`. */
export const SCHEMA_BATCH_MAX = 100;

const key = (ref: CapabilityRef) => `${ref.agentId}\u0000${ref.capabilityId}`;

/** Capabilities asked for already (loaded, or answered as not found): never asked again. */
const asked = new Set<string>();
const inflight = new Map<string, Promise<void>>();
/**
 * Each loaded capability as the server answered it. The validator keeps only what it checks
 * with; the words for people (display names, `summary`) are read from here.
 */
const answered = new SvelteMap<string, AgentCapabilityInfo>();
/** Each loaded capability's agent's name, as the server answered it. */
const agentNames = new SvelteMap<string, string>();

/** Forgets what was asked (tests, and a workspace switch). */
export function resetStudioCatalog(): void {
	asked.clear();
	inflight.clear();
	answered.clear();
	agentNames.clear();
}

/** A loaded capability's agent's name, or null before it is loaded. */
export function agentName(agentId: string): string | null {
	return agentNames.get(agentId) ?? null;
}

/** A loaded capability as the server described it, or null before it is loaded. */
export function capabilityInfo(agentId: string, capabilityId: string): AgentCapabilityInfo | null {
	return answered.get(key({ agentId, capabilityId })) ?? null;
}

/** The `(agent, capability)` pairs a workflow's graph uses: its app steps. */
export function workflowCapabilities(graph: FlowGraphView | null | undefined): CapabilityRef[] {
	const seen = new Set<string>();
	const refs: CapabilityRef[] = [];
	const add = (agentId: string | undefined, capabilityId: string | undefined) => {
		if (!agentId || !capabilityId) return;
		const ref = { agentId, capabilityId };
		if (seen.has(key(ref))) return;
		seen.add(key(ref));
		refs.push(ref);
	};
	for (const node of graph?.nodes ?? []) {
		const d = node.detail;
		if (d.kind === 'agent') add(d.agentId, d.capabilityId);
	}
	return refs;
}

/** Of `refs`, those the validator does not hold and that were not asked for already. */
export function missingCapabilities(refs: CapabilityRef[]): CapabilityRef[] {
	if (isAgentCatalogComplete()) return [];
	return refs.filter(
		(ref) => !asked.has(key(ref)) && !hasCapabilitySchema(ref.agentId, ref.capabilityId)
	);
}

/**
 * Loads the schemas of `refs` the validator does not hold yet: one request per hundred, added
 * with `addAgentCapabilities`. Resolves once they are in (or failed: a failure is not
 * remembered, so the next call asks again). Calls for the same capability share one request.
 * Returns whether anything was added.
 */
export async function loadCapabilities(refs: CapabilityRef[]): Promise<boolean> {
	await ensureWasmLoaded();
	// Without a catalog the validator takes every agent for missing: start an empty partial one.
	if (!isAgentCatalogLoaded()) await addAgentCapabilitiesToCatalog([]);
	const pending = refs.map((ref) => inflight.get(key(ref))).filter(Boolean) as Promise<void>[];
	const wanted = missingCapabilities(refs).filter((ref) => !inflight.has(key(ref)));
	let added = false;
	const batches: Promise<void>[] = [];
	for (let i = 0; i < wanted.length; i += SCHEMA_BATCH_MAX) {
		const chunk = wanted.slice(i, i + SCHEMA_BATCH_MAX);
		const batch = (async () => {
			const answer = await core.capabilitySchemas(chunk);
			for (const ref of chunk) asked.add(key(ref));
			for (const agent of answer.agents) {
				if (agent.name?.trim()) agentNames.set(agent.id, agent.name.trim());
				for (const cap of agent.capabilities ?? []) {
					answered.set(key({ agentId: agent.id, capabilityId: cap.id }), cap);
				}
			}
			if (answer.agents.length > 0) {
				const res = await addAgentCapabilitiesToCatalog(answer);
				if (res.success) added = true;
			}
		})().finally(() => {
			for (const ref of chunk) inflight.delete(key(ref));
		});
		for (const ref of chunk) inflight.set(key(ref), batch);
		batches.push(batch);
	}
	await Promise.all([...pending, ...batches]);
	return added;
}
