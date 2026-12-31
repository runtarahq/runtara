import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { core } from '#lib/api/client.js';
import type { CapabilityRef } from '#lib/api/types.js';
import { capabilitySchemas, TEST_AGENT_CATALOG } from './test-helpers/catalog-fixture';
import {
	loadCapabilities,
	missingCapabilities,
	resetStudioCatalog,
	SCHEMA_BATCH_MAX,
	workflowCapabilities
} from './catalog';
import {
	ensureWasmLoaded,
	getAgentsFromWasm,
	isAgentCatalogComplete,
	isAgentCatalogLoaded,
	projectLispFlowGraph,
	setAgentCatalog,
	validateLispWorkflow
} from './wasm';

const SOURCE = `(ns demo.lazy
  (:require [runtara.core :as wf]
            [http :as h]
            [slack :as slack]
            [xero :as xero]
            [crm :as crm]))

(def config {:name "Lazy"})

(defn run [data]
  (let [resp ^{:id "fetch"} (h/http-request {:method "GET"})
        _ ^{:id "notify"} (slack/post-message {:channel "c" :text "t"})
        _ (mapv (fn [i] (xero/create-invoice {:n i})) [1 2])
        contact ^{:id "lookup"} (crm/get-contact {:id "c1"})]
    {:ok true}))
`;

function answerFromMock() {
	return vi
		.spyOn(core, 'capabilitySchemas')
		.mockImplementation((refs: CapabilityRef[]) =>
			Promise.resolve(capabilitySchemas(TEST_AGENT_CATALOG, refs))
		);
}

async function graphOf(source: string) {
	const res = await projectLispFlowGraph(source, null, { includeHelpers: true });
	if (!res.success) throw new Error(res.error);
	return res.flowGraph;
}

describe("the Studio's agent catalog, loaded as needed", () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('reads the capabilities a workflow uses from its graph: its app steps', async () => {
		expect(workflowCapabilities(await graphOf(SOURCE))).toEqual([
			{ agentId: 'http', capabilityId: 'http-request' },
			{ agentId: 'slack', capabilityId: 'post-message' },
			{ agentId: 'xero', capabilityId: 'create-invoice' },
			{ agentId: 'crm', capabilityId: 'get-contact' }
		]);
	});

	it('loads their schemas in one request into a partial catalog, and never asks twice', async () => {
		resetStudioCatalog();
		const schemas = answerFromMock();
		expect(isAgentCatalogLoaded()).toBe(false);
		const refs = workflowCapabilities(await graphOf(SOURCE));

		expect(await loadCapabilities(refs)).toBe(true);
		expect(schemas).toHaveBeenCalledTimes(1);
		expect(schemas.mock.calls[0][0]).toEqual(refs);
		expect(isAgentCatalogLoaded()).toBe(true);
		expect(isAgentCatalogComplete()).toBe(false);
		// Only what was asked for: no other agent, no other capability.
		const held = await getAgentsFromWasm();
		expect(held.map((a) => [a.id, a.capabilities.map((c) => c.id)])).toEqual([
			['http', ['http-request']],
			['slack', ['post-message']],
			['crm', ['get-contact']]
		]);

		// Loaded, or answered as not found (xero): nothing is asked again.
		expect(missingCapabilities(refs)).toEqual([]);
		await loadCapabilities(refs);
		expect(schemas).toHaveBeenCalledTimes(1);
	});

	it('validates with what it holds: what is not loaded is not missing', async () => {
		const res = await validateLispWorkflow(SOURCE);
		// xero is in no catalog loaded here, yet nothing says it does not exist…
		expect(res.errors.filter((e) => /E020|E021/.test(e))).toEqual([]);
		// …while the loaded http-request is checked: its url is required.
		expect(res.errors.some((e) => e.includes('url'))).toBe(true);
	});

	it('adds one more capability on demand, sharing a request already under way', async () => {
		const schemas = answerFromMock();
		const ref = { agentId: 'email', capabilityId: 'send-email' };
		const [a, b] = await Promise.all([loadCapabilities([ref]), loadCapabilities([ref])]);
		expect([a || b]).toEqual([true]);
		expect(schemas).toHaveBeenCalledTimes(1);
		expect(schemas.mock.calls[0][0]).toEqual([ref]);
	});

	it('asks again after a failed request', async () => {
		const ref = { agentId: 'postgres', capabilityId: 'query' };
		const schemas = answerFromMock().mockRejectedValueOnce(new Error('offline'));
		await expect(loadCapabilities([ref])).rejects.toThrow('offline');
		expect(missingCapabilities([ref])).toEqual([ref]);
		expect(await loadCapabilities([ref])).toBe(true);
		expect(schemas).toHaveBeenCalledTimes(2);
	});

	it('asks a hundred at a time', async () => {
		resetStudioCatalog();
		const schemas = answerFromMock();
		const refs = Array.from({ length: SCHEMA_BATCH_MAX + 5 }, (_, i) => ({
			agentId: 'utils',
			capabilityId: `cap-${i}`
		}));
		await loadCapabilities(refs);
		expect(schemas.mock.calls.map((c) => c[0].length)).toEqual([SCHEMA_BATCH_MAX, 5]);
	});

	it('asks nothing when the whole catalog is loaded', async () => {
		resetStudioCatalog();
		await setAgentCatalog(TEST_AGENT_CATALOG);
		const schemas = answerFromMock();
		expect(await loadCapabilities([{ agentId: 'tables', capabilityId: 'anything' }])).toBe(false);
		expect(schemas).not.toHaveBeenCalled();
	});
});
