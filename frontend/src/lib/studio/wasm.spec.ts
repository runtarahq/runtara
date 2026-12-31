import { beforeAll, describe, expect, it } from 'vitest';
import type { WasmAgentInfo } from './types';
import {
	analyzeLispHorizon,
	applyLispUiEdit,
	buildReplStepContext,
	diffLispWorkflows,
	ensureWasmLoaded,
	evaluateLispExpression,
	extractLispWorkflowMetadata,
	findLispNodeAtOffset,
	formatLispWorkflow,
	getAgentFromWasm,
	getAgentsFromWasm,
	getCapabilitySchemaFromWasm,
	inspectLispHorizonPlan,
	isAgentCatalogLoaded,
	isWasmLoaded,
	normalizeLayoutSidecar,
	projectLispFlowGraph,
	pruneLispLayoutSidecar,
	scopeAtLispNode,
	setAgentCatalog,
	validateLispWorkflow
} from './wasm';

const TEST_CATALOG: WasmAgentInfo[] = [
	{
		id: 'http',
		name: 'HTTP',
		description: 'Outbound HTTP requests',
		hasSideEffects: true,
		supportsConnections: true,
		integrationIds: ['http_bearer'],
		capabilities: [
			{
				id: 'http-request',
				name: 'HTTP Request',
				inputType: 'HttpRequestInput',
				inputs: [{ name: 'url', type: 'string', required: true }],
				output: { type: 'object' },
				hasSideEffects: true,
				isIdempotent: false,
				rateLimited: true
			}
		]
	}
];

const SAMPLE_WORKFLOW = `(ns demo.studio-wasm
  (:require [runtara.core :as wf]
            [runtara.string :as str]
            [http :as http]))

(def config
  {:name "WASM Test Workflow"
   :durable true
   :inputs {:orderId {:type :string :required true}
            :url {:type :string :required true}}
   :state {:stage {:type :string}}
   :variables {:taxRate {:type :number :value 0.1}}})

(defn- format-tag [order-id]
  (str/upper-case (str/trim order-id)))

(defn run [data {:keys [variables]}]
  (let [tag (format-tag (:orderId data))
        resp ^{:id "fetch-url"} (http/http-request {:url (:url data)})
        _ ^{:id "log-order"} (wf/log :info (str "Order " tag " rate=" (:taxRate variables)))]
    {:tag tag :status (:status resp)}))
`;

describe('runtara-validation-wasm bridge (Node)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		const res = await setAgentCatalog(TEST_CATALOG);
		expect(res.success).toBe(true);
	});
	it('loads WASM lazily as a singleton and populates the agent catalog', async () => {
		expect(isWasmLoaded()).toBe(true);
		expect(isAgentCatalogLoaded()).toBe(true);

		const agents = await getAgentsFromWasm();
		expect(agents).toHaveLength(1);
		expect(agents[0].id).toBe('http');

		const httpAgent = await getAgentFromWasm('http');
		expect(httpAgent?.name).toBe('HTTP');

		const cap = await getCapabilitySchemaFromWasm('http', 'http-request');
		expect(cap?.id).toBe('http-request');
	});

	it('validates workflows, attaches nodeId to E135 diagnostics, and omits flowGraph on syntax errors', async () => {
		const ok = await validateLispWorkflow(SAMPLE_WORKFLOW);
		expect(ok.success).toBe(true);
		expect(ok.valid).toBe(true);
		if (ok.success) {
			expect(ok.workflowName).toBe('WASM Test Workflow');
			expect(ok.flowGraph?.nodes.length).toBeGreaterThan(0);
		}

		const badState = `(ns demo.bad-state
  (:require [runtara.core :as wf]))

(def config
  {:name "Bad State"
   :durable true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [_ ^{:id "bad-state"} (wf/set-state {:undeclared "x"})]
    {:ok true}))`;

		const sem = await validateLispWorkflow(badState);
		expect(sem.success).toBe(true);
		expect(sem.valid).toBe(false);
		expect(sem.diagnostics.some((d) => d.code === 'E135' && d.nodeId === 'bad-state')).toBe(true);
		if (sem.success) {
			expect(sem.flowGraph).toBeDefined();
		}

		const syn = await validateLispWorkflow('(ns demo.broken)\n(defn run [data] (wf/log :info "x"');
		expect(syn.success).toBe(true);
		expect(syn.valid).toBe(false);
		expect(syn.diagnostics.length).toBeGreaterThan(0);
		if (syn.success) {
			expect(syn.flowGraph).toBeUndefined();
		}
	});

	it('formats idempotently and projects flowGraph with includePureBindings toggle', async () => {
		const fmt1 = await formatLispWorkflow(SAMPLE_WORKFLOW);
		expect(fmt1.success).toBe(true);
		if (fmt1.success) {
			const fmt2 = await formatLispWorkflow(fmt1.formatted);
			expect(fmt2.success).toBe(true);
			if (fmt2.success) {
				expect(fmt2.formatted).toBe(fmt1.formatted);
			}
		}

		const withBindings = await projectLispFlowGraph(SAMPLE_WORKFLOW, undefined, {
			includePureBindings: true,
			includeHelpers: true
		});
		expect(withBindings.success).toBe(true);
		if (withBindings.success) {
			expect(withBindings.flowGraph.nodes.some((n) => n.id === 'tag' && n.kind === 'Binding')).toBe(
				true
			);
			const logNode = withBindings.flowGraph.nodes.find((n) => n.id === 'log-order');
			expect(logNode?.runtimeStepId).toBe('log-order');
		}

		const collapsed = await projectLispFlowGraph(SAMPLE_WORKFLOW, undefined, {
			includePureBindings: false,
			includeHelpers: true
		});
		expect(collapsed.success).toBe(true);
		if (collapsed.success) {
			expect(collapsed.flowGraph.nodes.some((n) => n.kind === 'Binding')).toBe(false);
			expect(collapsed.flowGraph.edges.some((e) => (e.collapsedBindings?.length ?? 0) > 0)).toBe(
				true
			);
		}
	});

	it('applies UiEdit mutations atomically and guards against invalid edits', async () => {
		const ok = await applyLispUiEdit(
			SAMPLE_WORKFLOW,
			{
				op: 'insertAt',
				anchor: { kind: 'afterNode', afterNodeId: 'log-order' },
				exprSource: '^{:id "wait-step"} (wf/delay 250)'
			},
			{
				schemaVersion: 1,
				nodes: {
					'log-order': { position: { x: 0, y: 0 } },
					'stale-key': { position: { x: 10, y: 10 } }
				}
			}
		);
		expect(ok.success).toBe(true);
		if (ok.success) {
			expect(ok.source).toContain('wait-step');
			expect(ok.flowGraph.nodes.some((n) => n.id === 'wait-step')).toBe(true);
		}

		const bad = await applyLispUiEdit(SAMPLE_WORKFLOW, {
			op: 'deleteNode',
			nodeId: 'nonexistent-node-id'
		});
		expect(bad.success).toBe(false);
		expect('source' in bad).toBe(false);
		expect('flowGraph' in bad).toBe(false);
	});

	it('finds nodes at offset, builds REPL step context, evaluates pure expressions, prunes sidecar via layout, and extracts metadata', async () => {
		const offset = SAMPLE_WORKFLOW.indexOf('(format-tag');
		const found = await findLispNodeAtOffset(SAMPLE_WORKFLOW, offset, {
			includePureBindings: true
		});
		expect(found.success).toBe(true);
		if (found.success) {
			expect(found.nodeId).toBe('tag');
			expect(found.span?.start).toBeLessThanOrEqual(offset);
		}

		const replCtx = await buildReplStepContext(SAMPLE_WORKFLOW, 'log-order');
		expect(replCtx.success).toBe(true);
		if (replCtx.success) {
			expect(replCtx.helpers.some((h) => h.includes('format-tag'))).toBe(true);
			expect(replCtx.inScopeBindings.some((b) => b.name === 'tag')).toBe(true);
			expect(replCtx.stateSchema.stage).toBe('string');
			expect(replCtx.variables.taxRate).toBe(0.1);
		}

		const formEval = await evaluateLispExpression('(= (:role form) "admin")', {
			form: { role: 'admin' }
		});
		expect(formEval).toEqual({ success: true, value: true });

		const wfEval = await evaluateLispExpression('(* (:amount data) (:taxRate variables))', {
			data: { amount: 200 },
			variables: { taxRate: 0.1 }
		});
		expect(wfEval).toEqual({ success: true, value: 20 });

		const pruned = await pruneLispLayoutSidecar(SAMPLE_WORKFLOW, {
			schemaVersion: 1,
			nodes: {
				'log-order': { collapsed: false },
				'orphaned-node': { collapsed: true }
			}
		});
		expect(pruned.success).toBe(true);
		if (pruned.success) {
			expect(pruned.layout.nodes['log-order']).toBeDefined();
			expect(pruned.layout.nodes['orphaned-node']).toBeUndefined();
		}

		const meta = await extractLispWorkflowMetadata(SAMPLE_WORKFLOW);
		expect(meta.success).toBe(true);
		if (meta.success) {
			expect(meta.metadata.name).toBe('WASM Test Workflow');
			expect(meta.metadata.requiredAgents).toEqual(['http']);
			expect(meta.metadata.inputKeys).toEqual(['orderId', 'url']);
			expect(meta.metadata.stateKeys).toEqual(['stage']);
			expect(meta.metadata.variableKeys).toEqual(['taxRate']);
		}
	});

	it('normalizeLayoutSidecar omits non-finite viewport values and preserves finite ones', () => {
		const withNaN = normalizeLayoutSidecar({
			schemaVersion: 1,
			viewport: { x: Number.NaN, y: 10, zoom: 1 },
			nodes: {}
		});
		expect(withNaN.viewport).toBeUndefined();

		const withInfinity = normalizeLayoutSidecar({
			schemaVersion: 1,
			viewport: { x: 0, y: Number.POSITIVE_INFINITY, zoom: 1 },
			nodes: {}
		});
		expect(withInfinity.viewport).toBeUndefined();

		const withNegInfZoom = normalizeLayoutSidecar({
			schemaVersion: 1,
			viewport: { x: 0, y: 0, zoom: Number.NEGATIVE_INFINITY },
			nodes: {}
		});
		expect(withNegInfZoom.viewport).toBeUndefined();

		const valid = normalizeLayoutSidecar({
			schemaVersion: 1,
			viewport: { x: -20, y: 40, zoom: 1.25 },
			nodes: {}
		});
		expect(valid.viewport).toEqual({ x: -20, y: 40, zoom: 1.25 });
	});

	it('normalizeLayoutSidecar drops the legacy sticky `notes` the DSL no longer accepts', async () => {
		const legacy = normalizeLayoutSidecar({
			schemaVersion: 1,
			nodes: { 'log-order': { collapsed: true } },
			notes: [{ id: 'n1', text: 'Old sticky note' }]
		} as never);
		expect('notes' in legacy).toBe(false);
		const pruned = await pruneLispLayoutSidecar(SAMPLE_WORKFLOW, legacy);
		expect(pruned.success).toBe(true);
	});

	it('writes and removes the four record settings through updateWorkflowConfig (spec 16)', async () => {
		const on = await applyLispUiEdit(SAMPLE_WORKFLOW, {
			op: 'updateWorkflowConfig',
			labelConcurrency: 'queue',
			labelRequired: true,
			carryStateForward: true,
			keepLatestPerLabel: true
		});
		expect(on.success).toBe(true);
		if (!on.success) return;
		expect(on.source).toContain(':label-concurrency :queue');
		expect(on.source).toContain(':label-required true');
		expect(on.source).toContain(':carry-state-forward true');
		expect(on.source).toContain(':keep-latest-per-label true');
		expect(on.flowGraph.config).toMatchObject({
			labelConcurrency: 'queue',
			labelRequired: true,
			carryStateForward: true,
			keepLatestPerLabel: true
		});

		// Back to the defaults: each key leaves the source.
		const off = await applyLispUiEdit(on.source, {
			op: 'updateWorkflowConfig',
			labelConcurrency: null,
			labelRequired: null,
			carryStateForward: null,
			keepLatestPerLabel: null
		});
		expect(off.success).toBe(true);
		if (!off.success) return;
		expect(off.source).not.toMatch(/label-concurrency|label-required|carry-state|keep-latest/);
		expect(off.flowGraph.config.labelConcurrency).toBeUndefined();
	});

	it('queries typed scope_at, inspects HorizonPlan + SnapshotBudget, and diffs workflow upgrades in browser WASM', async () => {
		const scoped = await scopeAtLispNode(SAMPLE_WORKFLOW, 'log-order');
		expect(scoped.success).toBe(true);
		if (scoped.success) {
			expect(scoped.scope.found).toBe(true);
			expect(scoped.scope.bindings.some((b) => b.name === 'tag' && b.type.type === 'string')).toBe(
				true
			);
			expect(scoped.scope.variables.taxRate?.type).toBe('number');
		}

		const nestedSource = `(ns workflow.nested
  (:require [runtara.core :as wf]))
(def config {:name "Nested"})
(defn run [data]
  ^{:id "outer"}
  (mapv (fn [x]
          ^{:id "inner"}
          (mapv (fn [y] (wf/log :info "item")) (:ys data)))
        (:xs data)))`;
		const planRes = await inspectLispHorizonPlan(nestedSource);
		expect(planRes.success).toBe(true);
		if (planRes.success) {
			expect(planRes.plan.budget.maxLiveBuffers).toBe(2);
			expect(planRes.plan.diagnostics.some((d) => d.code === 'W108')).toBe(true);
		}

		const horizonLint = await analyzeLispHorizon(nestedSource);
		expect(horizonLint.success).toBe(true);

		const v2PureChange = SAMPLE_WORKFLOW.replace(':tag tag', ':tag tag :extra 1');
		const diffRes = await diffLispWorkflows(SAMPLE_WORKFLOW, v2PureChange);
		expect(diffRes.success).toBe(true);
		if (diffRes.success) {
			expect(['fast-restore', 'safe-replay']).toContain(diffRes.report.compatibility);
		}
	});
});
