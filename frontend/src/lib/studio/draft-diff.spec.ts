import { beforeAll, describe, expect, it } from 'vitest';
import { changeCountWords, diffDraft } from './draft-diff';
import { ensureWasmLoaded, projectLispFlowGraph } from './wasm';

const LIVE = `(ns draft.diff
  (:require [runtara.core :as wf]))

(def config
  {:name "Draft Diff"
   :inputs {:amount {:type :number}}})

(defn- double-it [x] (* x 2))

(defn run [data]
  (let [tax (* (:amount data) 0.1)
        _ ^{:id "log-total"} (wf/log :info (str "Total: " tax))
        _ ^{:id "pause"} (wf/delay 10)]
    ^{:id "split-items"} (map-indexed (fn [idx item] ^{:id "split-delay"} (wf/delay 10)) [1 2 3])))
`;

async function side(source: string) {
	const res = await projectLispFlowGraph(source, null, {
		includePureBindings: true,
		includeHelpers: true
	});
	if (!res.success) throw new Error(res.error);
	return { graph: res.flowGraph, source };
}

describe('diffDraft', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});

	it('finds nothing when only spacing differs', async () => {
		const draft = LIVE.replace('(* x 2))', '(*   x   2))').replace(
			'_ ^{:id "pause"} (wf/delay 10)',
			'_ ^{:id "pause"} (wf/delay  10)'
		);
		expect(diffDraft(await side(LIVE), await side(draft))).toEqual([]);
	});

	it('names a changed step once, even inside a container', async () => {
		const draft = LIVE.replace('"Total: "', '"Sum: "').replace(
			'^{:id "split-delay"} (wf/delay 10)',
			'^{:id "split-delay"} (wf/delay 20)'
		);
		const changes = diffDraft(await side(LIVE), await side(draft));
		expect(changes.map((c) => [c.kind, c.id])).toEqual([
			['changed', 'log-total'],
			['changed', 'split-delay']
		]);
		expect(changes[0].name).toBe('Log total');
	});

	it('lists added and removed steps, helpers and settings', async () => {
		const draft = LIVE.replace(
			'        _ ^{:id "pause"} (wf/delay 10)]\n',
			'        _ ^{:id "wait-more"} (wf/delay 10)]\n'
		)
			.replace('(defn- double-it [x] (* x 2))', '(defn- triple-it [x] (* x 3))')
			.replace(':inputs {:amount {:type :number}}', ':inputs {:amount {:type :string}}');
		const changes = diffDraft(await side(LIVE), await side(draft));
		expect(changes).toEqual(
			expect.arrayContaining([
				expect.objectContaining({ kind: 'added', target: 'step', id: 'wait-more' }),
				expect.objectContaining({ kind: 'removed', target: 'step', id: 'pause' }),
				expect.objectContaining({ kind: 'added', target: 'helper', name: 'Triple it (helper)' }),
				expect.objectContaining({ kind: 'removed', target: 'helper', name: 'Double it (helper)' }),
				expect.objectContaining({ kind: 'changed', target: 'settings', name: 'Workflow settings' })
			])
		);
		expect(changes).toHaveLength(5);
	});

	it('notices steps that only moved', async () => {
		const draft = LIVE.replace(
			`        _ ^{:id "log-total"} (wf/log :info (str "Total: " tax))
        _ ^{:id "pause"} (wf/delay 10)]`,
			`        _ ^{:id "pause"} (wf/delay 10)
        _ ^{:id "log-total"} (wf/log :info (str "Total: " tax))]`
		);
		const changes = diffDraft(await side(LIVE), await side(draft));
		expect(changes).toEqual([expect.objectContaining({ kind: 'changed', target: 'order' })]);
	});

	it('says how many changes in words', () => {
		expect(changeCountWords(0)).toBe('no changes');
		expect(changeCountWords(1)).toBe('1 change');
		expect(changeCountWords(4)).toBe('4 changes');
	});
});
