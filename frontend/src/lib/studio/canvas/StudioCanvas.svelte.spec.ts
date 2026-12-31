import '../../../routes/layout.css';
import { page } from 'vitest/browser';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { RunStep } from '#lib/api/types.js';
import type { FlowGraphView, InsertAnchor, WasmAgentInfo } from '../types';
import { ensureWasmLoaded, projectLispFlowGraph, setAgentCatalog } from '../wasm';
import { layoutFlowGraph } from '../layout';
import StudioCanvas from './StudioCanvas.svelte';

type OnInsertAt = (anchor: InsertAnchor, at?: { x: number; y: number }) => void;

const TEST_AGENTS: WasmAgentInfo[] = [
	{
		id: 'http',
		name: 'HTTP',
		description: 'HTTP requests',
		hasSideEffects: true,
		supportsConnections: true,
		integrationIds: [],
		capabilities: [
			{
				id: 'request',
				name: 'Request',
				description: 'Send HTTP request',
				inputType: 'object',
				inputs: [],
				output: { type: 'object' },
				hasSideEffects: true,
				isIdempotent: false,
				rateLimited: false
			}
		]
	}
];

const SMOKE_SOURCE = `(ns spec.canvas-smoke
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "Canvas Smoke"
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

const CONTAINERS_SOURCE = `(ns spec.canvas-containers
  (:require [runtara.core :as wf]))

(def config
  {:name "Canvas Containers"
   :durable true
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [par (let [branchA (future (do ^{:id "par-log-a"} (wf/log :info "A") {:a 1})) branchB (future (do ^{:id "par-delay-b"} (wf/delay 100) {:b 2}))] {:branchA @branchA :branchB @branchB})
        sp ^{:id "split-items"} (map-indexed (fn [idx item] (do ^{:id "split-log"} (wf/log :info (str "Item " idx)) {:item item})) (:items data))
        wh ^{:id "poll-loop"} (loop [prev nil idx 0] (if (and (< idx 3) (< idx 2)) (recur (do ^{:id "while-delay"} (wf/delay 50) {:iter idx}) (inc idx)) prev))
        tr (try
             (fn []
               ^{:id "try-log"} (wf/log :info "Try")
               {:ok true})
             (fn [err]
               (cond
                 (= (:category err) "transient")
                 ^{:id "catch-transient"} (wf/log :warning "Recover")
                 :else
                 (fail {:category :permanent :code "FATAL" :message "Fatal" :id "catch-fatal"}))))
        sig ^{:id "approval-gate"
               :on-wait (fn [signal]
                          ^{:id "on-wait-log"} (wf/log :info (str "Wait " signal)))} (wf/wait-for-signal
              {})]
    {:par par :sp sp :wh wh :tr tr :sig sig}))
`;

const TRANSITIVE_SOURCE = `(ns spec.canvas-transitive
  (:require [runtara.core :as wf]))

(def config
  {:name "Canvas Transitive"
   :durable true
   :inputs {:amount {:type :number :required true}}})

(defn run [data]
  (let [x (+ (:amount data) 10)
        y (* x 2)
        _ ^{:id "log-y"} (wf/log :info (str "Val " y))]
    {:y y}))
`;

const PURE_SELF_EDGE_SOURCE = `(ns spec.canvas-pure-self-edges
  (:require [runtara.core :as wf]))

(def config
  {:name "Canvas Pure Self Edges"
   :durable true
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [par (let [pureA (future (let [a1 1
                              a2 (+ a1 2)]
                          {:a a2})) emptyB (future {:b 1}) stepC (future (do ^{:id "par-step-c"} (wf/log :info "C") {:c 2}))] {:pureA @pureA :emptyB @emptyB :stepC @stepC})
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
    {:par par :tr tr :sig sig}))
`;

const POPULATED_CONTAINER_BINDINGS_SOURCE = `(ns spec.canvas-populated-container-bindings
  (:require [runtara.core :as wf]))

(def config
  {:name "Populated Container Leading Bindings"
   :durable true
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [par (let [branchA (future (let [msg (str "A-" (count (:items data)))
                                _ ^{:id "pb-par-a"} (wf/log :info msg)]
                            {:a msg})) branchB (future (do ^{:id "pb-par-b"} (wf/delay 50) {:b 2}))] {:branchA @branchA :branchB @branchB})
        sp ^{:id "pb-split"} (map-indexed (fn [idx item] (let [tag (str "item-" idx)
                     _ ^{:id "pb-split-log"} (wf/log :info tag)]
                 {:tag tag})) (:items data))
        wh ^{:id "pb-while"} (loop [prev nil idx 0] (if (and (< idx 2) (< idx 1)) (recur (let [ms (+ (* idx 10) 25)
                     _ ^{:id "pb-while-delay"} (wf/delay ms)]
                 {:ms ms}) (inc idx)) prev))
        tr (try
             (fn []
               ^{:id "pb-try-log"} (wf/log :info "try"))
             (fn [err]
               (let [code (:code err)
                     _ ^{:id "pb-catch-log"} (wf/log :error (str "err-" code))]
                 {:err code})))
        sig ^{:id "pb-wait"
               :on-wait (fn [signal]
                          (let [note (str "sig-" signal)
                                _ ^{:id "pb-wait-log"} (wf/log :info note)]
                            {:note note}))} (wf/wait-for-signal
              {})]
    {:par par :sp sp :wh wh :tr tr :sig sig}))
`;

async function projectGraph(
	source: string,
	includePureBindings = true,
	sidecar?: Parameters<typeof projectLispFlowGraph>[1]
): Promise<FlowGraphView> {
	const res = await projectLispFlowGraph(source, sidecar, {
		includePureBindings,
		includeHelpers: true
	});
	expect(res.success).toBe(true);
	if (!res.success || !res.flowGraph) {
		throw new Error(res.success ? 'Missing flowGraph' : res.error);
	}
	return res.flowGraph;
}

describe('StudioCanvas (@xyflow/svelte v2)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog(TEST_AGENTS);
	});

	it('locks down drag, connect, and Backspace delete while rendering Start, Finish, steps, bindings, and branches', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, true);
		await render(StudioCanvas, { flowGraph, showBindings: true, height: 560 });

		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-start"]').length, {
				timeout: 5000
			})
			.toBe(1);
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-finish"]').length, {
				timeout: 5000
			})
			.toBe(1);
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-binding"]').length, {
				timeout: 5000
			})
			.toBeGreaterThanOrEqual(3);
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-branch-header"]').length, {
				timeout: 5000
			})
			.toBe(1);
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-merge"]').length, {
				timeout: 5000
			})
			.toBe(1);

		// All flow nodes are non-draggable and non-connectable
		for (const el of document.querySelectorAll('.svelte-flow__node')) {
			expect(el.classList.contains('draggable')).toBe(false);
			expect(el.classList.contains('connectable')).toBe(false);
		}

		// Handles are pointer-events: none
		const handles = [...document.querySelectorAll('.svelte-flow__handle')];
		expect(handles.length).toBeGreaterThan(0);
		for (const h of handles) {
			expect(getComputedStyle(h).pointerEvents).toBe('none');
		}

		// Backspace does not delete nodes
		const stepCountBefore = document.querySelectorAll('[data-testid="studio-node-step"]').length;
		const canvas = document.querySelector('[data-testid="studio-canvas"]') as HTMLElement;
		canvas.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true }));
		expect(document.querySelectorAll('[data-testid="studio-node-step"]').length).toBe(
			stepCountBefore
		);

		// Accessibility: Controls has role="group"
		const controls = document.querySelector('[data-testid="svelte-flow__controls"]') as HTMLElement;
		expect(controls.getAttribute('role')).toBe('group');
	});

	it('renders +N transforms pill and popover when showBindings is false and invokes onInspectBinding', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, false);
		const onInspectBinding = vi.fn();

		await render(StudioCanvas, {
			flowGraph,
			showBindings: false,
			height: 560,
			onInspectBinding
		});

		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-node-binding"]').length, {
				timeout: 5000
			})
			.toBe(0);
		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings"]'), {
				timeout: 5000
			})
			.not.toBeNull();

		const pill = document.querySelector(
			'[data-testid="studio-collapsed-bindings"]'
		) as HTMLButtonElement;
		expect(pill.textContent).toMatch(/\+\d+\s+transforms?/i);
		pill.click();

		await expect.element(page.getByTestId('studio-collapsed-bindings-popover')).toBeVisible();
		const popover = document.querySelector(
			'[data-testid="studio-collapsed-bindings-popover"]'
		) as HTMLElement;
		expect(popover.textContent).toContain('tag');
		expect(popover.textContent).toContain('tax');
		expect(popover.textContent).toContain('total');

		const firstBindingBtn = popover.querySelector(
			'button[class*="hover:bg-selected"]'
		) as HTMLButtonElement;
		firstBindingBtn.click();
		expect(onInspectBinding).toHaveBeenCalledTimes(1);
	});

	it('renders Parallel, Split, While, Try, WaitForSignal :on-wait and invokes onToggleCollapse', async () => {
		const expandedGraph = await projectGraph(CONTAINERS_SOURCE, false);
		const onToggleCollapse = vi.fn();

		await render(StudioCanvas, {
			flowGraph: expandedGraph,
			showBindings: false,
			height: 560,
			onToggleCollapse
		});

		await expect.poll(() => document.querySelector('[data-node-kind="Parallel"]')).not.toBeNull();
		const parallelEl = document.querySelector('[data-node-kind="Parallel"]') as HTMLElement;
		expect(parallelEl.textContent).toMatch(/At the same time/);
		expect(parallelEl.querySelector('[data-testid="studio-node-merge"]')).not.toBeNull();

		const waitEl = document.querySelector('[data-node-kind="WaitForSignal"]') as HTMLElement;
		expect(waitEl.textContent).toMatch(/Before waiting/);
		expect(document.querySelector('[data-node-id="on-wait-log"]')).not.toBeNull();
		expect(document.querySelector('[data-node-id="try-log"]')).not.toBeNull();
		expect(document.querySelector('[data-node-id="catch-transient"]')).not.toBeNull();

		const splitEl = document.querySelector('[data-node-id="split-items"]') as HTMLElement;
		const collapseBtn = splitEl.querySelector(
			'button[aria-label="Collapse container"]'
		) as HTMLButtonElement;
		collapseBtn.click();
		expect(onToggleCollapse).toHaveBeenCalledWith('split-items');
	});

	it('renders collapsed container summary ("N steps") and omits descendants', async () => {
		const collapsedGraph = await projectGraph(CONTAINERS_SOURCE, false, {
			schemaVersion: 1,
			nodes: { 'split-items': { collapsed: true } }
		});
		await render(StudioCanvas, {
			flowGraph: collapsedGraph,
			showBindings: false,
			height: 560
		});
		await expect.poll(() => document.querySelector('[data-node-id="split-items"]')).not.toBeNull();
		expect(document.querySelector('[data-node-id="split-log"]')).toBeNull();
		const collapsedSplit = document.querySelector('[data-node-id="split-items"]') as HTMLElement;
		expect(collapsedSplit.textContent).toMatch(/\b1\s+step\b/i);
	});

	it('illuminates DataFlowEdge arcs on selection and dims unrelated nodes', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, true);
		await render(StudioCanvas, {
			flowGraph,
			showBindings: true,
			selectedNodeId: 'log-total',
			height: 560
		});

		await expect
			.poll(
				() =>
					document.querySelectorAll(
						'[data-testid="studio-edge-dataflow"][data-direction="upstream"]'
					).length,
				{ timeout: 5000 }
			)
			.toBeGreaterThanOrEqual(1);

		const selectedEl = document.querySelector('[data-node-id="log-total"]') as HTMLElement;
		const unrelatedEl = document.querySelector('[data-node-id="mark-processed"]') as HTMLElement;
		expect(Number.parseFloat(getComputedStyle(selectedEl).opacity)).toBe(1);
		expect(Number.parseFloat(getComputedStyle(unrelatedEl).opacity)).toBeLessThan(1);
	});

	it('illuminates downstream DataFlowEdge arcs when hovering producer node', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, true);
		await render(StudioCanvas, {
			flowGraph,
			showBindings: true,
			hoveredNodeId: 'total',
			height: 560
		});

		await expect
			.poll(
				() =>
					document.querySelectorAll(
						'[data-testid="studio-edge-dataflow"][data-direction="downstream"]'
					).length,
				{ timeout: 5000 }
			)
			.toBeGreaterThanOrEqual(1);
	});

	it('draws transitive data flow for the focused step only, none without a focus', async () => {
		const transitiveGraph = await projectGraph(TRANSITIVE_SOURCE, false);
		const screen = await render(StudioCanvas, {
			flowGraph: transitiveGraph,
			showBindings: false,
			height: 560
		});
		await expect.poll(() => document.querySelector('[data-node-id="log-y"]')).not.toBeNull();
		expect(document.querySelectorAll('[data-testid="studio-edge-dataflow"]').length).toBe(0);

		await screen.rerender({ selectedNodeId: 'log-y' });
		await expect
			.poll(
				() =>
					document.querySelectorAll('[data-testid="studio-edge-dataflow"][data-transitive="true"]')
						.length,
				{ timeout: 5000 }
			)
			.toBeGreaterThanOrEqual(1);
	});

	it('triggers onInsertAt from edge + button, shows the syntax banner and run badges', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, true);
		const logNode = flowGraph.nodes.find((n) => n.id === 'log-total');
		const runSteps: Record<string, RunStep> = {};
		if (logNode?.runtimeStepId) {
			runSteps[logNode.runtimeStepId] = {
				stepId: logNode.runtimeStepId,
				number: 1,
				stepName: 'log-total',
				stepType: 'Log',
				kindLabel: 'Log',
				named: true,
				status: 'completed',
				startedAt: '2026-01-01T00:00:00Z',
				durationMs: 12,
				inputs: null,
				outputs: null,
				error: null,
				connection: null,
				attempts: []
			};
		}

		const onInsertAt = vi.fn();

		await render(StudioCanvas, {
			flowGraph,
			hasSyntaxError: true,
			runSteps,
			// Badges without A run: the "+" stays (in A run nothing is inserted).
			runMode: false,
			height: 560,
			onInsertAt
		});

		await expect
			.element(page.getByTestId('studio-syntax-paused-banner'))
			.toHaveTextContent('Syntax error — canvas paused');

		await expect
			.poll(() => document.querySelector('[data-testid="studio-node-run-badge"]'), {
				timeout: 5000
			})
			.not.toBeNull();
		const badge = document.querySelector('[data-testid="studio-node-run-badge"]') as HTMLElement;
		expect(badge.getAttribute('data-status')).toBe('completed');
		expect(badge.textContent).toContain('12 ms');

		await expect
			.poll(
				() =>
					document.querySelector(
						'[data-testid="studio-edge-plus"] button[aria-label="Insert step"]'
					),
				{ timeout: 5000 }
			)
			.not.toBeNull();
		const insertBtn = document.querySelector(
			'[data-testid="studio-edge-plus"] button[aria-label="Insert step"]'
		) as HTMLButtonElement;
		insertBtn.click();
		expect(onInsertAt).toHaveBeenCalledTimes(1);
	});

	it('shows no edge insert buttons when readonly is true', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, true);
		const onInsertAt = vi.fn();

		await render(StudioCanvas, {
			flowGraph,
			readonly: true,
			height: 560,
			onInsertAt
		});

		// The edges are drawn; none offers to insert a step.
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-edge-plus"]').length, {
				timeout: 5000
			})
			.toBeGreaterThan(0);
		expect(
			document.querySelector('[data-testid="studio-edge-plus"] button[aria-label="Insert step"]')
		).toBeNull();
		expect(onInsertAt).not.toHaveBeenCalled();
	});

	it('renders self-edge +N transforms without overlapping + Add step buttons when showBindings is false', async () => {
		const flowGraph = await projectGraph(PURE_SELF_EDGE_SOURCE, false);
		const onInsertAt = vi.fn<OnInsertAt>();

		await render(StudioCanvas, {
			flowGraph,
			showBindings: false,
			height: 700,
			onInsertAt
		});

		// A `try` with no step in it is plain code since runtara 14.0.1: no container, no slots.
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-collapsed-bindings"]').length, {
				timeout: 5000
			})
			.toBeGreaterThanOrEqual(3);

		// Pure-binding self-edge slots across Parallel and WaitForSignal :on-wait must NOT render + Add step
		// (a split, loop or try over pure values is a plain value, not a container, so has no slot);
		// only truly empty slots without a self-edge (Parallel :emptyB) render + Add step.
		const addStepBtns = [
			...document.querySelectorAll('[data-testid="studio-node-container"] button')
		].filter((btn) => btn.textContent?.trim() === '+ Add step');
		expect(addStepBtns).toHaveLength(1);

		const waitEl = document.querySelector('[data-node-id="pure-wait"]') as HTMLElement;
		const waitAddButtons = [...waitEl.querySelectorAll('button')].filter(
			(btn) => btn.textContent?.trim() === '+ Add step'
		);
		expect(waitAddButtons).toHaveLength(0);

		// Verify zero DOMRect overlap between container buttons (+ Add step / Collapse) and studio-edge-plus controls
		const containerBtns = [
			...document.querySelectorAll('[data-testid="studio-node-container"] button')
		];
		const edgePlusEls = [...document.querySelectorAll('[data-testid="studio-edge-plus"]')];
		for (const cBtn of containerBtns) {
			const cr = cBtn.getBoundingClientRect();
			if (cr.width === 0 || cr.height === 0) continue;
			for (const ep of edgePlusEls) {
				const er = ep.getBoundingClientRect();
				if (er.width === 0 || er.height === 0) continue;
				const overlaps = !(
					cr.right <= er.left ||
					er.right <= cr.left ||
					cr.bottom <= er.top ||
					er.bottom <= cr.top
				);
				expect(
					overlaps,
					`Unexpected overlap between "${cBtn.textContent?.trim()}" and edge "${ep.getAttribute('data-edge-id')}"`
				).toBe(false);
			}
		}

		// Self-edge Insert step still triggers onInsertAt with intoSlot
		const waitSelfEdgeBtn = document.querySelector<HTMLButtonElement>(
			'[data-testid="studio-edge-plus"][data-edge-id*="pure-wait"] button[aria-label="Insert step"]'
		);
		expect(waitSelfEdgeBtn).not.toBeNull();
		waitSelfEdgeBtn!.click();
		expect(onInsertAt).toHaveBeenCalledTimes(1);
		const [anchor, at] = onInsertAt.mock.calls[0];
		expect(anchor).toEqual({ kind: 'intoSlot', containerNodeId: 'pure-wait', slot: 'on-wait' });
		expect(typeof at?.x).toBe('number');
		expect(typeof at?.y).toBe('number');
	});

	it('renders studio-node-run-badge on collapsed Split container when runSteps is active', async () => {
		const collapsedGraph = await projectGraph(CONTAINERS_SOURCE, false, {
			schemaVersion: 1,
			nodes: { 'split-items': { collapsed: true } }
		});
		const splitNode = collapsedGraph.nodes.find((n) => n.id === 'split-items');
		expect(splitNode?.runtimeStepId).toBeDefined();

		const runSteps: Record<string, RunStep> = {
			[splitNode!.runtimeStepId!]: {
				stepId: splitNode!.runtimeStepId!,
				number: 2,
				stepName: 'split-items',
				stepType: 'Split',
				kindLabel: 'Split',
				named: true,
				status: 'running',
				startedAt: '2026-01-01T00:00:00Z',
				durationMs: null,
				inputs: null,
				outputs: null,
				error: null,
				connection: null,
				attempts: []
			}
		};

		await render(StudioCanvas, {
			flowGraph: collapsedGraph,
			showBindings: false,
			runSteps,
			height: 560
		});

		await expect
			.poll(
				() =>
					document.querySelector(
						'[data-node-id="split-items"] [data-testid="studio-node-run-badge"]'
					),
				{ timeout: 5000 }
			)
			.not.toBeNull();

		const badge = document.querySelector(
			'[data-node-id="split-items"] [data-testid="studio-node-run-badge"]'
		) as HTMLElement;
		expect(badge.getAttribute('data-status')).toBe('running');
		expect(badge.textContent).toContain('Running');
	});

	it('closes +N transforms popover on Escape keydown and outside pointerdown', async () => {
		const flowGraph = await projectGraph(SMOKE_SOURCE, false);
		await render(StudioCanvas, {
			flowGraph,
			showBindings: false,
			height: 560
		});

		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings"]'), {
				timeout: 5000
			})
			.not.toBeNull();

		const pill = document.querySelector(
			'[data-testid="studio-collapsed-bindings"]'
		) as HTMLButtonElement;

		// 1. Dismiss via Escape
		pill.click();
		await expect.element(page.getByTestId('studio-collapsed-bindings-popover')).toBeVisible();
		window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings-popover"]'))
			.toBeNull();

		// 2. Dismiss via outside pointerdown
		pill.click();
		await expect.element(page.getByTestId('studio-collapsed-bindings-popover')).toBeVisible();
		const outsideTarget = document.querySelector(
			'[data-testid="studio-node-start"]'
		) as HTMLElement;
		outsideTarget.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings-popover"]'))
			.toBeNull();
	});

	it('resets +N transforms popover when showBindings toggles to true and back to false', async () => {
		const graphOff = await projectGraph(SMOKE_SOURCE, false);
		const graphOn = await projectGraph(SMOKE_SOURCE, true);

		const rendered = await render(StudioCanvas, {
			flowGraph: graphOff,
			showBindings: false,
			height: 560
		});

		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings"]'), {
				timeout: 5000
			})
			.not.toBeNull();

		const pill = document.querySelector(
			'[data-testid="studio-collapsed-bindings"]'
		) as HTMLButtonElement;
		pill.click();
		await expect.element(page.getByTestId('studio-collapsed-bindings-popover')).toBeVisible();

		await rendered.rerender({ flowGraph: graphOn, showBindings: true, height: 560 });
		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings-popover"]'))
			.toBeNull();

		await rendered.rerender({ flowGraph: graphOff, showBindings: false, height: 560 });
		await expect
			.poll(() => document.querySelector('[data-testid="studio-collapsed-bindings"]'))
			.not.toBeNull();
		expect(document.querySelector('[data-testid="studio-collapsed-bindings-popover"]')).toBeNull();
	});

	it('keeps populated container slot ControlPlusEdge controls non-overlapping across headers, steps, bindings, and merges', async () => {
		const scenarios: Array<{ label: string; source: string; showBindings: boolean }> = [
			{
				label: 'CONTAINERS_SOURCE (showBindings=false)',
				source: CONTAINERS_SOURCE,
				showBindings: false
			},
			{
				label: 'CONTAINERS_SOURCE (showBindings=true)',
				source: CONTAINERS_SOURCE,
				showBindings: true
			},
			{
				label: 'POPULATED_CONTAINER_BINDINGS_SOURCE (showBindings=false)',
				source: POPULATED_CONTAINER_BINDINGS_SOURCE,
				showBindings: false
			}
		];

		const obstacleSelector = [
			'.studio-container-header',
			'.studio-slot-lane > div:first-child',
			'[data-testid="studio-node-step"]',
			'[data-testid="studio-node-binding"]',
			'[data-testid="studio-node-merge"]'
		].join(', ');

		for (const scenario of scenarios) {
			const flowGraph = await projectGraph(scenario.source, scenario.showBindings);
			const expectedPlusEdges = flowGraph.edges.filter(
				(e) => Boolean(e.insertAnchor) || (e.collapsedBindings?.length ?? 0) > 0
			).length;
			const rendered = await render(StudioCanvas, {
				flowGraph,
				showBindings: scenario.showBindings,
				height: 820
			});

			await expect
				.poll(() => document.querySelectorAll('[data-testid="studio-edge-plus"]').length, {
					timeout: 5000
				})
				.toBe(expectedPlusEdges);

			const edgePlusEls = [...document.querySelectorAll('[data-testid="studio-edge-plus"]')];
			expect(edgePlusEls).toHaveLength(expectedPlusEdges);
			const obstacleEls = [...document.querySelectorAll(obstacleSelector)];
			expect(obstacleEls.length).toBeGreaterThan(0);

			for (const ep of edgePlusEls) {
				const er = ep.getBoundingClientRect();
				if (er.width === 0 || er.height === 0) continue;
				for (const obs of obstacleEls) {
					const or = obs.getBoundingClientRect();
					if (or.width === 0 || or.height === 0) continue;
					const overlaps = !(
						er.right <= or.left ||
						or.right <= er.left ||
						er.bottom <= or.top ||
						or.bottom <= er.top
					);
					expect(
						overlaps,
						`[${scenario.label}] Overlap between edge "${ep.getAttribute('data-edge-id')}" (${JSON.stringify(er)}) and obstacle "${obs.getAttribute('data-testid') ?? obs.textContent?.trim()}" (${JSON.stringify(or)})`
					).toBe(false);
				}
			}

			await rendered.unmount();
		}
	});

	it('keeps If, Cond, and Case ControlPlusEdge controls non-overlapping with leading/trailing pure bindings at fitView and zoom=1', async () => {
		const ifLeadingSource = `(ns spec.canvas-if-leading
  (:require [runtara.core :as wf]))

(def config {:name "If Leading" :inputs {:amount {:type :number :required true}}})

(defn run [data]
  (if (>= (:amount data) 100)
    (let [discount 20
          _ ^{:id "if-then-log"} (wf/log :info (str "High " discount))
          final-amt (- (:amount data) discount)]
      {:amt final-amt})
    (let [fee 5
          _ ^{:id "if-else-log"} (wf/log :info (str "Std " fee))]
      {:amt (+ (:amount data) fee)})))
`;

		const condLeadingSource = `(ns spec.canvas-cond-leading
  (:require [runtara.core :as wf]))

(def config {:name "Cond Leading" :inputs {:amount {:type :number :required true}}})

(defn run [data]
  (cond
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
      {:tier std-tag})))
`;

		const caseLeadingAndDirectMergeSource = `(ns spec.canvas-case-leading
  (:require [runtara.core :as wf]))

(def config {:name "Case Leading" :inputs {:mode {:type :string :required true}}})

(defn run [data]
  (case (:mode data)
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
      {:d d})))
`;

		const branchScenarios = [
			{ label: 'IF_LEADING_BINDINGS', source: ifLeadingSource },
			{ label: 'COND_LEADING_BINDINGS', source: condLeadingSource },
			{ label: 'CASE_LEADING_DIRECT_MERGE', source: caseLeadingAndDirectMergeSource }
		];

		const viewports = [
			{ label: 'fitView', initialViewport: undefined },
			{ label: 'zoom=1', initialViewport: { x: 0, y: 0, zoom: 1 } }
		];

		const obstacleSelector = [
			'[data-testid="studio-node-branch-header"]',
			'[data-testid="studio-node-step"]',
			'[data-testid="studio-node-merge"]',
			'[data-testid="studio-node-start"]',
			'[data-testid="studio-node-finish"]'
		].join(', ');

		for (const scenario of branchScenarios) {
			const flowGraph = await projectGraph(scenario.source, false);
			const expectedPlusEdges = flowGraph.edges.filter(
				(e) => Boolean(e.insertAnchor) || (e.collapsedBindings?.length ?? 0) > 0
			).length;

			for (const vp of viewports) {
				const rendered = await render(StudioCanvas, {
					flowGraph,
					showBindings: false,
					initialViewport: vp.initialViewport,
					height: 820
				});

				await expect
					.poll(() => document.querySelectorAll('[data-testid="studio-edge-plus"]').length, {
						timeout: 5000
					})
					.toBe(expectedPlusEdges);

				const edgePlusEls = [...document.querySelectorAll('[data-testid="studio-edge-plus"]')];
				const obstacleEls = [...document.querySelectorAll(obstacleSelector)];
				expect(edgePlusEls).toHaveLength(expectedPlusEdges);
				expect(obstacleEls.length).toBeGreaterThanOrEqual(4);

				for (const ep of edgePlusEls) {
					const er = ep.getBoundingClientRect();
					if (er.width === 0 || er.height === 0) continue;
					for (const obs of obstacleEls) {
						const or = obs.getBoundingClientRect();
						if (or.width === 0 || or.height === 0) continue;
						const overlaps = !(
							er.right <= or.left ||
							or.right <= er.left ||
							er.bottom <= or.top ||
							or.bottom <= er.top
						);
						expect(
							overlaps,
							`[${scenario.label} ${vp.label}] Overlap between edge "${ep.getAttribute('data-edge-id')}" (${JSON.stringify(er)}) and obstacle "${obs.getAttribute('data-testid')}" (${JSON.stringify(or)})`
						).toBe(false);
					}
				}

				await rendered.unmount();
			}
		}
	});

	it('caps long edgeLabel pills so sibling studio-edge-plus controls never overlap on Cond, Case, and Parallel and exposes full title', async () => {
		const condLongSource = `(ns spec.canvas-long-cond
  (:require [runtara.core :as wf]))

(def config {:name "Long Cond Labels" :inputs {:tier {:type :string :required true}}})

(defn run [data]
  (cond
    (= (:tier data) "enterprise-platinum")
    (let [rate 0.25]
      {:rate rate})
    (= (:tier data) "business-gold-tier")
    (let [rate 0.15]
      {:rate rate})
    :else
    {:rate 0.05}))
`;

		const caseLongSource = `(ns spec.canvas-long-case
  (:require [runtara.core :as wf]))

(def config {:name "Long Case Labels" :inputs {:plan {:type :string :required true}}})

(defn run [data]
  (case (:plan data)
    "enterprise-platinum-annual-unlimited"
    (let [discount 0.3]
      {:discount discount})
    "business-gold-monthly-standard-tier"
    (let [discount 0.15]
      {:discount discount})
    {:discount 0.0}))
`;

		const parallelLongSource = `(ns spec.canvas-long-parallel
  (:require [runtara.core :as wf]))

(def config {:name "Long Parallel Labels" :inputs {:id {:type :string :required true}}})

(defn run [data]
  (let [enterprise-platinum-enrichment-branch (future (let [a 1]
         {:a a})) business-gold-verification-subbranch (future (let [b 2]
         {:b b})) standard-empty-passthrough-subbranch (future {:c 3})] {:enterprise-platinum-enrichment-branch @enterprise-platinum-enrichment-branch :business-gold-verification-subbranch @business-gold-verification-subbranch :standard-empty-passthrough-subbranch @standard-empty-passthrough-subbranch}))
`;

		const longLabelScenarios = [
			{ label: 'COND_LONG_LABELS', source: condLongSource },
			{ label: 'CASE_LONG_LABELS', source: caseLongSource },
			{ label: 'PARALLEL_LONG_LABELS', source: parallelLongSource }
		];

		const viewports = [
			{ label: 'fitView', initialViewport: undefined },
			{ label: 'zoom=1', initialViewport: { x: 0, y: 0, zoom: 1 } }
		];

		const obstacleSelector = [
			'[data-testid="studio-node-branch-header"]',
			'[data-testid="studio-node-step"]',
			'[data-testid="studio-node-merge"]',
			'.studio-container-header',
			'.studio-slot-lane > div:first-child',
			'[data-testid="studio-node-container"] button',
			'[data-testid="studio-node-start"]',
			'[data-testid="studio-node-finish"]'
		].join(', ');

		for (const scenario of longLabelScenarios) {
			const flowGraph = await projectGraph(scenario.source, false);
			const expectedPlusEdges = flowGraph.edges.filter(
				(e) => Boolean(e.insertAnchor) || (e.collapsedBindings?.length ?? 0) > 0
			).length;
			// Pills are in words (layout), and a way into a container column has none: the
			// column's header names it.
			const expectedLabels = layoutFlowGraph(flowGraph)
				.edges.map((e) => (e.data?.kind === 'control' ? e.data.label : undefined))
				.filter((l): l is string => Boolean(l));
			if (scenario.label !== 'PARALLEL_LONG_LABELS') {
				expect(expectedLabels.length).toBeGreaterThanOrEqual(2);
			}

			const edgeById = new Map(flowGraph.edges.map((e) => [e.id, e]));
			const nodeById = new Map(flowGraph.nodes.map((n) => [n.id, n]));
			const isInsideContainer = (nodeId: string, containerId: string): boolean => {
				let cur = nodeById.get(nodeId);
				const seen = new Set<string>();
				while (cur && !seen.has(cur.id)) {
					seen.add(cur.id);
					if (cur.id === containerId) return true;
					cur = cur.parentId ? nodeById.get(cur.parentId) : undefined;
				}
				return false;
			};

			for (const vp of viewports) {
				const rendered = await render(StudioCanvas, {
					flowGraph,
					showBindings: false,
					initialViewport: vp.initialViewport,
					height: 820
				});

				await expect
					.poll(() => document.querySelectorAll('[data-testid="studio-edge-plus"]').length, {
						timeout: 5000
					})
					.toBe(expectedPlusEdges);

				const edgePlusEls = [...document.querySelectorAll('[data-testid="studio-edge-plus"]')];
				expect(edgePlusEls).toHaveLength(expectedPlusEdges);

				// Verify every rendered edgeLabel exposes full label text via title attribute and stays capped
				const labelSpans = [
					...document.querySelectorAll<HTMLSpanElement>(
						'[data-testid="studio-edge-plus"] span[title]'
					)
				];
				const renderedTitles = labelSpans.map((el) => el.getAttribute('title'));
				for (const expectedLabel of expectedLabels) {
					expect(renderedTitles).toContain(expectedLabel);
				}
				if (vp.label === 'zoom=1' && labelSpans.length > 0) {
					for (const span of labelSpans) {
						expect(span.getBoundingClientRect().width).toBeLessThanOrEqual(168.5);
					}
					expect(labelSpans.some((span) => span.scrollWidth > span.clientWidth)).toBe(true);
				}

				// Zero pairwise DOMRect overlap between all sibling studio-edge-plus controls
				for (let i = 0; i < edgePlusEls.length; i++) {
					const r1 = edgePlusEls[i].getBoundingClientRect();
					if (r1.width === 0 || r1.height === 0) continue;
					for (let j = i + 1; j < edgePlusEls.length; j++) {
						const r2 = edgePlusEls[j].getBoundingClientRect();
						if (r2.width === 0 || r2.height === 0) continue;
						const overlaps = !(
							r1.right <= r2.left ||
							r2.right <= r1.left ||
							r1.bottom <= r2.top ||
							r2.bottom <= r1.top
						);
						expect(
							overlaps,
							`[${scenario.label} ${vp.label}] Sibling edge "${edgePlusEls[i].getAttribute('data-edge-id')}" (${JSON.stringify(r1)}) overlaps "${edgePlusEls[j].getAttribute('data-edge-id')}" (${JSON.stringify(r2)})`
						).toBe(false);
					}
				}

				// Zero DOMRect overlap against node and container obstacles
				const obstacleEls = [...document.querySelectorAll(obstacleSelector)];
				const containerEls = [
					...document.querySelectorAll<HTMLElement>('[data-testid="studio-node-container"]')
				];
				for (const ep of edgePlusEls) {
					const er = ep.getBoundingClientRect();
					if (er.width === 0 || er.height === 0) continue;
					const edgeId = ep.getAttribute('data-edge-id') ?? '';
					const flowEdge = edgeById.get(edgeId);

					for (const obs of obstacleEls) {
						const or = obs.getBoundingClientRect();
						if (or.width === 0 || or.height === 0) continue;
						const overlaps = !(
							er.right <= or.left ||
							or.right <= er.left ||
							er.bottom <= or.top ||
							or.bottom <= er.top
						);
						expect(
							overlaps,
							`[${scenario.label} ${vp.label}] Edge "${edgeId}" (${JSON.stringify(er)}) overlaps obstacle "${obs.getAttribute('data-testid') ?? obs.className}" (${JSON.stringify(or)})`
						).toBe(false);
					}

					for (const containerEl of containerEls) {
						const containerId = containerEl.getAttribute('data-node-id');
						if (
							containerId &&
							flowEdge &&
							(isInsideContainer(flowEdge.from, containerId) ||
								isInsideContainer(flowEdge.to, containerId))
						) {
							continue;
						}
						const cr = containerEl.getBoundingClientRect();
						if (cr.width === 0 || cr.height === 0) continue;
						const overlaps = !(
							er.right <= cr.left ||
							cr.right <= er.left ||
							er.bottom <= cr.top ||
							cr.bottom <= er.top
						);
						expect(
							overlaps,
							`[${scenario.label} ${vp.label}] External edge "${edgeId}" (${JSON.stringify(er)}) overlaps container "${containerId}" (${JSON.stringify(cr)})`
						).toBe(false);
					}
				}

				await rendered.unmount();
			}
		}
	});

	it('formats failed (durationMs: 30000) and waiting run badges across StepCardNode, BindingChipNode, and ContainerBoxNode', async () => {
		const flowGraph = await projectGraph(CONTAINERS_SOURCE, true);
		const splitNode = flowGraph.nodes.find((n) => n.id === 'split-items');
		const logNode = flowGraph.nodes.find((n) => n.id === 'split-log');
		const bindingNode = flowGraph.nodes.find((n) => n.kind === 'Binding' && n.runtimeStepId);
		expect(splitNode?.runtimeStepId).toBeDefined();
		expect(logNode?.runtimeStepId).toBeDefined();

		const runSteps: Record<string, RunStep> = {
			[logNode!.runtimeStepId!]: {
				stepId: logNode!.runtimeStepId!,
				number: 1,
				stepName: 'split-log',
				stepType: 'Log',
				kindLabel: 'Log',
				named: true,
				status: 'failed',
				startedAt: '2026-01-01T00:00:00Z',
				durationMs: 30000,
				inputs: null,
				outputs: null,
				error: { code: 'TIMEOUT', message: 'did not answer' },
				connection: null,
				attempts: []
			},
			[splitNode!.runtimeStepId!]: {
				stepId: splitNode!.runtimeStepId!,
				number: 2,
				stepName: 'split-items',
				stepType: 'Split',
				kindLabel: 'Split',
				named: true,
				status: 'suspended',
				startedAt: '2026-01-01T00:00:00Z',
				durationMs: 120,
				inputs: null,
				outputs: null,
				error: null,
				connection: null,
				attempts: []
			}
		};

		if (bindingNode?.runtimeStepId) {
			runSteps[bindingNode.runtimeStepId] = {
				stepId: bindingNode.runtimeStepId,
				number: 3,
				stepName: bindingNode.id,
				stepType: 'Binding',
				kindLabel: 'Binding',
				named: true,
				status: 'failed',
				startedAt: '2026-01-01T00:00:00Z',
				durationMs: 45,
				inputs: null,
				outputs: null,
				error: { code: 'ERR', message: 'failed' },
				connection: null,
				attempts: []
			};
		}

		await render(StudioCanvas, {
			flowGraph,
			showBindings: true,
			runSteps,
			height: 700
		});

		await expect
			.poll(
				() =>
					document.querySelector(
						'[data-node-id="split-log"] [data-testid="studio-node-run-badge"]'
					),
				{ timeout: 5000 }
			)
			.not.toBeNull();

		const failedNode = document.querySelector('[data-node-id="split-log"]') as HTMLElement;
		const failedBadge = failedNode.querySelector(
			'[data-testid="studio-node-run-badge"]'
		) as HTMLElement;
		expect(failedNode.getAttribute('data-run-status')).toBe('failed');
		expect(failedBadge.getAttribute('data-status')).toBe('failed');
		expect(failedBadge.textContent).toMatch(/fail/i);
		expect(failedBadge.textContent).toContain('30 s');

		const waitingNode = document.querySelector('[data-node-id="split-items"]') as HTMLElement;
		const waitingBadge = waitingNode.querySelector(
			'[data-testid="studio-node-run-badge"]'
		) as HTMLElement;
		expect(waitingNode.getAttribute('data-run-status')).toBe('suspended');
		expect(waitingBadge.getAttribute('data-status')).toBe('suspended');
		expect(waitingBadge.textContent).toContain('Waiting');

		if (bindingNode?.runtimeStepId) {
			const chipNode = document.querySelector(`[data-node-id="${bindingNode.id}"]`) as HTMLElement;
			const chipBadge = chipNode.querySelector(
				'[data-testid="studio-node-run-badge"]'
			) as HTMLElement;
			expect(chipNode.getAttribute('data-run-status')).toBe('failed');
			expect(chipBadge.textContent).toContain('Failed');
		}
	});
});

const WORDS_SOURCE = `(ns workflow.main
  (:require [runtara.core :as wf]))

(def config
  {:name "Order Re-Order"
   :durable true
   :inputs {:sku {:type :string :required true}
            :qty {:type :integer :required true}}})

(defn run [data]
  (let [order-total (* (:qty data) 2)
        _ ^{:id "log-stock-check"} (wf/log :info (str "SKU " (:sku data) " total=" order-total))
        _ (if (< (:qty data) 5)
            ^{:id "inventory-approval"} (wf/wait-for-signal {:timeout-ms 60000
                                 :response-schema {:approved {:type :boolean :required true}}})
            ^{:id "log-ok"} (wf/log :info "In stock"))]
    {:sku (:sku data) :status "ok" :total order-total}))
`;

const rectOf = (el: Element) => el.getBoundingClientRect();
const viewportZoom = () => {
	const style = document.querySelector('.svelte-flow__viewport')?.getAttribute('style') ?? '';
	const m = /scale\(([\d.]+)\)/.exec(style);
	return m ? Number(m[1]) : NaN;
};

describe('StudioCanvas: readable, in words, quiet until asked', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog(TEST_AGENTS);
	});

	it('writes every card in words: no ids, namespace or code; Yes / No pills; Starts and Done', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		await render(StudioCanvas, { flowGraph, height: 900 });
		await expect
			.poll(() => document.querySelector('[data-node-id="log-stock-check"]'))
			.not.toBeNull();
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-edge-pill"]').length)
			.toBeGreaterThanOrEqual(2);

		const canvasText =
			(document.querySelector('.svelte-flow__nodes')?.textContent ?? '') +
			(document.querySelector('.svelte-flow__edge-labels')?.textContent ?? '');
		expect(canvasText).not.toContain('log-stock-check');
		expect(canvasText).not.toContain('workflow.main');
		expect(canvasText).not.toMatch(/\(str|\[info\]|\(:|\(\*|\btrue\b|\bfalse\b|Output|nil/);

		expect(document.querySelector('[data-node-id="log-stock-check"]')?.textContent).toMatch(
			/Log stock check\s*Info · Writes to the log/
		);
		expect(document.querySelector('[data-node-id="log-ok"]')?.textContent).toContain(
			'Info · In stock'
		);
		expect(document.querySelector('[data-node-id="inventory-approval"]')?.textContent).toContain(
			'Waits for approved · up to 1 minute'
		);
		const start = document.querySelector('[data-testid="studio-node-start"]')!;
		expect(start.textContent?.replace(/\s+/g, ' ').trim()).toBe('Starts with qty, sku');
		const finish = document.querySelector('[data-testid="studio-node-finish"]')!;
		expect(finish.textContent?.replace(/\s+/g, ' ').trim()).toBe(
			'Done · returns sku, status, total'
		);
		const pills = [...document.querySelectorAll('[data-testid="studio-edge-pill"]')].map((p) =>
			p.textContent?.trim()
		);
		expect(pills).toEqual(expect.arrayContaining(['Yes', 'No']));
	});

	it('gives Starts, values, steps, Yes / no and Done one width on one centre line', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		await render(StudioCanvas, { flowGraph, height: 900 });
		await expect.poll(() => document.querySelector('[data-node-id="finish"]')).not.toBeNull();
		const spine = [
			'[data-testid="studio-node-start"]',
			'[data-testid="studio-node-binding"]',
			'[data-node-id="log-stock-check"]',
			'[data-testid="studio-node-branch-header"]',
			'[data-testid="studio-node-finish"]'
		].map((sel) => rectOf(document.querySelector(sel)!));
		for (const r of spine) {
			expect(Math.abs(r.width - spine[0].width)).toBeLessThan(0.5);
			expect(Math.abs(r.left + r.width / 2 - (spine[0].left + spine[0].width / 2))).toBeLessThan(
				0.5
			);
		}
	});

	it('opens fitted at a readable zoom, Starts at the top, centred on the main line', async () => {
		const flowGraph = await projectGraph(CONTAINERS_SOURCE, false);
		await render(StudioCanvas, { flowGraph, height: 560 });
		await expect
			.poll(() => document.querySelector('[data-testid="studio-node-start"]'))
			.not.toBeNull();
		await expect.poll(viewportZoom).toBeGreaterThanOrEqual(0.8);
		const canvas = rectOf(document.querySelector('[data-testid="studio-canvas"]')!);
		const start = rectOf(document.querySelector('[data-testid="studio-node-start"]')!);
		expect(start.top).toBeGreaterThanOrEqual(canvas.top);
		expect(start.top).toBeLessThan(canvas.top + 80);
		expect(Math.abs(start.left + start.width / 2 - (canvas.left + canvas.width / 2))).toBeLessThan(
			2
		);
		// Edge to edge: no box in a box.
		const style = getComputedStyle(document.querySelector('[data-testid="studio-canvas"]')!);
		expect(style.borderTopWidth).toBe('0px');
		expect(style.borderTopLeftRadius).toBe('0px');
	});

	it('honours a saved viewport', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		await render(StudioCanvas, {
			flowGraph,
			height: 600,
			initialViewport: { x: 10, y: 20, zoom: 0.5 }
		});
		await expect
			.poll(() => document.querySelector('[data-testid="studio-node-start"]'))
			.not.toBeNull();
		await new Promise((r) => setTimeout(r, 50));
		expect(viewportZoom()).toBe(0.5);
	});

	it('keeps "+" in the DOM but hidden until its line is hovered or it has focus; passes where it was clicked', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		const onInsertAt = vi.fn<OnInsertAt>();
		await render(StudioCanvas, { flowGraph, height: 900, onInsertAt });
		await expect
			.poll(() => document.querySelectorAll('button[aria-label="Insert step"]').length)
			.toBeGreaterThan(3);
		const buttons = [
			...document.querySelectorAll<HTMLButtonElement>('button[aria-label="Insert step"]')
		];
		for (const b of buttons) expect(getComputedStyle(b).opacity).toBe('0');

		const hit = document.querySelector('[data-testid="studio-edge-hit"]')!;
		hit.dispatchEvent(new PointerEvent('pointerenter'));
		const edgeG = hit.closest('.svelte-flow__edge')!;
		const edgeId = edgeG.getAttribute('data-id');
		const hovered = document.querySelector<HTMLButtonElement>(
			`[data-testid="studio-edge-plus"][data-edge-id="${edgeId}"] button[aria-label="Insert step"]`
		)!;
		await expect.poll(() => getComputedStyle(hovered).opacity).toBe('1');
		const others = buttons.filter((b) => b !== hovered);
		expect(getComputedStyle(others[0]).opacity).toBe('0');

		others[1].focus();
		await expect.poll(() => getComputedStyle(others[1]).opacity).toBe('1');

		others[1].click();
		expect(onInsertAt).toHaveBeenCalledTimes(1);
		const [anchor, at] = onInsertAt.mock.calls[0];
		expect(anchor.kind).toBeDefined();
		const r = rectOf(others[1]);
		expect(at?.x).toBeCloseTo(r.left + r.width / 2, 0);
		expect(at?.y).toBeCloseTo(r.top + r.height / 2, 0);
	});

	it('draws data flow only for the focused step, in one neutral ink, labelled with the field', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		const screen = await render(StudioCanvas, { flowGraph, height: 900, hoveredNodeId: null });
		await expect.poll(() => document.querySelector('[data-node-id="finish"]')).not.toBeNull();
		expect(document.querySelectorAll('[data-testid="studio-edge-dataflow"]').length).toBe(0);

		await screen.rerender({ selectedNodeId: 'log-stock-check', hoveredNodeId: null });
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-edge-dataflow"]').length)
			.toBeGreaterThan(0);
		const strokes = new Set<string>();
		for (const g of document.querySelectorAll('[data-testid="studio-edge-dataflow"]')) {
			const touches =
				g.getAttribute('data-from-node') === 'log-stock-check' ||
				g.getAttribute('data-to-node') === 'log-stock-check';
			expect(touches).toBe(true);
			const path = g.querySelector('path')!;
			strokes.add(getComputedStyle(path).stroke);
			expect(getComputedStyle(path).strokeDasharray).not.toBe('none');
		}
		expect([...strokes]).toEqual(['rgb(82, 82, 91)']);
		const labels = [...document.querySelectorAll('[data-testid="studio-edge-dataflow-label"]')].map(
			(l) => l.textContent?.trim()
		);
		expect(labels).toEqual(expect.arrayContaining(['sku', 'order-total']));
		expect(labels).not.toContain('data');
	});

	it('never crosses a note card with a data-flow arc', async () => {
		const flowGraph = await projectGraph(WORDS_SOURCE, true);
		for (const n of flowGraph.nodes) {
			if (n.id === 'log-stock-check' || n.id === 'order-total' || n.kind === 'Start') {
				n.note = 'A note beside the step, long enough to take a couple of lines here.';
			}
		}
		await render(StudioCanvas, { flowGraph, height: 900, selectedNodeId: 'log-stock-check' });
		await expect
			.poll(() => document.querySelectorAll('[data-testid="studio-edge-dataflow"] path').length)
			.toBeGreaterThan(0);
		const notes = [...document.querySelectorAll('[data-testid="studio-note-card"]')].map(rectOf);
		expect(notes.length).toBe(3);
		for (const path of document.querySelectorAll('[data-testid="studio-edge-dataflow"] path')) {
			const p = rectOf(path);
			for (const n of notes) {
				const apart =
					p.right <= n.left || n.right <= p.left || p.bottom <= n.top || n.bottom <= p.top;
				expect(apart).toBe(true);
			}
		}
	});

	it('selects the right-clicked step, and outlines a selected container solid like a card', async () => {
		const flowGraph = await projectGraph(CONTAINERS_SOURCE, false);
		const onSelectNode = vi.fn();
		const onNodeContextMenu = vi.fn();
		const screen = await render(StudioCanvas, {
			flowGraph,
			height: 700,
			onSelectNode,
			onNodeContextMenu
		});
		await expect.poll(() => document.querySelector('[data-node-id="try-log"]')).not.toBeNull();
		const target = document.querySelector('[data-node-id="try-log"]')!;
		target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
		await expect.poll(() => onNodeContextMenu.mock.calls.length).toBe(1);
		expect(onNodeContextMenu.mock.calls[0][0]).toBe('try-log');
		expect(onSelectNode).toHaveBeenLastCalledWith('try-log');

		await screen.rerender({ selectedNodeId: 'split-items' });
		const box = document.querySelector('[data-node-id="split-items"]')!;
		await expect.poll(() => getComputedStyle(box).borderTopStyle).toBe('solid');
		const other = document.querySelector('[data-node-id="poll-loop"]')!;
		expect(getComputedStyle(other).borderTopStyle).toBe('dashed');
	});

	it('invites the first step on a workflow with only Start and Done', async () => {
		const empty = await projectGraph(
			`(ns spec.empty\n  (:require [runtara.core :as wf]))\n\n(def config\n  {:name "Empty"})\n\n(defn run [data]\n  {:ok true})\n`,
			true
		);
		const onInsertAt = vi.fn();
		const screen = await render(StudioCanvas, { flowGraph: empty, height: 560, onInsertAt });
		const prompt = screen.getByTestId('studio-first-step');
		await expect.element(prompt).toBeVisible();
		await prompt.getByRole('button', { name: '+ Add the first step' }).click();
		const [anchor, at] = onInsertAt.mock.calls[0] as [{ kind: string }, { x: number; y: number }];
		expect(typeof anchor.kind).toBe('string');
		expect(Number.isFinite(at.x) && Number.isFinite(at.y)).toBe(true);
		await screen.unmount();

		const withSteps = await projectGraph(SMOKE_SOURCE, true);
		const second = await render(StudioCanvas, { flowGraph: withSteps, height: 560 });
		await expect.element(second.getByTestId('studio-first-step')).not.toBeInTheDocument();
		await second.unmount();
	});

	it('renders a pure fallback chip inside an empty Try catch slot when slotReturns is present', async () => {
		const span = { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 };
		const onSelectNode = vi.fn();
		const flowGraph: FlowGraphView = {
			workflowName: 'slot-return-canvas',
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
					id: 'try-1',
					named: false,
					kind: 'Try',
					label: 'try-1',
					span,
					isContainer: true,
					children: ['notify'],
					slotReturns: {
						'catch:else': {
							exprSource: '{:orderId (:orderId f) :notified false}',
							span
						}
					},
					detail: { kind: 'try', errorVar: 'err', hasElse: true }
				},
				{
					id: 'notify',
					runtimeStepId: 'notify',
					named: true,
					kind: 'Log',
					label: 'notify',
					span,
					parentId: 'try-1',
					slot: 'body',
					detail: { kind: 'log', level: 'info', message: '"sent"', breakpoint: false }
				},
				{
					id: 'finish',
					kind: 'Finish',
					label: 'Output',
					span,
					detail: { kind: 'finish', returnExpr: 'try-1' }
				}
			],
			edges: [
				{ id: 'e1', from: 'start', to: 'try-1', kind: 'next' },
				{
					id: 'e2',
					from: 'try-1',
					to: 'notify',
					kind: 'next',
					label: 'body',
					insertAnchor: { kind: 'intoSlot', containerNodeId: 'try-1', slot: 'body' }
				},
				{ id: 'e3', from: 'notify', to: 'try-1', kind: 'join' },
				{ id: 'e4', from: 'try-1', to: 'finish', kind: 'next' }
			]
		};

		await render(StudioCanvas, { flowGraph, height: 560, onSelectNode });
		await expect
			.poll(() => document.querySelector('[data-testid="studio-slot-return"]'), { timeout: 5000 })
			.not.toBeNull();
		const chip = document.querySelector<HTMLButtonElement>('[data-testid="studio-slot-return"]')!;
		expect(chip.getAttribute('data-slot')).toBe('catch:else');
		expect(chip.textContent?.trim()).toBe('returns orderId, notified');
		chip.click();
		expect(onSelectNode).toHaveBeenCalledWith('try-1');
	});
});
