import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { ReplEvalRequest, ReplEvalResponse, RunDetail, RunStep } from '#lib/api/types.js';
import { LispStudioState } from '../studio.svelte';
import {
	ensureWasmLoaded,
	evaluateLispExpression,
	projectLispFlowGraph,
	setAgentCatalog
} from '../wasm';
import { expandDefnHelperCalls, extractHelperName, parseDefnHelpers } from './repl-helpers';
import { ReplSessionState } from './repl.svelte';

const SMOKE_LISP_SOURCE = `(ns spec.repl-smoke
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "REPL Smoke"
   :durable true
   :inputs {:orderId {:type :string :required true :example "ord-42"}
            :amount {:type :number :required true :example 100}}
   :state {:stage {:type :string}}
   :variables {:taxRate {:type :number :value 0.1}}})

(defn- format-tag [order-id]
  (str/upper-case (str/trim order-id)))

(defn run [data {:keys [variables]}]
  (let [tag (format-tag (:orderId data))
        tax (* (:amount data) (:taxRate variables))
        total (+ (:amount data) tax)
        _ ^{:id "log-total"} (wf/log :info (str "Order " tag " total=" total))
        _ ^{:id "mark-processed"} (wf/set-state {:stage "processed"})]
    {:tag tag :total total}))
`;

describe('ReplSessionState (Chromium browser)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog([]);
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('evaluates expressions, tracks locals/helpers/state/permissions, and preserves them across errors', async () => {
		const session = new ReplSessionState();
		const capturedRequests: ReplEvalRequest[] = [];

		vi.spyOn(core, 'replEval').mockImplementation((req) => {
			capturedRequests.push(req);
			if (req.source === '(def x 7)') {
				return Promise.resolve({
					success: true,
					value: 7,
					binding: { name: 'x', value: 7 },
					state: req.state ?? {},
					compileMs: 2,
					execMs: 1
				} satisfies ReplEvalResponse);
			}
			if (req.source === '(defn- dbl [n] (* n 2))') {
				return Promise.resolve({
					success: true,
					value: null,
					helperAdded: 'dbl',
					state: req.state ?? {},
					compileMs: 3,
					execMs: 1
				} satisfies ReplEvalResponse);
			}
			if (req.source === '(wf/set-state {:stage "processed"})') {
				return Promise.resolve({
					success: true,
					value: { stage: 'processed' },
					state: { ...(req.state ?? {}), stage: 'processed' },
					trace: [{ kind: 'set-state', payload: { message: 'stage=processed' } }],
					compileMs: 2,
					execMs: 1
				} satisfies ReplEvalResponse);
			}
			if (req.source === '(+ 1') {
				return Promise.resolve({
					success: false,
					error: 'Unexpected EOF',
					compileMs: 1,
					execMs: 0
				} satisfies ReplEvalResponse);
			}
			if (req.source === 'boom-500') {
				return Promise.reject(new ApiRequestError(500, 'repl_unavailable', 'REPL sandbox failed'));
			}
			return Promise.resolve({
				success: true,
				value: 42,
				state: req.state ?? {},
				compileMs: 4,
				execMs: 2
			} satisfies ReplEvalResponse);
		});

		await session.evaluate('(def x 7)');
		expect(session.locals.x).toBe(7);
		expect(capturedRequests[0].permissions).toBeUndefined();

		session.permissions = { connections: 'declared', publicHttp: 'none' };
		await session.evaluate('(defn- dbl [n] (* n 2))');
		expect(session.helpers.some((h) => h.includes('defn- dbl'))).toBe(true);
		expect(capturedRequests[1].permissions).toEqual({
			connections: 'declared',
			publicHttp: 'none'
		});

		await session.evaluate('(wf/set-state {:stage "processed"})');
		expect(session.state.stage).toBe('processed');

		// Failed eval preserves locals, state, helpers
		const failRes = await session.evaluate('(+ 1');
		expect(failRes?.success).toBe(false);
		expect(session.errorMessage).toContain('Unexpected EOF');
		expect(session.locals.x).toBe(7);
		expect(session.state.stage).toBe('processed');
		expect(session.helpers.some((h) => h.includes('defn- dbl'))).toBe(true);

		// HTTP 500 error preserves locals, state, helpers
		const errRes = await session.evaluate('boom-500');
		expect(errRes).toBeNull();
		expect(session.errorMessage).toContain('REPL sandbox failed');
		expect(session.locals.x).toBe(7);
		expect(session.state.stage).toBe('processed');

		// Subsequent success clears errorMessage and carries persisted context
		const okRes = await session.evaluate('(* x 6)');
		expect(okRes?.value).toBe(42);
		expect(session.errorMessage).toBeNull();
		const lastReq = capturedRequests[capturedRequests.length - 1];
		expect(lastReq.locals?.x).toBe(7);
		expect(lastReq.state?.stage).toBe('processed');
		expect(lastReq.helpers?.some((h) => h.includes('defn- dbl'))).toBe(true);

		// Reset clears locals, state, session helpers, permissions, lastResponse, errorMessage
		session.reset(null);
		expect(session.locals).toEqual({});
		expect(session.state).toEqual({});
		expect(session.helpers).toEqual([]);
		expect(session.permissions).toBeNull();
		expect(session.lastResponse).toBeNull();
		expect(session.errorMessage).toBeNull();
	});

	it('seeds step context with buildReplStepContext (tag/tax/total), overlays replay run state, and never mutates LispStudioState', async () => {
		const studio = new LispStudioState();
		await studio.initFromSource(SMOKE_LISP_SOURCE, null, {
			workflowId: 'wf_smoke',
			workflowName: 'REPL Smoke',
			version: 1
		});
		const beforeSource = studio.lispSource;
		expect(studio.dirty).toBe(false);

		const proj = await projectLispFlowGraph(SMOKE_LISP_SOURCE);
		expect(proj.success).toBe(true);
		if (!proj.success) throw new Error('Expected flowGraph projection to succeed');
		const flowGraph = proj.flowGraph;

		const session = new ReplSessionState();
		const calls: ReplEvalRequest[] = [];
		vi.spyOn(core, 'replEval').mockImplementation((req) => {
			calls.push(req);
			return Promise.resolve({
				success: true,
				value: null,
				state: req.state ?? {},
				compileMs: 3,
				execMs: 1
			});
		});

		// 1. Test step in REPL on log-total
		await session.seedFromStep({
			lispSource: studio.lispSource,
			flowGraph,
			nodeId: 'log-total'
		});

		expect(session.open).toBe(true);
		expect(calls).toHaveLength(1);
		expect(calls[0].requires?.some((r) => r.namespace === 'runtara.core')).toBe(true);
		expect(calls[0].helpers?.some((h) => h.includes('format-tag'))).toBe(true);
		expect(calls[0].locals?.tag).toBe('ORD-42');
		expect(calls[0].locals?.tax).toBe(10);
		expect(calls[0].locals?.total).toBe(110);
		expect(calls[0].variables?.taxRate).toBe(0.1);
		expect(calls[0].stateSchema?.stage).toBe('string');

		// 2. Replay from run state overlays runDetail.inputs & runDetail.state & upstream outputs
		const runDetail: RunDetail = {
			id: 'run_replay_1',
			workflowId: 'wf_smoke',
			workflowName: 'REPL Smoke',
			spaceId: 'sp_1',
			spacePath: 'Ops',
			startedBy: 'Manual',
			startedByAt: 'Manual · 10:00',
			startedAt: '2026-11-28T00:00:00Z',
			durationMs: 42,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null,
			version: 1,
			inputs: {
				data: { orderId: '  vip-99 ', amount: 200 },
				variables: { taxRate: 0.2 }
			},
			state: { stage: 'processed' },
			stateUpdatedAt: '2026-11-28T00:00:01Z',
			failedStep: null,
			retriedAt: null,
			retriedFromStep: null,
			parentInstanceId: null,
			executionPhase: null,
			terminationType: null,
			suspensionReason: null,
			queueDurationSeconds: 0,
			processingOverheadSeconds: 0,
			maxMemoryMb: 32,
			guestOutput: null
		};
		const logNode = flowGraph.nodes.find((n) => n.id === 'log-total')!;
		const runSteps: Record<string, RunStep> = {
			[logNode.runtimeStepId!]: {
				stepId: logNode.runtimeStepId!,
				number: 1,
				stepName: 'log-total',
				stepType: 'Log',
				kindLabel: 'Log',
				named: true,
				status: 'completed',
				startedAt: '2026-11-28T00:00:00Z',
				durationMs: 5,
				inputs: { message: 'Order VIP-99 total=240' },
				outputs: { logged: true },
				error: null,
				connection: null,
				attempts: []
			}
		};

		await session.seedFromStep({
			lispSource: studio.lispSource,
			flowGraph,
			nodeId: 'mark-processed',
			runDetail,
			runSteps
		});

		expect(calls).toHaveLength(2);
		expect(calls[1].data).toEqual({ orderId: '  vip-99 ', amount: 200 });
		expect(calls[1].variables?.taxRate).toBe(0.2);
		expect(calls[1].state).toEqual({ stage: 'processed' });
		expect(calls[1].locals?.tag).toBe('VIP-99');
		expect(calls[1].locals?.tax).toBe(40);
		expect(calls[1].locals?.total).toBe(240);

		// Zero mutation to LispStudioState
		expect(studio.lispSource).toBe(beforeSource);
		expect(studio.dirty).toBe(false);
	});

	it('seeds DATAFLOW_SHADOWING_LISP_SOURCE (a-out, x === 150), upstream effectful->pure transforms, non-leakage, shadowing, destructuring, and resets state on non-replay', async () => {
		vi.spyOn(core, 'replEval').mockImplementation((req) =>
			Promise.resolve({
				success: true,
				value: null,
				state: req.state ?? {},
				compileMs: 1,
				execMs: 1
			})
		);

		const makeStep = (stepId: string, outputs: unknown): RunStep => ({
			stepId,
			number: 1,
			stepName: stepId,
			stepType: 'GetState',
			kindLabel: 'Get State',
			named: true,
			status: 'completed',
			startedAt: '2026-11-28T00:00:00Z',
			durationMs: 2,
			inputs: {},
			outputs,
			error: null,
			connection: null,
			attempts: []
		});

		// 1. DATAFLOW_SHADOWING_LISP_SOURCE: res -> a-out -> shadowed inner x === 150
		const dfSource = `(ns spec.df-shadow
  (:require [runtara.core :as wf]))

(def config
  {:name "Dataflow Shadowing"
   :durable true
   :inputs {:payload {:type :object :required true :example {:a 5}}
            :items {:type :array :required true :example ["first" "second" "third"]}}
   :state {:summary {:type :string}}})

(defn run [data]
  (let [{:keys [a b] :or {b 10}} (:payload data)
        [head & tail] (:items data)
        x (+ a b)
        y (* x 2)
        z (+ y 1)
        res (let [branch-a (future (do ^{:id "df-log-a"} (wf/log :info (str "Branch A " head)) {:val z})) branch-b (future (do ^{:id "df-log-b"} (wf/log :info (str "Branch B " (count tail))) {:sum (+ a b)}))] {:a @branch-a :b @branch-b})
        a-out (:a res)
        x (+ (:val a-out) 100)
        _ ^{:id "df-set-state"} (wf/set-state {:summary (str "x=" x ",b=" (:sum (:b res)))})
        st (wf/get-state)]
    {:x x :z z :head head :tail tail :summary (:summary st)}))
`;
		const dfProj = await projectLispFlowGraph(dfSource);
		expect(dfProj.success).toBe(true);
		if (!dfProj.success) throw new Error('dfProj failed');
		const parallelId = dfProj.flowGraph.nodes.find((n) => n.kind === 'Parallel')!.id;

		const dfSession = new ReplSessionState();
		await dfSession.seedFromStep({
			lispSource: dfSource,
			flowGraph: dfProj.flowGraph,
			nodeId: 'df-set-state',
			runDetail: {
				id: 'run_df',
				workflowId: 'wf_df',
				workflowName: 'Dataflow Shadowing',
				spaceId: 'sp_1',
				spacePath: 'Ops',
				startedBy: 'Manual',
				startedByAt: 'Manual',
				startedAt: '2026-11-28T00:00:00Z',
				durationMs: 10,
				status: 'completed',
				statusText: 'Finished',
				decisionId: null,
				runLabel: null,
				version: 1,
				inputs: { data: { payload: { a: 5 }, items: ['first', 'second', 'third'] } },
				state: { summary: 'prev' },
				stateUpdatedAt: null,
				failedStep: null,
				retriedAt: null,
				retriedFromStep: null,
				parentInstanceId: null,
				executionPhase: null,
				terminationType: null,
				suspensionReason: null,
				queueDurationSeconds: 0,
				processingOverheadSeconds: 0,
				maxMemoryMb: 32,
				guestOutput: null
			},
			runSteps: {
				// A group of futures records no step of its own; its value is read by its node id.
				[parallelId]: makeStep(parallelId, { a: { val: 50 }, b: { sum: 15 } }),
				'df-log-a': makeStep('df-log-a', { logged: true }),
				'df-log-b': makeStep('df-log-b', { logged: true })
			}
		});
		expect(dfSession.locals['a-out']).toEqual({ val: 50 });
		expect(dfSession.locals.x).toBe(150);
		expect(dfSession.locals.y).toBe(30);
		expect(dfSession.locals.z).toBe(31);
		expect(dfSession.state).toEqual({ summary: 'prev' });

		// Non-replay seedFromStep resets stale replay state to {}
		await dfSession.seedFromStep({
			lispSource: dfSource,
			flowGraph: dfProj.flowGraph,
			nodeId: 'df-set-state'
		});
		expect(dfSession.state).toEqual({});

		// 2. Upstream effectful let -> pure let transform
		const effToPureSource = `(ns spec.eff-pure
  (:require [runtara.core :as wf]
            [runtara.string :as str]))
(def config {:name "Eff Pure" :durable true})
(defn run [data]
  (let [st ^{:id "get-s"} (wf/get-state {})
        stage-upper (str/upper-case (:stage st))
        _ ^{:id "log-stage"} (wf/log :info stage-upper)]
    {:stage stage-upper}))
`;
		const effProj = await projectLispFlowGraph(effToPureSource);
		expect(effProj.success).toBe(true);
		if (!effProj.success) throw new Error('effProj failed');
		const getSNode = effProj.flowGraph.nodes.find((n) => n.id === 'get-s')!;
		const effSession = new ReplSessionState();
		await effSession.seedFromStep({
			lispSource: effToPureSource,
			flowGraph: effProj.flowGraph,
			nodeId: 'log-stage',
			runSteps: {
				[getSNode.runtimeStepId!]: makeStep(getSNode.runtimeStepId!, { stage: 'processed' })
			}
		});
		expect(effSession.locals.st).toEqual({ stage: 'processed' });
		expect(effSession.locals['stage-upper']).toBe('PROCESSED');

		// 3. Sibling branch non-leakage
		const branchSource = `(ns spec.branch-leak
  (:require [runtara.core :as wf]))
(def config {:name "Branch Leak" :durable true :inputs {:flag {:type :boolean}}})
(defn run [data]
  (if (:flag data)
    (let [branch-val ^{:id "get-then"} (wf/get-state {})]
      ^{:id "log-then"} (wf/log :info "then"))
    (let [_ ^{:id "log-else"} (wf/log :info "else")]
      {:ok true})))
`;
		const brProj = await projectLispFlowGraph(branchSource);
		expect(brProj.success).toBe(true);
		if (!brProj.success) throw new Error('brProj failed');
		const getThenNode = brProj.flowGraph.nodes.find((n) => n.id === 'get-then')!;
		const brSession = new ReplSessionState();
		await brSession.seedFromStep({
			lispSource: branchSource,
			flowGraph: brProj.flowGraph,
			nodeId: 'log-else',
			runSteps: {
				[getThenNode.runtimeStepId!]: makeStep(getThenNode.runtimeStepId!, { leaked: true })
			}
		});
		expect(brSession.locals['branch-val']).toBeUndefined();

		// 4. Shadowed pure binding over earlier effectful binding
		const shadowEffSource = `(ns spec.shadow-eff
  (:require [runtara.core :as wf]))
(def config {:name "Shadow Eff" :durable true})
(defn run [data]
  (let [x ^{:id "s1"} (wf/get-state {})
        x 42
        _ ^{:id "log-x"} (wf/log :info (str x))]
    {:x x}))
`;
		const seProj = await projectLispFlowGraph(shadowEffSource);
		expect(seProj.success).toBe(true);
		if (!seProj.success) throw new Error('seProj failed');
		const s1Node = seProj.flowGraph.nodes.find((n) => n.id === 's1')!;
		const seSession = new ReplSessionState();
		await seSession.seedFromStep({
			lispSource: shadowEffSource,
			flowGraph: seProj.flowGraph,
			nodeId: 'log-x',
			runSteps: {
				[s1Node.runtimeStepId!]: makeStep(s1Node.runtimeStepId!, { old: true })
			}
		});
		expect(seSession.locals.x).toBe(42);

		// 5. Effectful single-key map destructuring & vector destructuring
		const destrSource = `(ns spec.eff-destr
  (:require [runtara.core :as wf]))
(def config {:name "Eff Destr" :durable true})
(defn run [data]
  (let [{:keys [stage]} ^{:id "get-s"} (wf/get-state {})
        [first-item second-item] ^{:id "get-v"} (wf/get-state {})
        _ ^{:id "log-destr"} (wf/log :info (str stage first-item second-item))]
    {:stage stage :first first-item :second second-item}))
`;
		const destrProj = await projectLispFlowGraph(destrSource);
		expect(destrProj.success).toBe(true);
		if (!destrProj.success) throw new Error('destrProj failed');
		const gsNode = destrProj.flowGraph.nodes.find((n) => n.id === 'get-s')!;
		const gvNode = destrProj.flowGraph.nodes.find((n) => n.id === 'get-v')!;
		const destrSession = new ReplSessionState();
		await destrSession.seedFromStep({
			lispSource: destrSource,
			flowGraph: destrProj.flowGraph,
			nodeId: 'log-destr',
			runSteps: {
				[gsNode.runtimeStepId!]: makeStep(gsNode.runtimeStepId!, { stage: 'ready' }),
				[gvNode.runtimeStepId!]: makeStep(gvNode.runtimeStepId!, ['alpha', 'beta'])
			}
		});
		expect(destrSession.locals.stage).toBe('ready');
		expect(destrSession.locals['first-item']).toBe('alpha');
		expect(destrSession.locals['second-item']).toBe('beta');
	});

	it('guards concurrent evaluate() calls against out-of-order responses and clears lastResponse on transport error', async () => {
		const session = new ReplSessionState();
		let resolveFirst!: (v: ReplEvalResponse) => void;
		let resolveSecond!: (v: ReplEvalResponse) => void;
		let rejectErr!: (e: Error) => void;

		vi.spyOn(core, 'replEval').mockImplementation((req) => {
			if (req.source === 'first') {
				return new Promise((resolve) => {
					resolveFirst = resolve;
				});
			}
			if (req.source === 'second') {
				return new Promise((resolve) => {
					resolveSecond = resolve;
				});
			}
			if (req.source === 'err') {
				return new Promise((_resolve, reject) => {
					rejectErr = reject;
				});
			}
			return Promise.resolve({
				success: true,
				value: 99,
				state: req.state ?? {},
				compileMs: 1,
				execMs: 1
			});
		});

		// Case A: 'second' resolves before 'first' -> 'first' must not overwrite 'second'
		const p1 = session.evaluate('first');
		const p2 = session.evaluate('second');
		expect(session.evaluating).toBe(true);

		resolveSecond({
			success: true,
			value: 2,
			state: { k: 'second' },
			compileMs: 1,
			execMs: 1
		});
		await p2;
		expect(session.lastResponse?.value).toBe(2);
		expect(session.state).toEqual({ k: 'second' });
		expect(session.evaluating).toBe(false); // latest in-flight finished

		resolveFirst({
			success: true,
			value: 1,
			state: { k: 'first' },
			compileMs: 1,
			execMs: 1
		});
		await p1;
		expect(session.lastResponse?.value).toBe(2);
		expect(session.state).toEqual({ k: 'second' });

		// Case B: 'first' resolves while a newer eval is still in flight -> evaluating stays true
		const p3 = session.evaluate('first');
		const p4 = session.evaluate('second');
		resolveFirst({
			success: true,
			value: 1,
			state: { k: 'stale' },
			compileMs: 1,
			execMs: 1
		});
		await p3;
		expect(session.evaluating).toBe(true);
		resolveSecond({
			success: true,
			value: 20,
			state: { k: 'fresh' },
			compileMs: 1,
			execMs: 1
		});
		await p4;
		expect(session.evaluating).toBe(false);
		expect(session.lastResponse?.value).toBe(20);
		expect(session.state).toEqual({ k: 'fresh' });

		// Case C: transport error clears stale lastResponse
		const pErr = session.evaluate('err');
		rejectErr(new Error('500 boom'));
		await pErr;
		expect(session.lastResponse).toBeNull();
		expect(session.errorMessage).toContain('500 boom');

		// Case D: seedFromStep with empty expr cancels an earlier in-flight evaluate()
		let resolveSlow!: (v: ReplEvalResponse) => void;
		vi.spyOn(core, 'replEval').mockImplementationOnce(
			() =>
				new Promise((resolve) => {
					resolveSlow = resolve;
				})
		);
		const slowPromise = session.evaluate('slow-eval');
		expect(session.evaluating).toBe(true);

		const seedRes = await session.seedFromStep({
			lispSource: SMOKE_LISP_SOURCE,
			flowGraph: null,
			nodeId: 'non-existent-node'
		});
		expect(seedRes).toBeNull();
		expect(session.evaluating).toBe(false);
		expect(session.lastResponse).toBeNull();

		resolveSlow({
			success: true,
			value: 'stale-val',
			binding: { name: 'staleVar', value: 123 },
			state: { fresh: false, stale: true },
			compileMs: 1,
			execMs: 1
		});
		await slowPromise;
		expect(session.evaluating).toBe(false);
		expect(session.lastResponse).toBeNull();
		expect(session.state).toEqual({});
		expect(session.locals.staleVar).toBeUndefined();
	});

	it('parses and expands commented, docstring, and destructuring-param defn- helpers', async () => {
		const helpers = [
			'; leading comment\n(defn- foo [x] (+ x 1))',
			'(defn- bar [x] (+ x 2)) ; trailing comment',
			'(defn- fdoc "adds ten" [x] (+ x 10))',
			'(defn- sum-pair [{:keys [a b]}] (+ a b))',
			'(defn- add1 [x] (+ x 1))'
		];

		expect(extractHelperName(helpers[0])).toBe('foo');
		expect(extractHelperName(helpers[1])).toBe('bar');
		expect(extractHelperName(helpers[2])).toBe('fdoc');
		expect(extractHelperName(helpers[3])).toBe('sum-pair');

		const map = parseDefnHelpers(helpers);
		expect(map.has('foo')).toBe(true);
		expect(map.has('bar')).toBe(true);
		expect(map.has('fdoc')).toBe(true);
		expect(map.get('sum-pair')?.params).toEqual(['{:keys [a b]}']);

		const expandedCommented = expandDefnHelperCalls('; add one\n(foo 5)', map);
		expect(expandedCommented).toContain('(let [repl-arg-');
		expect(expandedCommented).toContain('(+ x 1)');
		const resFoo = await evaluateLispExpression(expandedCommented, {
			data: {},
			variables: {},
			run: {},
			bindings: {}
		});
		expect(resFoo.success && resFoo.value).toBe(6);

		const expandedDoc = expandDefnHelperCalls('(fdoc 5)', map);
		expect(expandedDoc).toContain('(+ x 10)');
		const resDoc = await evaluateLispExpression(expandedDoc, {
			data: {},
			variables: {},
			run: {},
			bindings: {}
		});
		expect(resDoc.success && resDoc.value).toBe(15);

		const expandedDestr = expandDefnHelperCalls('(sum-pair {:a 3 :b 4})', map);
		expect(expandedDestr).toContain('{:keys [a b]} repl-arg-');
		expect(expandedDestr).toContain('(+ a b)');
		const resDestr = await evaluateLispExpression(expandedDestr, {
			data: {},
			variables: {},
			run: {},
			bindings: {}
		});
		expect(resDestr.success && resDestr.value).toBe(7);

		const expandedSet = expandDefnHelperCalls('#{(add1 1) (add1 2)}', map);
		expect(expandedSet.startsWith('#{')).toBe(true);
		expect(expandedSet).not.toContain('(add1');
		const resSet = await evaluateLispExpression(expandedSet, {
			data: {},
			variables: {},
			run: {},
			bindings: {}
		});
		expect(resSet.success).toBe(true);
		if (resSet.success) {
			expect(
				Array.isArray(resSet.value) ? [...(resSet.value as number[])].sort() : resSet.value
			).toEqual([2, 3]);
		}
	});
});
