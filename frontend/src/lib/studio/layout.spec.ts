import { beforeAll, describe, expect, it } from 'vitest';
import {
	CARD_WIDTH,
	getAbsoluteNodeRects,
	layoutFlowGraph,
	NOTE_GAP,
	noteCardId,
	ownerNodeId
} from './layout';
import type { FlowGraphView, FlowNode, FlowNodeDetail, FlowNodeKind } from './types';
import { ensureWasmLoadedSyncInNode, projectLispFlowGraphSync } from './wasm';

const SMOKE_SOURCE = `(ns spec.smoke
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "Smoke Layout"
   :durable true
   :inputs {:orderId {:type :string :required true}
            :amount {:type :number :required true}}
   :state {:stage {:type :string}}
   :variables {:taxRate {:type :number :value 0.1}}})

(defn- format-tag [order-id]
  (str/upper-case (str/trim order-id)))

(defn run [data {:keys [variables]}]
  (let [tag (format-tag (:orderId data))
        tax (* (:amount data) (:taxRate variables))
        total (+ (:amount data) tax)
        _ ^{:id "log-total"} (wf/log :info (str "Order " tag " total=" total))
        _ ^{:id "mark-processed"} (wf/set-state {:stage "processed"})
        st (wf/get-state)]
    (if (>= total 100)
      {:tag tag :tier "high" :total total :stage (:stage st)}
      {:tag tag :tier "std" :total total :stage (:stage st)})))
`;

const CONTAINERS_SOURCE = `(ns spec.containers
  (:require [runtara.core :as wf]))

(def config
  {:name "Containers Layout"
   :durable true
   :inputs {:mode {:type :string :required true}
            :amount {:type :number :required true}
            :items {:type :array :required true}}})

(defn run [data]
  (let [tier (cond
               (>= (:amount data) 1000) "enterprise"
               (>= (:amount data) 100) "pro"
               :else "starter")
        par (let [branchA (future (do ^{:id "par-log-a"} (wf/log :info "Parallel A") {:a 1})) branchB (future (do ^{:id "par-delay-b"} (wf/delay 100) {:b 2}))] {:branchA @branchA :branchB @branchB})
        split-res ^{:id "split-items"} (map-indexed (fn [idx item] (do ^{:id "split-log"} (wf/log :info (str "Split " idx)) {:item item :idx idx})) (:items data))
        while-res ^{:id "poll-loop"} (loop [prev nil idx 0] (if (and (< idx 3) (< idx 2)) (recur (do ^{:id "while-delay"} (wf/delay 50) {:iter idx}) (inc idx)) prev))
        try-res (try
                  (fn []
                    ^{:id "try-log"} (wf/log :info "Inside try")
                    {:ok true})
                  (fn [err]
                    (cond
                      (= (:category err) "transient")
                      (do
                        ^{:id "catch-transient"} (wf/log :warning "Transient")
                        {:ok false})
                      :else
                      (fail {:category :permanent
                                :code "FATAL"
                                :message "Fatal"
                                :id "catch-fatal"}))))
        sig ^{:id "approval-gate"
               :on-wait (fn [signal]
                          ^{:id "on-wait-log"} (wf/log :info (str "Wait " signal)))} (wf/wait-for-signal
              {:timeout-ms 60000})]
    (case (:mode data)
      "fast" (if (= tier "enterprise")
               {:mode "fast" :tier tier :par par :split split-res :while while-res :try try-res :sig sig}
               {:mode "fast-std"})
      "abort" (fail {:category :permanent :code "ABORT" :message "Abort" :id "abort-fail"})
      {:mode "default"})))
`;

const PURE_SELF_EDGE_SOURCE = `(ns spec.pure-self-edges
  (:require [runtara.core :as wf]))

(def config
  {:name "Pure Self Edges"
   :durable true
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [par (let [pureA (future (let [a1 1
                              a2 (+ a1 2)]
                          {:a a2})) stepB (future (do ^{:id "par-step-b"} (wf/log :info "B") {:b 1}))] {:pureA @pureA :stepB @stepB})
        sp ^{:id "pure-split"} (map-indexed (fn [idx item] (let [x (+ idx 1)
                     y (* x 2)
                     _ ^{:id "split-step"} (wf/log :info "item")]
                 {:item item :y y})) (:items data))
        wh ^{:id "pure-while"} (loop [prev nil idx 0] (if (and (< idx 2) (< idx 1)) (recur (let [next-v (+ idx 10)
                 _ ^{:id "while-step"} (wf/delay 10)]
                 {:v next-v}) (inc idx)) prev))
        tr (try
             (fn []
               (let [t1 42]
                 {:t t1}))
             (fn [err]
               (cond
                 (= (:category err) "transient")
                 (let [r1 "recovered"]
                   {:r r1})
                 :else
                 (let [r2 "fallback"]
                   {:r r2}))))
        sig ^{:id "pure-wait"
               :on-wait (fn [signal]
                          (let [msg (str "waiting " signal)]
                            {:msg msg}))} (wf/wait-for-signal
              {})]
    {:par par :sp sp :wh wh :tr tr :sig sig}))
`;

const DEEP_NESTING_SOURCE = `(ns spec.deep-nesting
  (:require [runtara.core :as wf]))

(def config
  {:name "Deep Nesting"
   :durable true
   :inputs {:flag {:type :boolean} :items {:type :array}}})

(defn run [data]
  (try
    (fn []
      ^{:id "outer-split"} (map-indexed (fn [idx item] (if (:flag data)
            ^{:id "deep-true-log"} (wf/log :info "True branch")
            ^{:id "deep-false-delay"} (wf/delay 25))) (:items data)))
    (fn [err]
      ^{:id "outer-catch-log"} (wf/log :error "Caught"))))
`;

const TERMINAL_FAIL_SOURCE = `(ns spec.terminal-fail
  (:require [runtara.core :as wf]))

(def config {:name "Terminal Fail"})

(defn run [data]
  (fail {:category :permanent :code "BOOM" :message "Stopped" :name "Stop the run"}))
`;

function projectMustSucceed(
	source: string,
	options: { includePureBindings: boolean; includeHelpers?: boolean } = {
		includePureBindings: true,
		includeHelpers: true
	},
	sidecar?: Parameters<typeof projectLispFlowGraphSync>[1]
): FlowGraphView {
	const res = projectLispFlowGraphSync(source, sidecar, options);
	expect(res.success).toBe(true);
	if (!res.success || !res.flowGraph) {
		throw new Error(res.success ? 'Missing flowGraph' : res.error);
	}
	return res.flowGraph;
}

function assertLayoutInvariants(view: FlowGraphView, result: ReturnType<typeof layoutFlowGraph>) {
	const rects = getAbsoluteNodeRects(result.nodes);
	const nodeById = new Map(result.nodes.map((n) => [n.id, n]));
	const indexById = new Map(result.nodes.map((n, idx) => [n.id, idx]));

	// 1. Parent-before-child ordering & strict container containment
	for (const node of result.nodes) {
		const rect = rects.get(node.id);
		expect(rect).toBeDefined();
		expect(rect!.width).toBeGreaterThan(0);
		expect(rect!.height).toBeGreaterThan(0);

		if (node.parentId) {
			const parentIdx = indexById.get(node.parentId);
			const childIdx = indexById.get(node.id);
			expect(parentIdx).toBeDefined();
			expect(childIdx).toBeDefined();
			expect(parentIdx!).toBeLessThan(childIdx!);

			const parent = nodeById.get(node.parentId);
			expect(parent?.type).toBe('containerBox');

			const parentRect = rects.get(node.parentId)!;
			expect(rect!.x).toBeGreaterThanOrEqual(parentRect.x);
			expect(rect!.y).toBeGreaterThanOrEqual(parentRect.y);
			expect(rect!.x + rect!.width).toBeLessThanOrEqual(parentRect.x + parentRect.width + 0.01);
			expect(rect!.y + rect!.height).toBeLessThanOrEqual(parentRect.y + parentRect.height + 0.01);
		}
	}

	// 2. Zero pairwise overlaps among all non-container nodes
	const leafNodes = result.nodes.filter((n) => n.type !== 'containerBox');
	for (let i = 0; i < leafNodes.length; i++) {
		for (let j = i + 1; j < leafNodes.length; j++) {
			const a = rects.get(leafNodes[i].id)!;
			const b = rects.get(leafNodes[j].id)!;
			const separated =
				a.x + a.width <= b.x + 0.5 ||
				b.x + b.width <= a.x + 0.5 ||
				a.y + a.height <= b.y + 0.5 ||
				b.y + b.height <= a.y + 0.5;
			expect(
				separated,
				`Expected non-overlap between ${leafNodes[i].id} ${JSON.stringify(a)} and ${leafNodes[j].id} ${JSON.stringify(b)}`
			).toBe(true);
		}
	}

	// 3. Zero pairwise overlaps among sibling container nodes
	const containers = result.nodes.filter((n) => n.type === 'containerBox');
	for (let i = 0; i < containers.length; i++) {
		for (let j = i + 1; j < containers.length; j++) {
			if (containers[i].parentId !== containers[j].parentId) continue;
			const a = rects.get(containers[i].id)!;
			const b = rects.get(containers[j].id)!;
			const separated =
				a.x + a.width <= b.x + 0.5 ||
				b.x + b.width <= a.x + 0.5 ||
				a.y + a.height <= b.y + 0.5 ||
				b.y + b.height <= a.y + 0.5;
			expect(
				separated,
				`Expected sibling container separation between ${containers[i].id} and ${containers[j].id}`
			).toBe(true);
		}
	}

	// 4. Every emitted edge references existing source/target nodes
	for (const edge of result.edges) {
		expect(nodeById.has(edge.source), `Missing edge source ${edge.source}`).toBe(true);
		expect(nodeById.has(edge.target), `Missing edge target ${edge.target}`).toBe(true);
	}

	// 5. No orphaned control edges reference hidden collapsed nodes
	const collapsedIds = new Set(view.nodes.filter((n) => n.collapsed).map((n) => n.id));
	for (const node of result.nodes) {
		if (node.data.flowNode?.parentId) {
			expect(collapsedIds.has(node.data.flowNode.parentId)).toBe(false);
		}
	}
}

describe('layoutFlowGraph (deterministic bottom-up tree-box layout)', () => {
	beforeAll(() => {
		expect(ensureWasmLoadedSyncInNode()).toBe(true);
	});

	it('is deterministic and pure (never mutates input FlowGraphView)', () => {
		const view = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: true });
		const snapshot = structuredClone(view);

		const first = layoutFlowGraph(view);
		const second = layoutFlowGraph(view);

		expect(view).toEqual(snapshot);
		expect(first).toEqual(second);
	});

	it('maps all 20 FlowNodeKind values to expected StudioNodeType and fixed dimensions', () => {
		const span = { start: 0, end: 1, startLine: 1, startCol: 1, endLine: 1, endCol: 2 };
		const makeDetail = (kind: FlowNodeKind): FlowNodeDetail => {
			switch (kind) {
				case 'Start':
					return { kind: 'start', dataParam: 'data' };
				case 'Finish':
					return { kind: 'finish', returnExpr: '{:ok true}' };
				case 'Binding':
					return { kind: 'binding', pattern: 'x', exprSource: '1', isPure: true };
				case 'Agent':
					return { kind: 'agent', agentId: 'http', capabilityId: 'get', breakpoint: false };
				case 'EmbedWorkflow':
					return {
						kind: 'embedWorkflow',
						childWorkflowId: 'wf-child',
						childVersion: '1',
						breakpoint: false
					};
				case 'Delay':
					return { kind: 'delay', durationMs: '100', breakpoint: false };
				case 'WaitForSignal':
					return { kind: 'waitForSignal', breakpoint: false };
				case 'WaitForInstances':
					return {
						kind: 'waitForInstances',
						instanceIds: 'ids',
						mode: 'all',
						breakpoint: false
					};
				case 'SetState':
					return { kind: 'setState', values: { k: '1' }, breakpoint: false };
				case 'GetState':
					return { kind: 'getState', breakpoint: false };
				case 'Log':
					return { kind: 'log', level: 'info', message: 'hi', breakpoint: false };
				case 'Error':
					return {
						kind: 'error',
						category: 'permanent',
						code: 'E',
						message: 'err',
						breakpoint: false
					};
				case 'If':
					return { kind: 'if', condExpr: 'true', hasElse: true };
				case 'Cond':
					return { kind: 'cond', arms: [{ testExpr: 'true' }], hasElse: true };
				case 'Case':
					return { kind: 'case', scrutineeExpr: 'x', arms: [{ matchValue: 'a' }], hasElse: true };
				case 'Parallel':
					return { kind: 'parallel', branches: [{ name: 'a', isPure: false }] };
				case 'Split':
					return {
						kind: 'split',
						syntax: 'mapv',
						itemVar: 'item',
						collectionExpr: 'items',
						breakpoint: false
					};
				case 'Loop':
					return {
						kind: 'loop',
						bindings: [{ pattern: 'prev', initExpr: 'nil' }],
						breakpoint: false
					};
				case 'Try':
					return { kind: 'try', errorVar: 'err', catchArms: [], hasElse: true };
				case 'Merge':
					return { kind: 'merge', branchOwnerId: 'if-1' };
			}
		};

		const allKinds: FlowNodeKind[] = [
			'Start',
			'Finish',
			'Binding',
			'Agent',
			'EmbedWorkflow',
			'Delay',
			'WaitForSignal',
			'WaitForInstances',
			'SetState',
			'GetState',
			'Log',
			'Error',
			'If',
			'Cond',
			'Case',
			'Parallel',
			'Split',
			'Loop',
			'Try',
			'Merge'
		];

		const nodes: FlowNode[] = allKinds.map((kind) => ({
			id: `n-${kind}`,
			kind,
			label: kind,
			span,
			isContainer: kind === 'Parallel' || kind === 'Split' || kind === 'Loop' || kind === 'Try',
			detail: makeDetail(kind)
		}));

		// Also include a WaitForSignal :on-wait container
		nodes.push({
			id: 'wait-container',
			kind: 'WaitForSignal',
			label: 'Wait',
			span,
			isContainer: true,
			detail: { kind: 'waitForSignal', onWaitSignalVar: 'sig', breakpoint: false }
		});

		const view: FlowGraphView = {
			workflowName: 'All Kinds',
			config: { rateLimitBudgetMs: 0 },
			nodes,
			edges: []
		};

		const result = layoutFlowGraph(view);
		const byId = new Map(result.nodes.map((n) => [n.id, n]));

		expect(byId.get('n-Start')).toMatchObject({ type: 'startFinish', width: 280, height: 42 });
		expect(byId.get('n-Finish')).toMatchObject({ type: 'startFinish', width: 280, height: 42 });
		expect(byId.get('n-Binding')).toMatchObject({ type: 'bindingChip', width: 280, height: 36 });
		expect(byId.get('n-Agent')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-EmbedWorkflow')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-Delay')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-WaitForSignal')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('wait-container')?.type).toBe('containerBox');
		expect(byId.get('n-WaitForInstances')).toMatchObject({
			type: 'stepCard',
			width: 280,
			height: 76
		});
		expect(byId.get('n-SetState')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-GetState')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-Log')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-Error')).toMatchObject({ type: 'stepCard', width: 280, height: 76 });
		expect(byId.get('n-If')).toMatchObject({ type: 'branchHeader', width: 280, height: 54 });
		expect(byId.get('n-Cond')).toMatchObject({ type: 'branchHeader', width: 280, height: 54 });
		expect(byId.get('n-Case')).toMatchObject({ type: 'branchHeader', width: 280, height: 54 });
		expect(byId.get('n-Merge')).toMatchObject({ type: 'merge', width: 14, height: 14 });
		expect(byId.get('n-Parallel')?.type).toBe('containerBox');
		expect(byId.get('n-Split')?.type).toBe('containerBox');
		expect(byId.get('n-Loop')?.type).toBe('containerBox');
		expect(byId.get('n-Try')?.type).toBe('containerBox');
	});

	it('maintains binding gaps, distinct direct-to-merge routeViaX lanes, and zero overlaps on smoke workflow', () => {
		const viewOn = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: true });
		const resOn = layoutFlowGraph(viewOn);
		assertLayoutInvariants(viewOn, resOn);

		const rects = getAbsoluteNodeRects(resOn.nodes);
		const tagRect = rects.get('tag')!;
		const taxRect = rects.get('tax')!;
		const logRect = rects.get('log-total')!;
		const markRect = rects.get('mark-processed')!;

		expect(taxRect.y - (tagRect.y + tagRect.height)).toBe(32);
		expect(markRect.y - (logRect.y + logRect.height)).toBe(44);

		// Two direct-to-merge edges from `if` header have separated routeViaX lanes
		const branchEdges = resOn.edges.filter(
			(e) => e.data?.kind === 'control' && e.data.routeViaX !== undefined
		);
		expect(branchEdges.length).toBeGreaterThanOrEqual(2);
		const routeXs = branchEdges.map((e) =>
			e.data?.kind === 'control' ? e.data.routeViaX : undefined
		);
		expect(new Set(routeXs).size).toBe(2);

		// Toggle bindings OFF: Binding chips disappear, collapsedBindings preserved on edge
		const viewOff = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: false });
		const resOff = layoutFlowGraph(viewOff);
		assertLayoutInvariants(viewOff, resOff);
		expect(resOff.nodes.filter((n) => n.type === 'bindingChip')).toHaveLength(0);
		const collapsedEdge = resOff.edges.find(
			(e) => e.data?.kind === 'control' && e.data.collapsedBindings.length > 0
		);
		expect(collapsedEdge).toBeDefined();
	});

	it('lays out Parallel, Split, Loop, Try, WaitForSignal :on-wait, Cond, and nested Case/If with zero overlaps', () => {
		for (const includePureBindings of [true, false]) {
			const view = projectMustSucceed(CONTAINERS_SOURCE, { includePureBindings });
			const res = layoutFlowGraph(view);
			assertLayoutInvariants(view, res);

			const parallel = res.nodes.find((n) => n.data.flowNode?.kind === 'Parallel');
			expect(parallel?.data.slotHandles?.map((s) => s.slot)).toEqual([
				'branch:branchA',
				'branch:branchB'
			]);

			const tryNode = res.nodes.find((n) => n.data.flowNode?.kind === 'Try');
			expect(tryNode?.data.slotHandles?.some((s) => s.slot === 'body')).toBe(true);
			expect(tryNode?.data.slotHandles?.some((s) => s.slot === 'catch:0')).toBe(true);
			expect(tryNode?.data.slotHandles?.some((s) => s.slot === 'catch:else')).toBe(true);
		}
	});

	it('skips BranchHeader when resolving visual parentId for deeply nested containers', () => {
		const view = projectMustSucceed(DEEP_NESTING_SOURCE, { includePureBindings: false });
		const res = layoutFlowGraph(view);
		assertLayoutInvariants(view, res);

		const byId = new Map(res.nodes.map((n) => [n.id, n]));
		const outerSplit = byId.get('outer-split')!;
		const trueLog = byId.get('deep-true-log')!;
		const falseDelay = byId.get('deep-false-delay')!;

		expect(outerSplit.type).toBe('containerBox');
		// If has isContainer: false, so visual parentId must skip If and point to outer-split
		expect(trueLog.parentId).toBe('outer-split');
		expect(falseDelay.parentId).toBe('outer-split');
	});

	it('omits descendants and remaps DataFlowEdges when containers are collapsed', () => {
		const sidecar = {
			schemaVersion: 1,
			nodes: {
				'split-items': { collapsed: true },
				'poll-loop': { collapsed: true },
				'approval-gate': { collapsed: true }
			}
		};
		const view = projectMustSucceed(
			CONTAINERS_SOURCE,
			{ includePureBindings: true, includeHelpers: true },
			sidecar
		);
		const res = layoutFlowGraph(view);
		assertLayoutInvariants(view, res);

		const byId = new Map(res.nodes.map((n) => [n.id, n]));
		expect(byId.get('split-items')).toMatchObject({
			type: 'containerBox',
			width: 280,
			height: 72
		});
		expect(byId.get('split-items')?.data.collapsedStepCount).toBe(1);
		expect(byId.has('split-log')).toBe(false);
		expect(byId.has('while-delay')).toBe(false);
		expect(byId.has('on-wait-log')).toBe(false);

		// Remap check with synthetic data-flow edges crossing collapsed split-items
		const viewWithDf: FlowGraphView = {
			...view,
			dataFlowEdges: [
				{
					id: 'df-into',
					fromNodeId: 'start',
					toNodeId: 'split-log',
					binding: 'items',
					kind: 'workflowInput'
				},
				{
					id: 'df-out',
					fromNodeId: 'split-log',
					toNodeId: 'finish',
					binding: 'split-res',
					kind: 'binding'
				},
				{
					id: 'df-intra',
					fromNodeId: 'split-log',
					toNodeId: 'split-log',
					binding: 'item',
					kind: 'scopeVar'
				}
			]
		};
		const resWithDf = layoutFlowGraph(viewWithDf);
		const dfEdges = resWithDf.edges.filter((e) => e.data?.kind === 'dataflow');
		expect(dfEdges).toHaveLength(2);
		expect(dfEdges.some((e) => e.source === 'start' && e.target === 'split-items')).toBe(true);
		expect(dfEdges.some((e) => e.source === 'split-items' && e.target === 'finish')).toBe(true);
	});

	it('routes from === to === containerId self-edges across slot handles when pure bindings are hidden', () => {
		const view = projectMustSucceed(PURE_SELF_EDGE_SOURCE, { includePureBindings: false });
		const res = layoutFlowGraph(view);
		assertLayoutInvariants(view, res);

		const selfEdges = res.edges.filter(
			(e) => e.data?.kind === 'control' && e.data.isSelfEdge === true
		);
		// A `try` with no step in it is plain code since runtara 14.0.1, so it draws no slots:
		// the self-edges are the pure branch of the futures and the wait's `:on-wait`.
		expect(selfEdges.map((e) => `${e.source} ${e.sourceHandle}`).sort()).toEqual([
			'par slot-out:branch:pureA',
			'pure-wait slot-out:on-wait'
		]);

		for (const edge of selfEdges) {
			expect(edge.source).toBe(edge.target);
			expect(edge.sourceHandle).toMatch(/^slot-out:/);
			expect(edge.targetHandle).toMatch(/^slot-join:/);
			if (edge.data?.kind === 'control') {
				expect(edge.data.collapsedBindings.length).toBeGreaterThan(0);
				expect(edge.data.insertAnchor?.kind).toBe('intoSlot');
			}
			const container = res.nodes.find((n) => n.id === edge.source);
			const slotName = edge.sourceHandle!.replace('slot-out:', '');
			const slotLayout = container?.data.slotHandles?.find((s) => s.slot === slotName);
			expect(slotLayout).toBeDefined();
			expect(slotLayout!.hasSelfEdge).toBe(true);
			expect(slotLayout!.bottomY - slotLayout!.topY).toBeGreaterThanOrEqual(76);
		}

		const parNode = res.nodes.find((n) => n.data.flowNode?.kind === 'Parallel');
		const stepBSlot = parNode?.data.slotHandles?.find((s) => s.slot === 'branch:stepB');
		expect(stepBSlot?.hasSelfEdge).toBe(false);

		// Collapsing a container with a self-edge omits that self-edge
		const collapsedView = projectMustSucceed(
			PURE_SELF_EDGE_SOURCE,
			{ includePureBindings: false },
			{ schemaVersion: 1, nodes: { par: { collapsed: true } } }
		);
		const collapsedRes = layoutFlowGraph(collapsedView);
		assertLayoutInvariants(collapsedView, collapsedRes);
		expect(collapsedRes.edges.some((e) => e.source === 'par' && e.target === 'par')).toBe(false);
	});

	it('lays out terminal fail workflow cleanly even when Finish has zero incoming edges', () => {
		const view = projectMustSucceed(TERMINAL_FAIL_SOURCE, { includePureBindings: true });
		const res = layoutFlowGraph(view);
		assertLayoutInvariants(view, res);

		expect(res.nodes.some((n) => n.id === 'start')).toBe(true);
		expect(res.nodes.some((n) => n.id === 'finish')).toBe(true);
		// A `fail` is no run step: its card is labelled with the error's `:name` and has no run id.
		const fail = res.nodes.find((n) => n.data.flowNode?.kind === 'Error')?.data.flowNode;
		expect(fail?.label).toBe('Stop the run');
		expect(fail?.runtimeStepId).toBe('fail-1');
	});

	it('terminates cleanly on cyclic parentId graphs without hanging', () => {
		const span = { start: 0, end: 1, startLine: 1, startCol: 1, endLine: 1, endCol: 2 };
		const cyclicView: FlowGraphView = {
			workflowName: 'Cyclic Parent Guard',
			config: { rateLimitBudgetMs: 0 },
			nodes: [
				{
					id: 'start',
					kind: 'Start',
					label: 'Start',
					span,
					detail: { kind: 'start', dataParam: 'data' }
				},
				{
					id: 'if-owner',
					kind: 'If',
					label: 'If',
					span,
					detail: { kind: 'if', condExpr: 'true', hasElse: true }
				},
				{
					id: 'merge-1',
					kind: 'Merge',
					label: 'Merge',
					span,
					detail: { kind: 'merge', branchOwnerId: 'if-owner' }
				},
				{
					id: 'cyc-a',
					kind: 'Split',
					label: 'Cyclic A',
					span,
					parentId: 'cyc-b',
					slot: 'body',
					isContainer: true,
					collapsed: true,
					detail: {
						kind: 'split',
						syntax: 'mapv',
						itemVar: 'x',
						collectionExpr: 'xs',
						breakpoint: false
					}
				},
				{
					id: 'cyc-b',
					kind: 'Try',
					label: 'Cyclic B',
					span,
					parentId: 'cyc-a',
					slot: 'body',
					isContainer: true,
					detail: { kind: 'try', errorVar: 'err', catchArms: [], hasElse: false }
				},
				{
					id: 'finish',
					kind: 'Finish',
					label: 'Output',
					span,
					detail: { kind: 'finish', returnExpr: 'nil' }
				}
			],
			edges: [
				{ id: 'e1', from: 'start', to: 'if-owner', kind: 'next', collapsedBindings: [] },
				{ id: 'e2', from: 'cyc-a', to: 'cyc-b', kind: 'join', collapsedBindings: [] },
				{ id: 'e3', from: 'cyc-a', to: 'merge-1', kind: 'next', collapsedBindings: [] },
				{ id: 'e4', from: 'merge-1', to: 'finish', kind: 'next', collapsedBindings: [] }
			],
			dataFlowEdges: [
				{
					id: 'df-cyc',
					fromNodeId: 'start',
					toNodeId: 'cyc-a',
					binding: 'xs',
					kind: 'workflowInput'
				}
			]
		};

		const res = layoutFlowGraph(cyclicView);
		const rects = getAbsoluteNodeRects(res.nodes);
		expect(res.nodes.some((n) => n.id === 'start')).toBe(true);
		expect(res.nodes.some((n) => n.id === 'finish')).toBe(true);
		expect(rects.get('start')).toBeDefined();
	});

	it('reserves entry/exit edge clearances and header separation for populated container slots', () => {
		for (const includePureBindings of [false, true]) {
			const view = projectMustSucceed(CONTAINERS_SOURCE, { includePureBindings });
			const res = layoutFlowGraph(view);
			assertLayoutInvariants(view, res);

			const rects = getAbsoluteNodeRects(res.nodes);
			const containers = res.nodes.filter(
				(n) => n.type === 'containerBox' && !n.data.flowNode?.collapsed
			);
			expect(containers.length).toBeGreaterThanOrEqual(5);

			for (const container of containers) {
				const cRect = rects.get(container.id)!;
				const kind = container.data.flowNode!.kind;
				const slotHandles = container.data.slotHandles ?? [];

				for (const slot of slotHandles) {
					if (slot.isEmpty) continue;

					// Header bottom in container-relative coordinates:
					// Split/Loop use containerHeaderHeight (44); Parallel/Try/WaitForSignal use slotHeader bottom (frameY + 28).
					const headerBottomRel =
						kind === 'Split' || kind === 'Loop' ? 44 : (slot.frameY ?? 0) + 28;
					expect(
						slot.topY,
						`${container.id}:${slot.slot} topY should clear header`
					).toBeGreaterThanOrEqual(headerBottomRel);

					const directChildren = res.nodes.filter(
						(n) =>
							n.parentId === container.id &&
							n.data.flowNode?.slot === slot.slot &&
							n.type !== 'containerBox'
					);
					const childRects = directChildren.map((n) => rects.get(n.id)!);
					expect(childRects.length).toBeGreaterThan(0);

					const minChildRelY = Math.min(...childRects.map((r) => r.y - cRect.y));
					const maxChildBottomRelY = Math.max(...childRects.map((r) => r.y + r.height - cRect.y));

					expect(
						minChildRelY - slot.topY,
						`${container.id}:${slot.slot} entry clearance`
					).toBeGreaterThanOrEqual(48);
					expect(
						slot.bottomY - maxChildBottomRelY,
						`${container.id}:${slot.slot} exit clearance`
					).toBeGreaterThanOrEqual(40);
				}
			}
		}

		// When a labeled container slot starts with pure bindings before an effectful step and
		// showBindings is false, top clearance expands to accommodate label + "+N transforms" + "+".
		const leadingBindingsSource = `(ns spec.leading-bindings
  (:require [runtara.core :as wf]))
(def config {:name "Leading Bindings"})
(defn run [data]
  (let [branchA (future (let [a1 1
                      _ ^{:id "lb-a"} (wf/log :info (str a1))]
                  {:a a1})) branchB (future (do ^{:id "lb-b"} (wf/delay 10) {:b 2}))] {:branchA @branchA :branchB @branchB}))`;
		const lbView = projectMustSucceed(leadingBindingsSource, { includePureBindings: false });
		const lbRes = layoutFlowGraph(lbView);
		assertLayoutInvariants(lbView, lbRes);
		const lbRects = getAbsoluteNodeRects(lbRes.nodes);
		const parNode = lbRes.nodes.find((n) => n.data.flowNode?.kind === 'Parallel')!;
		const parRect = lbRects.get(parNode.id)!;
		const branchA = parNode.data.slotHandles!.find((s) => s.slot === 'branch:branchA')!;
		const childA = lbRects.get('lb-a')!;
		expect(childA.y - parRect.y - branchA.topY).toBeGreaterThanOrEqual(80);
	});

	it('expands branch entry, merge, and direct-to-merge clearances for If, Cond, and Case with leading/trailing pure bindings', () => {
		const branchBindingsSource = `(ns spec.branch-bindings
  (:require [runtara.core :as wf]))

(def config
  {:name "Branch Bindings Clearance"
   :inputs {:amount {:type :number :required true}
            :mode {:type :string :required true}}})

(defn run [data]
  (let [if-res (if (>= (:amount data) 100)
                 (let [discount 20
                       _ ^{:id "if-then-log"} (wf/log :info (str "High " discount))
                       final-amt (- (:amount data) discount)]
                   {:amt final-amt})
                 (let [fee 5
                       _ ^{:id "if-else-log"} (wf/log :info (str "Std " fee))]
                   {:amt (+ (:amount data) fee)}))
        cond-res (cond
                   (>= (:amount data) 1000)
                   (let [vip-tag "vip"
                         _ ^{:id "cond-vip-log"} (wf/log :info vip-tag)
                         vip-score 10]
                     {:tier vip-tag :score vip-score})
                   (>= (:amount data) 100)
                   (let [pro-tag "pro"
                         _ ^{:id "cond-pro-log"} (wf/log :info pro-tag)]
                     {:tier pro-tag})
                   :else
                   (let [std-tag "std"
                         _ ^{:id "cond-else-log"} (wf/log :info std-tag)]
                     {:tier std-tag}))
        case-res (case (:mode data)
                   "fast"
                   (let [f 1
                         _ ^{:id "case-fast-log"} (wf/log :info (str "Fast " f))
                         f2 (+ f 1)]
                     {:f f2})
                   "pure"
                   (let [p1 10
                         p2 (* p1 2)]
                     {:p p2})
                   (let [d 0
                         _ ^{:id "case-else-log"} (wf/log :info "Default")]
                     {:d d}))]
    {:if if-res :cond cond-res :case case-res}))
`;

		const view = projectMustSucceed(branchBindingsSource, { includePureBindings: false });
		const res = layoutFlowGraph(view);
		assertLayoutInvariants(view, res);

		const rects = getAbsoluteNodeRects(res.nodes);
		const branchHeaders = res.nodes.filter((n) => n.type === 'branchHeader');
		expect(branchHeaders).toHaveLength(3);

		const expectedFirstChildByKind: Record<string, string> = {
			If: 'if-then-log',
			Cond: 'cond-vip-log',
			Case: 'case-fast-log'
		};

		for (const header of branchHeaders) {
			const kind = header.data.flowNode!.kind;
			const headerRect = rects.get(header.id)!;
			const firstChildRect = rects.get(expectedFirstChildByKind[kind])!;
			expect(
				firstChildRect.y - (headerRect.y + headerRect.height),
				`${kind} leading pure-binding branchTopGap`
			).toBeGreaterThanOrEqual(88);

			const mergeNode = res.nodes.find(
				(n) =>
					n.type === 'merge' &&
					n.data.flowNode?.detail.kind === 'merge' &&
					n.data.flowNode.detail.branchOwnerId === header.id
			)!;
			expect(mergeNode).toBeDefined();
			const mergeRect = rects.get(mergeNode.id)!;
			const armChildBottom = Math.max(
				...res.nodes
					.filter((n) => n.data.flowNode?.parentId === header.id && n.type !== 'merge')
					.map((n) => {
						const r = rects.get(n.id)!;
						return r.y + r.height;
					})
			);
			expect(
				mergeRect.y - armChildBottom,
				`${kind} trailing pure-binding mergeTopGap`
			).toBeGreaterThanOrEqual(60);
		}

		// Direct-to-merge pure-only branch (both arms pure-only, collapsedBindings + label on branch->merge edges)
		const directToMergeSource = `(ns spec.direct-to-merge
  (:require [runtara.core :as wf]))

(def config {:name "Direct To Merge" :inputs {:flag {:type :boolean}}})

(defn run [data]
  (if (:flag data)
    (let [a 1
          b (+ a 2)]
      {:v b})
    (let [c 10]
      {:v c})))
`;
		const dtmView = projectMustSucceed(directToMergeSource, { includePureBindings: false });
		const dtmRes = layoutFlowGraph(dtmView, {
			branchTopGap: 20,
			mergeTopGap: 20,
			emptySlotHeight: 20
		});
		assertLayoutInvariants(dtmView, dtmRes);
		const dtmRects = getAbsoluteNodeRects(dtmRes.nodes);
		const dtmHeader = dtmRes.nodes.find((n) => n.type === 'branchHeader')!;
		const dtmMerge = dtmRes.nodes.find((n) => n.type === 'merge')!;
		const dtmHeaderRect = dtmRects.get(dtmHeader.id)!;
		const dtmMergeRect = dtmRects.get(dtmMerge.id)!;
		expect(dtmMergeRect.y - (dtmHeaderRect.y + dtmHeaderRect.height)).toBeGreaterThanOrEqual(88);
	});

	describe('notes beside their nodes', () => {
		const withNotes = (source: string, notes: Record<string, string>, workflowNote?: string) => {
			const view = projectMustSucceed(source, { includePureBindings: true });
			for (const node of view.nodes) {
				if (notes[node.id]) node.note = notes[node.id];
			}
			if (workflowNote) view.note = workflowNote;
			return view;
		};
		const spineOf = (res: ReturnType<typeof layoutFlowGraph>) => {
			const rects = getAbsoluteNodeRects(res.nodes);
			return res.nodes
				.filter((n) => n.type !== 'noteCard')
				.map((n) => ({ id: n.id, ...rects.get(n.id)! }));
		};
		const edgesOf = (res: ReturnType<typeof layoutFlowGraph>) =>
			res.edges.map((e) => `${e.source}->${e.target}`).sort();

		it('draws a card beside each noted node, tethered at NOTE_GAP, without moving the spine', () => {
			const plain = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: true });
			const noted = withNotes(
				SMOKE_SOURCE,
				{
					'log-total': 'Totals include tax.\nCheck the rate variable.',
					tax: 'Rate from variables'
				},
				'Smoke workflow note'
			);
			const before = layoutFlowGraph(plain);
			const after = layoutFlowGraph(noted);
			assertLayoutInvariants(noted, after);

			// Same nodes at the same coordinates, same control and data-flow edges.
			expect(spineOf(after)).toEqual(spineOf(before));
			expect(edgesOf(after)).toEqual(edgesOf(before));

			const rects = getAbsoluteNodeRects(after.nodes);
			for (const owner of ['log-total', 'tax', 'start']) {
				const card = after.nodes.find((n) => n.id === noteCardId(owner));
				expect(card?.type).toBe('noteCard');
				expect(card?.data.noteForId).toBe(owner);
				expect(ownerNodeId(card!.id)).toBe(owner);
				const ownerRect = rects.get(owner)!;
				const cardRect = rects.get(card!.id)!;
				expect(cardRect.x).toBe(ownerRect.x + ownerRect.width + NOTE_GAP);
				expect(cardRect.y).toBe(ownerRect.y);
			}
			expect(after.nodes.find((n) => n.id === noteCardId('start'))?.data.noteText).toBe(
				'Smoke workflow note'
			);
			// Never part of the flow.
			expect(
				after.edges.some((e) => e.source.startsWith('note:') || e.target.startsWith('note:'))
			).toBe(false);
		});

		it('keeps cards clear of every node inside containers and branches, pushing columns out', () => {
			const plain = projectMustSucceed(CONTAINERS_SOURCE, { includePureBindings: true });
			const noted = withNotes(CONTAINERS_SOURCE, {
				'par-log-a': 'A long note on a parallel lane '.repeat(6),
				'split-items': 'Container note beside its header',
				'split-log': 'Inside the split body',
				'try-log': 'Inside try',
				'catch-transient': 'Catch arm note',
				'while-delay': 'Poll delay'
			});
			const before = layoutFlowGraph(plain);
			const after = layoutFlowGraph(noted);
			assertLayoutInvariants(noted, after);
			expect(edgesOf(after)).toEqual(edgesOf(before));

			const rects = getAbsoluteNodeRects(after.nodes);
			const cards = after.nodes.filter((n) => n.type === 'noteCard');
			expect(cards).toHaveLength(6);
			const others = after.nodes.filter((n) => n.type !== 'noteCard' && n.type !== 'containerBox');
			for (const card of cards) {
				const c = rects.get(card.id)!;
				for (const other of others) {
					const o = rects.get(other.id)!;
					const apart =
						c.x + c.width <= o.x ||
						o.x + o.width <= c.x ||
						c.y + c.height <= o.y ||
						o.y + o.height <= c.y;
					expect(apart, `${card.id} overlaps ${other.id}`).toBe(true);
				}
			}
		});

		it('hides cards with showNotes off and marks the noted nodes instead', () => {
			const noted = withNotes(SMOKE_SOURCE, { 'log-total': 'Hidden note' });
			const plain = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: true });
			const res = layoutFlowGraph(noted, { showNotes: false });
			assertLayoutInvariants(noted, res);
			expect(res.nodes.some((n) => n.type === 'noteCard')).toBe(false);
			expect(res.nodes.find((n) => n.id === 'log-total')?.data.noteHidden).toBe(true);
			expect(res.nodes.find((n) => n.id === 'tax')?.data.noteHidden).toBeUndefined();
			// No gutter is reserved either.
			expect(spineOf(res)).toEqual(spineOf(layoutFlowGraph(plain)));
		});
	});
});

describe('layoutFlowGraph: one card width and ways in words', () => {
	beforeAll(() => {
		ensureWasmLoadedSyncInNode();
	});

	it('gives every card on the main line the same width and the same centre', () => {
		for (const source of [SMOKE_SOURCE, CONTAINERS_SOURCE]) {
			const view = projectMustSucceed(source, { includePureBindings: true });
			const res = layoutFlowGraph(view);
			const rects = getAbsoluteNodeRects(res.nodes);
			const spine = res.nodes.filter(
				(n) =>
					!n.parentId &&
					!view.nodes.find((f) => f.id === n.id)?.parentId &&
					(n.type === 'startFinish' ||
						n.type === 'stepCard' ||
						n.type === 'bindingChip' ||
						n.type === 'branchHeader')
			);
			expect(spine.length).toBeGreaterThan(2);
			const centre = rects.get(spine[0].id)!.x + CARD_WIDTH / 2;
			for (const n of spine) {
				const r = rects.get(n.id)!;
				expect(r.width, n.id).toBe(CARD_WIDTH);
				expect(r.x + r.width / 2, n.id).toBe(centre);
			}
		}
	});

	it('names the ways out of Yes / no, paths with conditions and catch columns in words', () => {
		const view = projectMustSucceed(CONTAINERS_SOURCE, { includePureBindings: true });
		const res = layoutFlowGraph(view);
		const pills = res.edges
			.map((e) => (e.data?.kind === 'control' ? e.data.label : undefined))
			.filter((l): l is string => Boolean(l));
		expect(pills).toContain('Yes');
		expect(pills).toContain('No');
		expect(pills).toContain('Otherwise');
		expect(pills).toContain('fast');
		for (const pill of pills) {
			expect(pill).not.toMatch(/^(true|false|else)$|[()]/);
		}

		const tryNode = res.nodes.find((n) => n.data.flowNode?.kind === 'Try')!;
		const labels = (tryNode.data.slotHandles ?? []).map((s) => s.label);
		expect(labels).toEqual([
			'Steps',
			'If it fails · when category is transient',
			'If it fails · otherwise'
		]);

		const wait = res.nodes.find((n) => n.data.flowNode?.kind === 'WaitForSignal')!;
		expect(wait.data.slotHandles?.[0].label).toBe('Before waiting');
	});

	it('hands Starts the workflow inputs and Done the declared outputs', () => {
		const view = projectMustSucceed(SMOKE_SOURCE, { includePureBindings: true });
		const res = layoutFlowGraph(view);
		expect(res.nodes.find((n) => n.data.flowNode?.kind === 'Start')?.data.startInputs).toEqual([
			'amount',
			'orderId'
		]);
		expect(res.nodes.find((n) => n.data.flowNode?.kind === 'Finish')?.data.workflowOutputs).toEqual(
			[]
		);
	});

	it('forwards slotReturns onto container slot handles and routes Split closing join edges', () => {
		const span = { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 };
		const view: FlowGraphView = {
			workflowName: 'slot-return-test',
			config: { rateLimitBudgetMs: 0 },
			nodes: [
				{
					id: 'start',
					kind: 'Start',
					label: 'Start',
					span,
					detail: { kind: 'start', dataParam: 'data' }
				},
				{
					id: 'fail-notices',
					runtimeStepId: 'fail-notices',
					named: true,
					kind: 'Split',
					label: 'fail-notices',
					span,
					isContainer: true,
					children: ['try-1'],
					detail: {
						kind: 'split',
						syntax: 'mapv',
						itemVar: 'f',
						collectionExpr: 'failures',
						breakpoint: false
					}
				},
				{
					id: 'try-1',
					named: false,
					kind: 'Try',
					label: 'try-1',
					span,
					parentId: 'fail-notices',
					slot: 'body',
					isContainer: true,
					children: ['erp-alert'],
					slotReturns: {
						'catch:else': {
							exprSource: '{:orderId (:orderId f) :notified false}',
							span
						}
					},
					detail: { kind: 'try', errorVar: 'err', hasElse: true }
				},
				{
					id: 'erp-alert',
					runtimeStepId: 'erp-alert',
					named: true,
					kind: 'Agent',
					label: 'erp-alert',
					span,
					parentId: 'try-1',
					slot: 'body',
					detail: {
						kind: 'agent',
						agentId: 'conversation',
						capabilityId: 'reply',
						inputs: {},
						breakpoint: false
					}
				},
				{
					id: 'finish',
					kind: 'Finish',
					label: 'Output',
					span,
					detail: { kind: 'finish', returnExpr: 'fail-notices' }
				}
			],
			edges: [
				{ id: 'e1', from: 'start', to: 'fail-notices', kind: 'next' },
				{
					id: 'e2',
					from: 'fail-notices',
					to: 'try-1',
					kind: 'branch',
					label: 'body',
					insertAnchor: { kind: 'intoSlot', containerNodeId: 'fail-notices', slot: 'body' }
				},
				{
					id: 'e3',
					from: 'try-1',
					to: 'erp-alert',
					kind: 'next',
					label: 'body',
					insertAnchor: { kind: 'intoSlot', containerNodeId: 'try-1', slot: 'body' }
				},
				{ id: 'e4', from: 'erp-alert', to: 'try-1', kind: 'join' },
				{ id: 'e5', from: 'try-1', to: 'fail-notices', kind: 'join' },
				{ id: 'e6', from: 'fail-notices', to: 'finish', kind: 'next' }
			]
		};

		const res = layoutFlowGraph(view);
		const tryNode = res.nodes.find((n) => n.id === 'try-1');
		const catchElse = tryNode?.data.slotHandles?.find((s) => s.slot === 'catch:else');
		expect(catchElse?.isEmpty).toBe(true);
		expect(catchElse?.slotReturn?.exprSource).toBe('{:orderId (:orderId f) :notified false}');

		const splitJoinEdge = res.edges.find((e) => e.id === 'e5');
		expect(splitJoinEdge?.targetHandle).toBe('slot-join:body');
	});
});
