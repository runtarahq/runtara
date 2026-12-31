import { beforeAll, describe, expect, it } from 'vitest';
import { projectLispFlowGraph } from '../wasm';
import { ensureWasmLoaded } from '../wasm';
import {
	collectInScopeNamesFromGraph,
	evaluateBindingChainPreview,
	extractBindingNamesFromPattern,
	normalizeStringInputExpr,
	toPatchNumber
} from './inspector-helpers';

describe('inspector-helpers', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});
	it('toPatchNumber handles string | number | null | undefined safely', () => {
		expect(toPatchNumber(undefined, '')).toBeUndefined();
		expect(toPatchNumber(undefined, null)).toBeUndefined();
		expect(toPatchNumber(undefined, undefined)).toBeUndefined();
		expect(toPatchNumber(undefined, 7)).toBe(7);
		expect(toPatchNumber(undefined, ' 42 ')).toBe(42);
		expect(toPatchNumber(7, 7)).toBeUndefined();
		expect(toPatchNumber(7, '7')).toBeUndefined();
		expect(toPatchNumber(7, null)).toBeNull();
		expect(toPatchNumber(7, '')).toBeNull();
		expect(toPatchNumber(7, 'abc')).toBeUndefined();
	});

	it('evaluateBindingChainPreview extracts map-destructured upstream binding keys', async () => {
		const source = `(ns spec.destructure
  (:require [runtara.core :as wf]))

(def config {:name "Destructure"})

(defn run [data]
  (let [{:keys [m n]} {:m 3 :n 4}
        e (+ m n)]
    e))
`;
		const projected = await projectLispFlowGraph(source);
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const preview = await evaluateBindingChainPreview(source, projected.flowGraph, 'e', '(+ m n)');
		expect(preview).toEqual({ ok: true, value: 7, formatted: '7' });
	});

	it('evaluateBindingChainPreview honors :or defaults when destructured keys are absent', async () => {
		const source = `(ns spec.destructure-or
  (:require [runtara.core :as wf]))

(def config {:name "Destructure Or"})

(defn run [data]
  (let [{:keys [m n] :or {n 7}} {:m 3}
        e (+ m n)]
    e))
`;
		const projected = await projectLispFlowGraph(source);
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const preview = await evaluateBindingChainPreview(source, projected.flowGraph, 'e', '(+ m n)');
		expect(preview).toEqual({ ok: true, value: 10, formatted: '10' });
	});

	it('evaluateBindingChainPreview evaluates :or default expressions with outer bindings', async () => {
		const source = `(ns spec.destructure-or-expr
  (:require [runtara.core :as wf]))

(def config {:name "Destructure Or Expr"})

(defn run [data]
  (let [base 3
        {:keys [m n] :or {n (+ base 4)}} {:m 3}
        e (+ m n)]
    e))
`;
		const projected = await projectLispFlowGraph(source);
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const preview = await evaluateBindingChainPreview(source, projected.flowGraph, 'e', '(+ m n)');
		expect(preview).toEqual({ ok: true, value: 10, formatted: '10' });
	});

	it('evaluateBindingChainPreview extracts positional vector destructuring and & rest', async () => {
		const source = `(ns spec.destructure-vec
  (:require [runtara.core :as wf]))

(def config {:name "Destructure Vec"})

(defn run [data]
  (let [[a b] [10 20]
        e (+ a b)]
    e))
`;
		const projected = await projectLispFlowGraph(source);
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const preview = await evaluateBindingChainPreview(source, projected.flowGraph, 'e', '(+ a b)');
		expect(preview).toEqual({ ok: true, value: 30, formatted: '30' });

		const restSource = `(ns spec.destructure-vec-rest
  (:require [runtara.core :as wf]))

(def config {:name "Destructure Vec Rest"})

(defn run [data]
  (let [[head _ & tail] [10 20 30 40]
        e (+ head (count tail))]
    e))
`;
		const restProjected = await projectLispFlowGraph(restSource);
		expect(restProjected.success).toBe(true);
		if (!restProjected.success) return;

		const restPreview = await evaluateBindingChainPreview(
			restSource,
			restProjected.flowGraph,
			'e',
			'(+ head (count tail))'
		);
		expect(restPreview).toEqual({ ok: true, value: 12, formatted: '12' });
	});

	it('evaluateBindingChainPreview resolves shadowed and self-referential bindings to the active producer', async () => {
		const simpleShadowSource = `(ns spec.shadow-simple
  (:require [runtara.core :as wf]))

(def config {:name "Shadow Simple"})

(defn run [data]
  (let [x 10
        x 20
        e (+ x 2)]
    e))
`;
		const simpleProj = await projectLispFlowGraph(simpleShadowSource);
		expect(simpleProj.success).toBe(true);
		if (!simpleProj.success) return;

		const simplePreview = await evaluateBindingChainPreview(
			simpleShadowSource,
			simpleProj.flowGraph,
			'e',
			'(+ x 2)'
		);
		expect(simplePreview).toEqual({ ok: true, value: 22, formatted: '22' });

		const selfRefShadowSource = `(ns spec.shadow-self-ref
  (:require [runtara.core :as wf]))

(def config {:name "Shadow Self Ref"})

(defn run [data]
  (let [x 10
        x (+ x 5)
        e (+ x 2)]
    e))
`;
		const selfRefProj = await projectLispFlowGraph(selfRefShadowSource);
		expect(selfRefProj.success).toBe(true);
		if (!selfRefProj.success) return;

		const selfRefPreview = await evaluateBindingChainPreview(
			selfRefShadowSource,
			selfRefProj.flowGraph,
			'e',
			'(+ x 2)'
		);
		expect(selfRefPreview).toEqual({ ok: true, value: 17, formatted: '17' });

		const destructuredShadowSource = `(ns spec.shadow-destructure
  (:require [runtara.core :as wf]))

(def config {:name "Shadow Destructure"})

(defn run [data]
  (let [x 10
        {:keys [x y] :or {y (+ x 1)}} {:x 20}
        e (+ x y)]
    e))
`;
		const destructProj = await projectLispFlowGraph(destructuredShadowSource);
		expect(destructProj.success).toBe(true);
		if (!destructProj.success) return;

		const destructPreview = await evaluateBindingChainPreview(
			destructuredShadowSource,
			destructProj.flowGraph,
			'e',
			'(+ x y)'
		);
		expect(destructPreview).toEqual({ ok: true, value: 31, formatted: '31' });
	});

	it('evaluateBindingChainPreview recovers nested vector destructuring with comments before value', async () => {
		const commentSource = `(ns spec.nested-vec-comment
  (:require [runtara.core :as wf]))

(def config {:name "Nested Vec Comment"})

(defn run [data]
  (let [[{:keys [x] :or {x 5}} [y z]] ; inline comment before value
        [{} [10 20]]
        e (+ x y z)]
    e))
`;
		const projected = await projectLispFlowGraph(commentSource);
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const preview = await evaluateBindingChainPreview(
			commentSource,
			projected.flowGraph,
			'e',
			'(+ x y z)'
		);
		expect(preview).toEqual({ ok: true, value: 35, formatted: '35' });

		const stringSemiSource = `(ns spec.nested-vec-string-semi
  (:require [runtara.core :as wf]))

(def config {:name "Nested Vec String Semi"})

(defn run [data]
  (let [[{:keys [x] :or {x "a ; b"}} [y z]] ; "comment with ; and ]"
        [{} [10 20]]
        e (str x ":" (+ y z))]
    e))
`;
		const stringSemiProj = await projectLispFlowGraph(stringSemiSource);
		expect(stringSemiProj.success).toBe(true);
		if (!stringSemiProj.success) return;

		const stringSemiPreview = await evaluateBindingChainPreview(
			stringSemiSource,
			stringSemiProj.flowGraph,
			'e',
			'(str x ":" (+ y z))'
		);
		expect(stringSemiPreview).toEqual({ ok: true, value: 'a ; b:30', formatted: '"a ; b:30"' });
	});

	it('collectInScopeNamesFromGraph isolates sibling branches in futures and cond when Show bindings is OFF', async () => {
		const multiBranchSource = `(ns spec.graph-branch-isolation
  (:require [runtara.core :as wf]))

(def config {:name "Graph Branch Isolation"})

(defn run [data]
  (let [outerModel "gpt-4.1"
        parRes (let [a (future (let [parAModel "gpt-4o"
                             _ ^{:id "log-par-a"} (wf/log :info parAModel)]
                         parAModel)) b (future ^{:id "ai-par-b"} (wf/log :info "Parallel B"))] {:a @a :b @b})
        condRes (cond
                  (:first data)
                  (let [condArmModel "gpt-4o"
                        _ ^{:id "log-cond-0"} (wf/log :info condArmModel)]
                    condArmModel)
                  :else
                  ^{:id "ai-cond-else"} (wf/log :info "Cond Else"))]
    condRes))
`;
		const projected = await projectLispFlowGraph(multiBranchSource, undefined, {
			includePureBindings: false,
			includeHelpers: true
		});
		expect(projected.success).toBe(true);
		if (!projected.success) return;

		const aiParB = projected.flowGraph.nodes.find((n) => n.id === 'ai-par-b');
		expect(aiParB).toBeDefined();
		if (aiParB) {
			const scopeParB = collectInScopeNamesFromGraph(aiParB, projected.flowGraph);
			expect(scopeParB.outerModel).toBe(true);
			expect(scopeParB.parAModel).toBeUndefined();
			expect(scopeParB.condArmModel).toBeUndefined();
		}

		const aiCondElse = projected.flowGraph.nodes.find((n) => n.id === 'ai-cond-else');
		expect(aiCondElse).toBeDefined();
		if (aiCondElse) {
			const scopeCondElse = collectInScopeNamesFromGraph(aiCondElse, projected.flowGraph);
			expect(scopeCondElse.outerModel).toBe(true);
			expect(scopeCondElse.parRes).toBe(true);
			expect(scopeCondElse.parAModel).toBeUndefined();
			expect(scopeCondElse.condArmModel).toBeUndefined();
		}
	});

	it('collectInScopeNamesFromGraph excludes container-internal scope vars from subsequent nodes while keeping outer let bindings', async () => {
		const containerSource = `(ns spec.graph-container-scope-leak
  (:require [runtara.core :as wf]))

(def config
  {:name "Graph Container Scope Leak"
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [spRes ^{:id "split-items"} (map-indexed (fn [idx item] (do ^{:id "log-split"} (wf/log :info (str item ":" idx)) item)) (:items data))
        whRes ^{:id "poll-loop"} (loop [prev nil idx 0] (if (and (< idx 3) (< idx 2)) (recur ^{:id "ai-in-while"} (wf/log :info "Loop") (inc idx)) prev))
        tryRes (try
                 (fn []
                   ^{:id "log-try"} (wf/log :info "try body")
                   {:ok true})
                 (fn [err]
                   (cond
                     (= (:category err) "transient")
                     (do
                       ^{:id "log-catch"} (wf/log :warning (str err))
                       {:recovered true})
                     :else
                     {:recovered false})))
        sigRes ^{:id "wait-sig"
                  :on-wait (fn [sig]
                             ^{:id "log-on-wait"} (wf/log :info (str sig)))} (wf/wait-for-signal
                 {:timeout-ms 5000})
        aiRes ^{:id "ai-after-all"} (wf/log :info "After containers")]
    aiRes))
`;
		for (const includePureBindings of [true, false]) {
			const projected = await projectLispFlowGraph(containerSource, undefined, {
				includePureBindings,
				includeHelpers: true
			});
			expect(projected.success).toBe(true);
			if (!projected.success) return;

			const aiInWhile = projected.flowGraph.nodes.find((n) => n.id === 'ai-in-while');
			expect(aiInWhile).toBeDefined();
			if (aiInWhile) {
				const whileScope = collectInScopeNamesFromGraph(aiInWhile, projected.flowGraph);
				expect(whileScope.spRes).toBe(true);
				expect(whileScope.prev).toBe(true);
				expect(whileScope.idx).toBe(true);
				expect(whileScope.item).toBeUndefined();
			}

			const aiAfterAll = projected.flowGraph.nodes.find((n) => n.id === 'ai-after-all');
			expect(aiAfterAll).toBeDefined();
			if (aiAfterAll) {
				const afterScope = collectInScopeNamesFromGraph(aiAfterAll, projected.flowGraph);
				expect(afterScope.spRes).toBe(true);
				expect(afterScope.whRes).toBe(true);
				expect(afterScope.tryRes).toBe(true);
				expect(afterScope.sigRes).toBe(true);
				expect(afterScope.item).toBeUndefined();
				expect(afterScope.idx).toBeUndefined();
				expect(afterScope.prev).toBeUndefined();
				expect(afterScope.err).toBeUndefined();
				expect(afterScope.sig).toBeUndefined();
			}
		}

		// When an outer let binding explicitly shares the container scope var name, preserve it.
		const sharedNameSource = `(ns spec.graph-container-same-name
  (:require [runtara.core :as wf]))

(def config
  {:name "Graph Container Same Name"
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [item (map-indexed (fn [idx item] (do ^{:id "log-split"} (wf/log :info (str item ":" idx)) item)) (:items data))
        aiRes ^{:id "ai-after-same"} (wf/log :info "After split")]
    aiRes))
`;
		const sharedProj = await projectLispFlowGraph(sharedNameSource, undefined, {
			includePureBindings: false,
			includeHelpers: true
		});
		expect(sharedProj.success).toBe(true);
		if (!sharedProj.success) return;

		const aiAfterSame = sharedProj.flowGraph.nodes.find((n) => n.id === 'ai-after-same');
		expect(aiAfterSame).toBeDefined();
		if (aiAfterSame) {
			const sameScope = collectInScopeNamesFromGraph(aiAfterSame, sharedProj.flowGraph);
			expect(sameScope.item).toBe(true);
			expect(sameScope.idx).toBeUndefined();
		}
	});

	it('extractBindingNamesFromPattern strips nested balanced :or default maps without leaking symbols', () => {
		expect(extractBindingNamesFromPattern('{:keys [a b] :or {a {:k 1} b leakedDefault}}')).toEqual([
			'a',
			'b'
		]);
		expect(
			extractBindingNamesFromPattern(
				'[{:keys [a] :or {a {:nested "x } y"}}} {:keys [b] :or {b defaultB}}]'
			)
		).toEqual(['a', 'b']);
	});

	it('normalizeStringInputExpr quotes plain URLs and text while preserving Clojure expressions (SYN-983)', () => {
		expect(normalizeStringInputExpr('')).toBe('');
		expect(normalizeStringInputExpr('https://httpbin.org/get')).toBe('"https://httpbin.org/get"');
		expect(normalizeStringInputExpr('http://localhost:8080/orders?limit=10')).toBe(
			'"http://localhost:8080/orders?limit=10"'
		);
		expect(normalizeStringInputExpr('/v1/orders')).toBe('"/v1/orders"');
		expect(normalizeStringInputExpr('ops@acme.example')).toBe('"ops@acme.example"');
		expect(normalizeStringInputExpr('Order received for audit')).toBe('"Order received for audit"');
		// Valid Clojure expressions & symbols stay untouched:
		expect(normalizeStringInputExpr('"https://httpbin.org/get"')).toBe('"https://httpbin.org/get"');
		expect(normalizeStringInputExpr('(:url data)')).toBe('(:url data)');
		expect(normalizeStringInputExpr('(str "https://api.test/" (:id data))')).toBe(
			'(str "https://api.test/" (:id data))'
		);
		expect(normalizeStringInputExpr('order-url')).toBe('order-url');
		expect(normalizeStringInputExpr(':get')).toBe(':get');
	});
});
