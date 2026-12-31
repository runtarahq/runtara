import '../../../routes/layout.css';
import { startCompletion } from '@codemirror/autocomplete';
import { EditorView } from '@codemirror/view';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import { searchCapabilities } from '../test-helpers/catalog-fixture';
import type { DiagnosticView, FlowGraphView, SourceSpanView, WasmAgentInfo } from '../types';
import {
	ensureWasmLoaded,
	projectLispFlowGraph,
	setAgentCatalog,
	validateLispWorkflow
} from '../wasm';
import LispCodePane from './LispCodePane.svelte';
import { utf16OffsetToUtf8Byte, utf8ByteOffsetToUtf16 } from './utf8';

function getCmView(container: Element): EditorView {
	const el = container.querySelector<HTMLElement>('.cm-editor');
	if (!el) throw new Error('Expected .cm-editor element');
	const view = EditorView.findFromDOM(el);
	if (!view) throw new Error('Expected EditorView from DOM');
	return view;
}

const TEST_AGENTS: WasmAgentInfo[] = [
	{
		id: 'http',
		name: 'HTTP',
		description: 'HTTP requests',
		hasSideEffects: true,
		supportsConnections: true,
		integrationIds: ['http_bearer'],
		capabilities: [
			{
				id: 'http-request',
				name: 'HTTP Request',
				description: 'Execute an HTTP request',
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

const SMOKE_SOURCE = `(ns spec.code-pane
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Code Pane Smoke"
   :durable true
   :inputs {:amount {:type :number :required true}}})

(defn run [data]
  (let [tax (* (:amount data) 0.1)
        total (+ (:amount data) tax)
        _ ^{:id "log-total"} (wf/log :info (str "Total: " total))
        _ ^{:id "mark-processed"} (wf/set-state {:stage "done"})]
    {:total total}))
`;

const UNICODE_SOURCE = `(ns spec.unicode-pane
  (:require [runtara.core :as wf]))

(def config
  {:name "Unicode € ü → 🎉"})

(defn run [data]
  (let [banner "Price €100 ü → 🎉"
        _ ^{:id "log-total"} (wf/log :info banner)]
    {:ok true}))
`;

const INVALID_STATE_SOURCE = `(ns spec.invalid-state
  (:require [runtara.core :as wf]))

(def config
  {:name "Diagnostic Smoke"})

(defn run [data]
  ^{:id "bad-state"} (wf/set-state {:undeclaredKey "x"}))
`;

describe('LispCodePane.svelte (Chromium browser)', () => {
	let smokeGraph: FlowGraphView;

	beforeAll(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog(TEST_AGENTS);
		const proj = await projectLispFlowGraph(SMOKE_SOURCE, null, {
			includePureBindings: true,
			includeHelpers: true
		});
		if (!proj.success) throw new Error(proj.error);
		smokeGraph = proj.flowGraph;
	});

	it('mounts CodeMirror 6 Clojure editor with lines and highlights selected node span', async () => {
		const screen = await render(LispCodePane, {
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			selectedNodeId: null
		});

		const pane = screen.container.querySelector('[data-testid="studio-code-pane"]');
		expect(pane).not.toBeNull();
		const lines = screen.container.querySelectorAll('.cm-line');
		expect(lines.length).toBeGreaterThan(5);

		await screen.rerender({
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			selectedNodeId: 'log-total'
		});

		await expect
			.poll(() => screen.container.querySelector('[data-active-span="true"]')?.textContent ?? '')
			.toContain('log-total');
	});

	it('syncs CodeMirror cursor movement (debounced) to onCursorNodeSelect', async () => {
		const onCursorNodeSelect = vi.fn<(nodeId: string | null) => void>();
		const screen = await render(LispCodePane, {
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			selectedNodeId: null,
			onCursorNodeSelect
		});

		const editor = getCmView(screen.container);
		const targetIdx = SMOKE_SOURCE.indexOf('mark-processed');
		expect(targetIdx).toBeGreaterThan(0);

		editor.dispatch({
			selection: { anchor: targetIdx }
		});

		await expect.poll(() => onCursorNodeSelect.mock.calls.length).toBeGreaterThan(0);
		expect(onCursorNodeSelect).toHaveBeenLastCalledWith('mark-processed');

		// Multi-hop cursor movement updates live onCursorNodeSelect across nodes
		const taxIdx = SMOKE_SOURCE.indexOf('(* (:amount data) 0.1)');
		expect(taxIdx).toBeGreaterThan(0);
		await screen.rerender({
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			selectedNodeId: 'mark-processed',
			onCursorNodeSelect
		});
		editor.dispatch({ selection: { anchor: taxIdx + 3 } });
		await expect.poll(() => onCursorNodeSelect.mock.calls.at(-1)?.[0]).toBe('tax');
	});

	it('preserves multi-byte UTF-8 offset parity for highlights and cursor-to-node lookup', async () => {
		const proj = await projectLispFlowGraph(UNICODE_SOURCE, null, {
			includePureBindings: true,
			includeHelpers: true
		});
		expect(proj.success).toBe(true);
		if (!proj.success) return;

		const onCursorNodeSelect = vi.fn<(nodeId: string | null) => void>();
		const screen = await render(LispCodePane, {
			source: UNICODE_SOURCE,
			flowGraph: proj.flowGraph,
			selectedNodeId: 'log-total',
			onCursorNodeSelect
		});

		await expect
			.poll(() => screen.container.querySelector('[data-active-span="true"]')?.textContent ?? '')
			.toBe('^{:id "log-total"} (wf/log :info banner)');

		await screen.rerender({
			source: UNICODE_SOURCE,
			flowGraph: proj.flowGraph,
			selectedNodeId: 'banner',
			onCursorNodeSelect
		});

		const utf16Idx = UNICODE_SOURCE.indexOf('wf/log :info banner');
		const byteOffset = utf16OffsetToUtf8Byte(UNICODE_SOURCE, utf16Idx);
		expect(byteOffset).toBeGreaterThan(utf16Idx);
		expect(utf8ByteOffsetToUtf16(UNICODE_SOURCE, byteOffset)).toBe(utf16Idx);

		const editor = getCmView(screen.container);
		editor.dispatch({ selection: { anchor: utf16Idx + 2 } });

		await expect.poll(() => onCursorNodeSelect.mock.calls.length).toBeGreaterThan(0);
		expect(onCursorNodeSelect).toHaveBeenLastCalledWith('log-total');
	});

	it('renders push-driven @codemirror/lint diagnostics and jumps cursor on focusSpan', async () => {
		const val = await validateLispWorkflow(INVALID_STATE_SOURCE, null, {
			includePureBindings: true,
			includeHelpers: true
		});
		expect(val.success).toBe(true);
		if (!val.success) return;
		expect(val.diagnostics.length).toBeGreaterThan(0);

		const diag: DiagnosticView = val.diagnostics[0];
		const onCursorNodeSelect = vi.fn<(nodeId: string | null) => void>();
		const screen = await render(LispCodePane, {
			source: INVALID_STATE_SOURCE,
			diagnostics: val.diagnostics,
			flowGraph: val.flowGraph ?? null,
			onCursorNodeSelect
		});

		await expect
			.poll(() => screen.container.querySelectorAll('.cm-lintRange-error').length)
			.toBeGreaterThan(0);

		(screen.component as { focusSpan: (span: SourceSpanView, nodeId?: string) => void }).focusSpan(
			diag.span,
			diag.nodeId
		);
		const editor = getCmView(screen.container);
		expect(editor.state.selection.main.head).toBeGreaterThan(0);
		if (diag.nodeId) {
			expect(onCursorNodeSelect).toHaveBeenCalledWith(diag.nodeId);
		}
	});

	it('updates document on external source change without re-emitting onChange', async () => {
		const onChange = vi.fn();
		const screen = await render(LispCodePane, {
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			onChange
		});

		const updated = SMOKE_SOURCE.replace('"Total: "', '"Updated: "');
		await screen.rerender({
			source: updated,
			flowGraph: smokeGraph,
			onChange
		});

		expect(getCmView(screen.container).state.doc.toString()).toBe(updated);
		expect(onChange).not.toHaveBeenCalled();

		// Local CM edit emits onChange once
		const editor = getCmView(screen.container);
		const pos = updated.indexOf('"Updated: "');
		editor.dispatch({ changes: { from: pos + 1, to: pos + 8, insert: 'Edited' } });
		expect(onChange).toHaveBeenCalledTimes(1);
	});

	it('invokes onFormat on Mod+Shift+F and enforces readonly mode', async () => {
		const onFormat = vi.fn();
		const screen = await render(LispCodePane, {
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			readonly: false,
			onFormat
		});

		const cmContent = screen.container.querySelector('.cm-content') as HTMLElement;
		expect(cmContent.getAttribute('contenteditable')).toBe('true');

		const isMac = navigator.platform.toUpperCase().includes('MAC');
		cmContent.dispatchEvent(
			new KeyboardEvent('keydown', {
				key: 'f',
				code: 'KeyF',
				shiftKey: true,
				metaKey: isMac,
				ctrlKey: !isMac,
				bubbles: true,
				cancelable: true
			})
		);
		expect(onFormat).toHaveBeenCalledTimes(1);

		await screen.rerender({
			source: SMOKE_SOURCE,
			flowGraph: smokeGraph,
			readonly: true,
			onFormat
		});

		expect(cmContent.getAttribute('contenteditable')).toBe('false');
		cmContent.dispatchEvent(
			new KeyboardEvent('keydown', {
				key: 'f',
				code: 'KeyF',
				shiftKey: true,
				metaKey: isMac,
				ctrlKey: !isMac,
				bubbles: true,
				cancelable: true
			})
		);
		expect(onFormat).toHaveBeenCalledTimes(1);
	});

	it('provides Clojure autocomplete for wf/* stdlib, agents, and in-scope bindings', async () => {
		const search = vi
			.spyOn(core, 'searchCapabilities')
			.mockImplementation((q = {}) => Promise.resolve(searchCapabilities(TEST_AGENTS, q)));
		const sourceWithPrefix = SMOKE_SOURCE.replace('{:total total}', '{:total t}');
		const screen = await render(LispCodePane, {
			source: sourceWithPrefix,
			flowGraph: smokeGraph,
			hasSyntaxError: true
		});

		const editor = getCmView(screen.container);
		const cursorPos = sourceWithPrefix.indexOf('{:total t}') + '{:total t'.length;
		editor.focus();
		editor.dispatch({ selection: { anchor: cursorPos } });
		startCompletion(editor);

		await expect
			.poll(() => screen.container.querySelector('.cm-tooltip-autocomplete')?.textContent ?? '')
			.toContain('total');

		// Also verify wf/ and http/ completions
		const wfPos = sourceWithPrefix.indexOf('{:total t') + '{:total '.length;
		editor.dispatch({
			changes: { from: wfPos, to: wfPos + 1, insert: 'wf/' },
			selection: { anchor: wfPos + 3 }
		});
		startCompletion(editor);
		await expect
			.poll(() => screen.container.querySelector('.cm-tooltip-autocomplete')?.textContent ?? '')
			.toContain('wf/log');

		// App actions come from the catalog's search for what is typed.
		editor.dispatch({
			changes: { from: wfPos, to: wfPos + 3, insert: 'htt' },
			selection: { anchor: wfPos + 3 }
		});
		startCompletion(editor);
		await expect
			.poll(() => screen.container.querySelector('.cm-tooltip-autocomplete')?.textContent ?? '')
			.toContain('http/http-request');
		expect(search).toHaveBeenCalledWith(expect.objectContaining({ q: 'htt' }));
		search.mockRestore();
	});
});
