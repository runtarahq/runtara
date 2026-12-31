import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { SaveSourceResult, WorkflowSource } from '#lib/api/types.js';
import { defaultLispTemplate, LispStudioState } from './studio.svelte';
import type { WasmAgentInfo } from './types';
import {
	ensureWasmLoaded,
	normalizeLayoutSidecar,
	setAgentCatalog,
	validateLispWorkflow
} from './wasm';

type WasmModule = typeof import('./wasm');

const wasmOverrides = vi.hoisted(() => ({
	applyLispUiEdit: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['applyLispUiEdit']>
		  ) => ReturnType<WasmModule['applyLispUiEdit']>)
		| null,
	pruneLispLayoutSidecar: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['pruneLispLayoutSidecar']>
		  ) => ReturnType<WasmModule['pruneLispLayoutSidecar']>)
		| null,
	formatLispWorkflow: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['formatLispWorkflow']>
		  ) => ReturnType<WasmModule['formatLispWorkflow']>)
		| null,
	validateLispWorkflow: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['validateLispWorkflow']>
		  ) => ReturnType<WasmModule['validateLispWorkflow']>)
		| null,
	inspectLispHorizonPlan: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['inspectLispHorizonPlan']>
		  ) => ReturnType<WasmModule['inspectLispHorizonPlan']>)
		| null,
	diffLispWorkflows: null as
		| ((
				actual: WasmModule,
				...args: Parameters<WasmModule['diffLispWorkflows']>
		  ) => ReturnType<WasmModule['diffLispWorkflows']>)
		| null
}));

vi.mock('./wasm', async (importOriginal) => {
	const actual = await importOriginal<WasmModule>();
	return {
		...actual,
		applyLispUiEdit: (...args: Parameters<WasmModule['applyLispUiEdit']>) =>
			wasmOverrides.applyLispUiEdit
				? wasmOverrides.applyLispUiEdit(actual, ...args)
				: actual.applyLispUiEdit(...args),
		pruneLispLayoutSidecar: (...args: Parameters<WasmModule['pruneLispLayoutSidecar']>) =>
			wasmOverrides.pruneLispLayoutSidecar
				? wasmOverrides.pruneLispLayoutSidecar(actual, ...args)
				: actual.pruneLispLayoutSidecar(...args),
		formatLispWorkflow: (...args: Parameters<WasmModule['formatLispWorkflow']>) =>
			wasmOverrides.formatLispWorkflow
				? wasmOverrides.formatLispWorkflow(actual, ...args)
				: actual.formatLispWorkflow(...args),
		validateLispWorkflow: (...args: Parameters<WasmModule['validateLispWorkflow']>) =>
			wasmOverrides.validateLispWorkflow
				? wasmOverrides.validateLispWorkflow(actual, ...args)
				: actual.validateLispWorkflow(...args),
		inspectLispHorizonPlan: (...args: Parameters<WasmModule['inspectLispHorizonPlan']>) =>
			wasmOverrides.inspectLispHorizonPlan
				? wasmOverrides.inspectLispHorizonPlan(actual, ...args)
				: actual.inspectLispHorizonPlan(...args),
		diffLispWorkflows: (...args: Parameters<WasmModule['diffLispWorkflows']>) =>
			wasmOverrides.diffLispWorkflows
				? wasmOverrides.diffLispWorkflows(actual, ...args)
				: actual.diffLispWorkflows(...args)
	};
});

function createDeferred<T = void>() {
	let resolve!: (value: T | PromiseLike<T>) => void;
	const promise = new Promise<T>((res) => {
		resolve = res;
	});
	return { promise, resolve };
}

function saveResult(version: number, overrides: Partial<SaveSourceResult> = {}): SaveSourceResult {
	return {
		version,
		createdVersion: true,
		checksum: `sum-${version}`,
		warnings: [],
		saved: true,
		...overrides
	};
}

function storedSource(
	workflowId: string,
	source: string,
	version: number,
	overrides: Partial<WorkflowSource> = {}
): WorkflowSource {
	return {
		workflowId,
		version,
		latestVersion: version,
		currentVersion: version,
		isLatest: true,
		isCurrent: true,
		checksum: `sum-${version}`,
		compiled: false,
		layoutSidecar: 'absent',
		layoutSidecarJson: null,
		source,
		...overrides
	};
}

function sourceNotFound(): ApiRequestError {
	return new ApiRequestError(404, 'not_found', 'Workflow source not found');
}

function sourceConflict(version: number, source: string): ApiRequestError {
	return new ApiRequestError(409, 'source_conflict', 'Source changed since it was read', {
		current: { version, checksum: `sum-${version}`, source }
	});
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

const SMOKE_SOURCE = `(ns studio.smoke
  (:require [runtara.core :as wf]))

(def config
  {:name "Studio Smoke"
   :durable true
   :inputs {:amount {:type :number :required true}}})

(defn run [data]
  (let [tax (* (:amount data) 0.1)
        total (+ (:amount data) tax)
        _ ^{:id "log-total"} (wf/log :info (str "Total: " total))]
    ^{:id "split-items"} (map-indexed (fn [idx item] ^{:id "split-delay"} (wf/delay 10)) [1 2 3])))
`;

const BROKEN_SYNTAX_SOURCE = `(ns studio.smoke
  (:require [runtara.core :as wf]))

(def config
  {:name "Studio Smoke"})

(defn run [data]
  ^{:id "log-total"} (wf/log :info "unclosed"
`;

describe('LispStudioState (Chromium browser)', () => {
	let legacyAutosave: MockInstance<() => void> | null = null;
	beforeEach(async () => {
		await ensureWasmLoaded();
		await setAgentCatalog(TEST_AGENTS);
		// Pinning the live version before a first save (the draft rule) succeeds by default.
		vi.spyOn(core, 'setCurrentVersion').mockResolvedValue(undefined);
		// These tests drive save() themselves; a late autosave would race the next test's mocks.
		legacyAutosave = vi
			.spyOn(LispStudioState.prototype, 'scheduleAutosave')
			.mockImplementation(() => undefined);
	});

	afterEach(() => {
		wasmOverrides.applyLispUiEdit = null;
		wasmOverrides.pruneLispLayoutSidecar = null;
		wasmOverrides.formatLispWorkflow = null;
		wasmOverrides.validateLispWorkflow = null;
		wasmOverrides.inspectLispHorizonPlan = null;
		wasmOverrides.diffLispWorkflows = null;
		vi.restoreAllMocks();
	});

	it('resists parse errors while retaining lastValidFlowGraph and recovers when syntax is fixed', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Studio Smoke',
			version: 1
		});

		expect(store.hasSyntaxError).toBe(false);
		expect(store.flowGraph).not.toBeNull();
		expect(store.lastValidFlowGraph).not.toBeNull();
		const validNodeCount = store.flowGraph?.nodes.length ?? 0;
		expect(validNodeCount).toBeGreaterThan(2);

		await store.setSource(BROKEN_SYNTAX_SOURCE);
		expect(store.hasSyntaxError).toBe(true);
		expect(store.diagnostics.some((d) => d.severity === 'error')).toBe(true);
		expect(store.flowGraph).not.toBeNull();
		expect(store.flowGraph?.nodes.length).toBe(validNodeCount);
		expect(store.lastValidFlowGraph?.nodes.length).toBe(validNodeCount);

		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Fixed: "'));
		expect(store.hasSyntaxError).toBe(false);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'log-total')).toBe(true);
	});

	it('applies UiEdit mutations, prunes sidecar, guards failures, and supports undo/redo', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, {
			schemaVersion: 1,
			nodes: {
				'log-total': { collapsed: false },
				'stale-orphan': { collapsed: true }
			}
		});

		expect(store.canUndo).toBe(false);
		expect(store.canRedo).toBe(false);

		const applied = await store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "added-delay"} (wf/delay 200)'
		});
		expect(applied).toBe(true);
		expect(store.dirty).toBe(true);
		expect(store.lispSource).toContain('added-delay');
		expect(store.flowGraph?.nodes.some((n) => n.id === 'added-delay')).toBe(true);
		expect(store.layoutSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(store.layoutSidecar.nodes['log-total']).toBeDefined();
		expect(store.canUndo).toBe(true);
		expect(store.canRedo).toBe(false);

		// Invalid edit does not mutate source or push undo
		const prevUndoLen = store.undoStack.length;
		const failed = await store.applyEdit({
			op: 'deleteNode',
			nodeId: 'missing-step-id'
		});
		expect(failed).toBe(false);
		expect(store.lastError).toBeTruthy();
		expect(store.undoStack).toHaveLength(prevUndoLen);

		// Undo and Redo
		expect(await store.undo()).toBe(true);
		expect(store.lispSource).not.toContain('added-delay');
		expect(store.canUndo).toBe(false);
		expect(store.canRedo).toBe(true);

		expect(await store.redo()).toBe(true);
		expect(store.lispSource).toContain('added-delay');
		expect(store.canUndo).toBe(true);
		expect(store.canRedo).toBe(false);
	});

	it('toggles showBindings, collapses containers, and computes downstream consumers', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE);

		expect(store.showBindings).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'tax' && n.kind === 'Binding')).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'total' && n.kind === 'Binding')).toBe(true);

		await store.toggleShowBindings(false);
		expect(store.showBindings).toBe(false);
		expect(store.flowGraph?.nodes.some((n) => n.kind === 'Binding')).toBe(false);

		await store.toggleShowBindings(true);
		expect(store.showBindings).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'tax' && n.kind === 'Binding')).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'total' && n.kind === 'Binding')).toBe(true);

		// setViewport: panning and zooming never dirty the workflow (no draft) and add no undo step
		const undoCountBeforeViewport = store.undoStack.length;
		store.setViewport({ x: 10, y: 20, zoom: 1 });
		expect(store.layoutSidecar.viewport).toEqual({ x: 10, y: 20, zoom: 1 });
		expect(store.dirty).toBe(false);
		store.setViewport({ x: 50, y: 80, zoom: 1.25 });
		expect(store.layoutSidecar.viewport).toEqual({ x: 50, y: 80, zoom: 1.25 });
		expect(store.dirty).toBe(false);
		expect(store.undoStack).toHaveLength(undoCountBeforeViewport);

		// Downstream consumer lineage: tax -> total -> log-total
		const taxConsumers = store.getDownstreamConsumers('tax');
		expect(taxConsumers).toContain('total');
		expect(taxConsumers).toContain('log-total');

		store.selectedNodeId = 'tax';
		expect(store.selectedNode?.id).toBe('tax');
		expect(store.downstreamConsumers).toContain('total');

		// Collapse container
		await store.toggleContainerCollapsed('split-items');
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		const splitNode = store.flowGraph?.nodes.find((n) => n.id === 'split-items');
		expect(splitNode?.collapsed).toBe(true);
	});

	it('loads a legacy sidecar carrying free-floating notes by silently dropping them', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, {
			schemaVersion: 1,
			nodes: { 'split-items': { collapsed: true } },
			notes: [{ id: 'n1', text: 'x' }]
		} as never);

		expect(store.hasSyntaxError).toBe(false);
		expect('notes' in store.layoutSidecar).toBe(false);
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph).not.toBeNull();
		expect(store.flowGraph?.nodes.some((n) => n.id === 'log-total')).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);
	});

	it('loads, saves, compiles (auto-saving dirty changes), and executes via API client', async () => {
		const getWorkflowSpy = vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_studio_1',
			name: 'Loaded Workflow',
			description: 'Desc',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 2,
			lastVersionNumber: 2,
			lispSource: SMOKE_SOURCE,
			layoutSidecar: null
		});
		// No stored source yet (404): load falls back to the detail's lispSource with a null base
		const sourceSpy = vi.spyOn(core, 'workflowSource').mockRejectedValue(sourceNotFound());
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(3));
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_studio_1',
			version: '3',
			recompiled: true
		});
		const executeSpy = vi.spyOn(core, 'executeWorkflow').mockResolvedValue({
			instanceId: 'run_abc123',
			status: 'running'
		});

		const store = new LispStudioState();
		await store.load('wf_studio_1');

		expect(getWorkflowSpy).toHaveBeenCalledWith('wf_studio_1');
		expect(sourceSpy).toHaveBeenCalledWith('wf_studio_1', { includeSidecar: true });
		expect(store.workflowId).toBe('wf_studio_1');
		expect(store.version).toBe(2);
		expect(store.lispSource).toBe(SMOKE_SOURCE);
		expect(store.sourceBase).toBeNull();
		expect(store.lastError).toBeNull();
		expect(store.dirty).toBe(false);
		expect(store.layoutSidecar.nodes).toEqual({});

		await store.setSource(SMOKE_SOURCE.replace('"Studio Smoke"', '"Studio Smoke v2"'));
		expect(store.dirty).toBe(true);

		const compileRes = await store.compile();
		expect(compileRes?.success).toBe(true);
		expect(saveSpy).toHaveBeenCalledTimes(1);
		expect(saveSpy.mock.calls[0][0]).toBe('wf_studio_1');
		expect(saveSpy.mock.calls[0][1].source).toContain('Studio Smoke v2');
		expect(saveSpy.mock.calls[0][1].base).toBeNull();
		expect(compileSpy).toHaveBeenCalledWith('wf_studio_1', 3);
		expect(store.version).toBe(3);
		expect(store.sourceBase).toEqual({ version: 3, checksum: 'sum-3' });
		expect(store.dirty).toBe(false);

		const runId = await store.run({ data: { amount: 100 } });
		expect(runId).toBe('run_abc123');
		expect(store.activeRunId).toBe('run_abc123');
		expect(executeSpy).toHaveBeenCalledWith(
			'wf_studio_1',
			{ inputs: { data: { amount: 100 }, variables: {} } },
			3
		);

		// Reloading or re-initializing resets activeRunId and lastError
		store.lastError = 'stale error';
		await store.load('wf_studio_1');
		expect(store.activeRunId).toBeNull();
		expect(store.lastError).toBeNull();

		store.activeRunId = 'run_stale';
		store.lastError = 'stale error 2';
		await store.initFromSource(SMOKE_SOURCE);
		expect(store.activeRunId).toBeNull();
		expect(store.lastError).toBeNull();
	});

	it('preserves sidecar edits across subsequent syntax errors and avoids applyEdit clobbering concurrent setSource', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE);

		await store.toggleContainerCollapsed('split-items');
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);
		expect(store.lastValidFlowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(
			true
		);

		await store.setSource(BROKEN_SYNTAX_SOURCE);
		expect(store.hasSyntaxError).toBe(true);
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);

		await store.setSource(SMOKE_SOURCE);
		expect(store.hasSyntaxError).toBe(false);
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);

		// Concurrent setSource while applyEdit is awaiting must not be clobbered
		await store.initFromSource(SMOKE_SOURCE);
		const newerSource = SMOKE_SOURCE.replace('"Total: "', '"Concurrent: "');
		const editPromise = store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "race-delay"} (wf/delay 50)'
		});
		const setPromise = store.setSource(newerSource);
		const [editApplied] = await Promise.all([editPromise, setPromise]);
		expect(editApplied).toBe(false);
		expect(store.lispSource).toBe(newerSource);
		expect(store.lispSource).not.toContain('race-delay');
	});

	it('defaultLispTemplate validates with zero diagnostics (T3-S15)', async () => {
		const src = defaultLispTemplate('Smoke Created Flow');
		const res = await validateLispWorkflow(src);
		expect(res.success).toBe(true);
		expect(res.valid).toBe(true);
		expect(res.diagnostics).toEqual([]);
	});

	it('guards concurrent load() calls so stale responses never overwrite newer loads', async () => {
		let resolveWf1!: (v: Awaited<ReturnType<typeof core.workflowDetail>>) => void;
		let resolveWf2!: (v: Awaited<ReturnType<typeof core.workflowDetail>>) => void;

		vi.spyOn(core, 'workflowDetail').mockImplementation((workflowId) => {
			if (workflowId === 'wf_1') {
				return new Promise((resolve) => {
					resolveWf1 = resolve;
				});
			}
			return new Promise((resolve) => {
				resolveWf2 = resolve;
			});
		});

		const sourceGates: Record<string, ReturnType<typeof createDeferred<WorkflowSource>>> = {
			wf_1: createDeferred<WorkflowSource>(),
			wf_2: createDeferred<WorkflowSource>()
		};
		vi.spyOn(core, 'workflowSource').mockImplementation(
			(workflowId) => sourceGates[workflowId].promise
		);

		const store = new LispStudioState();
		const p1 = store.load('wf_1');
		await vi.waitFor(() => {
			expect(resolveWf1).toBeTypeOf('function');
		});

		const p2 = store.load('wf_2');
		await vi.waitFor(() => {
			expect(resolveWf2).toBeTypeOf('function');
		});

		resolveWf2({
			id: 'wf_2',
			name: 'Workflow Two',
			description: 'Second',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 2,
			lastVersionNumber: 2,
			lispSource: SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two"'),
			layoutSidecar: null,
			version: 2
		});
		sourceGates.wf_2.resolve(
			storedSource('wf_2', SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two Stored"'), 2)
		);
		await p2;

		resolveWf1({
			id: 'wf_1',
			name: 'Workflow One',
			description: 'First',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 1,
			lastVersionNumber: 1,
			lispSource: SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow One"'),
			layoutSidecar: null,
			version: 1
		});
		sourceGates.wf_1.resolve(
			storedSource('wf_1', SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow One Stored"'), 1, {
				checksum: 'sum-wf1'
			})
		);
		await p1;

		expect(store.workflowId).toBe('wf_2');
		expect(store.workflowName).toBe('Workflow Two Stored');
		expect(store.lispSource).toContain('Workflow Two Stored');
		expect(store.sourceBase).toEqual({ version: 2, checksum: 'sum-2' });
	});

	it('prunes orphaned sidecar nodes on save() while keeping live container state', async () => {
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));

		const store = new LispStudioState();
		await store.initFromSource(
			SMOKE_SOURCE,
			{
				schemaVersion: 1,
				nodes: {
					'log-total': { collapsed: false },
					'stale-missing-container-xyz': { position: { x: 0, y: 0 }, collapsed: true }
				}
			},
			{ workflowId: 'wf_prune_1', workflowName: 'Prune Test', version: 1 }
		);

		await store.toggleContainerCollapsed('split-items');
		// Folding is a view preference: it starts no draft, and rides along with the next save.
		expect(store.dirty).toBe(false);
		expect(store.layoutPending).toBe(true);
		await store.setSource(`${store.lispSource}\n`);
		expect(store.dirty).toBe(true);

		const saveRes = await store.save();
		expect(saveRes?.saved).toBe(true);
		expect(store.dirty).toBe(false);
		expect(store.layoutSidecar.nodes['log-total']).toBeDefined();
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.layoutSidecar.nodes['stale-missing-container-xyz']).toBeUndefined();
		expect(saveSpy).toHaveBeenCalledTimes(1);
		const sentPayload = saveSpy.mock.calls[0][1];
		expect(JSON.stringify(sentPayload.layoutSidecar)).not.toContain('stale-missing-container-xyz');
	});

	it('does not drop in-flight applyEdit when toggleContainerCollapsed runs concurrently', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE);

		const editPromise = store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "concurrent-delay"} (wf/delay 75)'
		});
		const collapsePromise = store.toggleContainerCollapsed('split-items');

		const [editApplied] = await Promise.all([editPromise, collapsePromise]);
		expect(editApplied).toBe(true);
		expect(store.lispSource).toContain('concurrent-delay');
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'concurrent-delay')).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);
	});

	it('retries pruneLispLayoutSidecar across multiple concurrent sidecar mutations and aborts if sourceSeq changes during prune', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE);

		const editGate = createDeferred();
		const pruneGates = [createDeferred(), createDeferred(), createDeferred()];
		let editStarted = false;
		let pruneCalls = 0;

		wasmOverrides.applyLispUiEdit = async (actual, ...args) => {
			editStarted = true;
			await editGate.promise;
			return actual.applyLispUiEdit(...args);
		};
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCalls++;
			const gate = pruneGates[idx];
			if (gate) await gate.promise;
			return actual.pruneLispLayoutSidecar(...args);
		};

		const editPromise = store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "multi-prune-delay"} (wf/delay 30)'
		});
		await vi.waitFor(() => expect(editStarted).toBe(true));
		await store.toggleContainerCollapsed('split-items');
		editGate.resolve();

		await vi.waitFor(() => expect(pruneCalls).toBe(1));
		store.setViewport({ x: 10, y: 10, zoom: 1 });
		pruneGates[0].resolve();

		await vi.waitFor(() => expect(pruneCalls).toBe(2));
		store.layoutSidecar = normalizeLayoutSidecar({
			...store.layoutSidecar,
			nodes: { ...store.layoutSidecar.nodes, 'log-total': { position: { x: 20, y: 20 } } }
		});
		store.setViewport({ x: 40, y: 60, zoom: 1.5 });
		pruneGates[1].resolve();

		await vi.waitFor(() => expect(pruneCalls).toBe(3));
		pruneGates[2].resolve();

		expect(await editPromise).toBe(true);
		expect(pruneCalls).toBe(3);
		expect(store.lispSource).toContain('multi-prune-delay');
		expect(store.layoutSidecar.nodes['log-total']?.position).toEqual({ x: 20, y: 20 });
		expect(store.layoutSidecar.viewport).toEqual({ x: 40, y: 60, zoom: 1.5 });
		expect(store.flowGraph?.viewport).toEqual({ x: 40, y: 60, zoom: 1.5 });
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);

		// Subcase: abort mid-prune when sourceSeq changes via setSource
		await store.initFromSource(SMOKE_SOURCE);
		const editGate2 = createDeferred();
		const pruneGate2 = createDeferred();
		let edit2Started = false;
		let prune2Calls = 0;

		wasmOverrides.applyLispUiEdit = async (actual, ...args) => {
			edit2Started = true;
			await editGate2.promise;
			return actual.applyLispUiEdit(...args);
		};
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			prune2Calls += 1;
			await pruneGate2.promise;
			return actual.pruneLispLayoutSidecar(...args);
		};

		const abortedEditPromise = store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "multi-prune-delay"} (wf/delay 30)'
		});
		await vi.waitFor(() => expect(edit2Started).toBe(true));
		await store.toggleContainerCollapsed('split-items');
		editGate2.resolve();

		await vi.waitFor(() => expect(prune2Calls).toBe(1));
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"AbortedDuringPrune: "'));
		pruneGate2.resolve();

		expect(await abortedEditPromise).toBe(false);
		expect(store.lispSource).toContain('AbortedDuringPrune: ');
		expect(store.lispSource).not.toContain('multi-prune-delay');
	});

	it('guards format() against concurrent setSource(), ABA setSource(), and stale error diagnostics', async () => {
		const UNFORMATTED_SOURCE = SMOKE_SOURCE.replace('(let [tax', '(let [  tax');
		const store = new LispStudioState();

		let fmtGate = createDeferred();
		let fmtCalls = 0;
		wasmOverrides.formatLispWorkflow = async (actual, ...args) => {
			fmtCalls += 1;
			await fmtGate.promise;
			return actual.formatLispWorkflow(...args);
		};

		// Subcase A: concurrent setSource during format()
		await store.initFromSource(UNFORMATTED_SOURCE);
		const fmtPromiseA = store.format();
		await vi.waitFor(() => expect(fmtCalls).toBe(1));
		const newer = SMOKE_SOURCE.replace('"Total: "', '"NewerEdit: "');
		await store.setSource(newer);
		fmtGate.resolve();
		expect(await fmtPromiseA).toBe(false);
		expect(store.lispSource).toBe(newer);

		// Subcase B: ABA S0 -> S1 -> S0 during format()
		await store.initFromSource(UNFORMATTED_SOURCE);
		fmtGate = createDeferred();
		const fmtPromiseB = store.format();
		await vi.waitFor(() => expect(fmtCalls).toBe(2));
		const mid = SMOKE_SOURCE.replace('"Total: "', '"MidEdit: "');
		await store.setSource(mid);
		await store.setSource(UNFORMATTED_SOURCE);
		fmtGate.resolve();
		expect(await fmtPromiseB).toBe(false);
		expect(store.lispSource).toBe(UNFORMATTED_SOURCE);

		// Subcase C: stale !res.success during format() on BROKEN_SYNTAX_SOURCE
		await store.initFromSource(BROKEN_SYNTAX_SOURCE);
		fmtGate = createDeferred();
		const fmtPromiseC = store.format();
		await vi.waitFor(() => expect(fmtCalls).toBe(3));
		await store.setSource(SMOKE_SOURCE);
		fmtGate.resolve();
		expect(await fmtPromiseC).toBe(false);
		expect(store.hasSyntaxError).toBe(false);
		expect(store.diagnostics).toHaveLength(0);
		expect(store.lastError).toBeNull();
	});

	it('preserves concurrent setViewport() and container collapse/expand sidecar edits in flowGraph across reproject()', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE);

		let valGate = createDeferred();
		let valCalls = 0;
		wasmOverrides.validateLispWorkflow = async (actual, ...args) => {
			valCalls += 1;
			await valGate.promise;
			return actual.validateLispWorkflow(...args);
		};

		const splitCollapsed = (g: typeof store.flowGraph) =>
			g?.nodes.find((n) => n.id === 'split-items')?.collapsed ?? false;

		// Subcase A: setViewport during validate()
		const v1 = store.validate();
		await vi.waitFor(() => expect(valCalls).toBe(1));
		store.setViewport({ x: 12, y: 34, zoom: 1.1 });
		valGate.resolve();
		expect(await v1).toBe(true);
		expect(store.flowGraph?.viewport).toEqual({ x: 12, y: 34, zoom: 1.1 });
		expect(store.lastValidFlowGraph?.viewport).toEqual({ x: 12, y: 34, zoom: 1.1 });

		// Subcase B: container collapsed in the sidecar during validate()
		valGate = createDeferred();
		const v2 = store.validate();
		await vi.waitFor(() => expect(valCalls).toBe(2));
		store.layoutSidecar = normalizeLayoutSidecar({
			...store.layoutSidecar,
			nodes: { ...store.layoutSidecar.nodes, 'split-items': { collapsed: true } }
		});
		valGate.resolve();
		expect(await v2).toBe(true);
		expect(splitCollapsed(store.flowGraph)).toBe(true);
		expect(splitCollapsed(store.lastValidFlowGraph)).toBe(true);
		expect(store.flowGraph?.viewport).toEqual({ x: 12, y: 34, zoom: 1.1 });

		// Subcase C: container entry removed from the sidecar during validate()
		valGate = createDeferred();
		const v3 = store.validate();
		await vi.waitFor(() => expect(valCalls).toBe(3));
		const remainingNodes = { ...store.layoutSidecar.nodes };
		delete remainingNodes['split-items'];
		store.layoutSidecar = normalizeLayoutSidecar({
			...store.layoutSidecar,
			nodes: remainingNodes
		});
		valGate.resolve();
		expect(await v3).toBe(true);
		expect(splitCollapsed(store.flowGraph)).toBe(false);
		expect(splitCollapsed(store.lastValidFlowGraph)).toBe(false);
	});

	it('keeps save() and compile() version updates intact when setSource() runs concurrently on the same workflow', async () => {
		const store = new LispStudioState();

		// Subcase A: save() awaiting saveWorkflowSource while setSource() runs on the same workflow
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_c1',
			workflowName: 'Challenge 1',
			version: 2
		});
		const edit1 = SMOKE_SOURCE.replace('"Total: "', '"Edit 1: "');
		const edit2 = SMOKE_SOURCE.replace('"Total: "', '"Edit 2: "');
		await store.setSource(edit1);

		let saveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockImplementation(() => saveGate.promise);
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_c1',
			version: '3',
			recompiled: true
		});

		const savePromiseA = store.save();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(1));
		await store.setSource(edit2);
		saveGate.resolve(saveResult(3));
		const saveResA = await savePromiseA;

		expect(saveResA?.saved).toBe(true);
		expect(store.version).toBe(3);
		expect(store.dirty).toBe(true);
		expect(store.saving).toBe(false);
		expect(store.lastError).toBeNull();

		// Subcase B: compile() awaiting saveWorkflowSource while setSource() runs on the same workflow
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_c1',
			workflowName: 'Challenge 1',
			version: 2
		});
		await store.setSource(edit1);
		saveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();

		const compilePromiseB = store.compile();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(2));
		await store.setSource(edit2);
		saveGate.resolve(saveResult(3));
		const compileResB = await compilePromiseB;

		expect(compileSpy).toHaveBeenCalledWith('wf_c1', 3);
		expect(compileResB?.success).toBe(true);
		expect(store.version).toBe(3);
		expect(store.dirty).toBe(true);
		expect(store.compiling).toBe(false);

		// Subcase C: save() network error is not suppressed when setSource() runs on the same workflow
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_c1',
			workflowName: 'Challenge 1',
			version: 2
		});
		await store.setSource(edit1);
		let rejectSave!: (err: Error) => void;
		saveSpy.mockImplementationOnce(
			() =>
				new Promise((_, reject) => {
					rejectSave = reject;
				})
		);

		const savePromiseC = store.save();
		await vi.waitFor(() => expect(rejectSave).toBeTypeOf('function'));
		await store.setSource(edit2);
		rejectSave(new Error('Save failed'));
		const saveResC = await savePromiseC;

		expect(saveResC).toBeNull();
		expect(store.lastError).toBe('Save failed');
		expect(store.saving).toBe(false);
	});

	it('enforces mutual exclusion between save() and compile(), monotonic version, and load() flag isolation', async () => {
		const store = new LispStudioState();

		// Subcase A: compile() rejected while save() is in flight
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_c2',
			workflowName: 'Challenge 2',
			version: 2
		});
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty A: "'));

		const saveGateA = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockImplementation(() => saveGateA.promise);
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_c2',
			version: '4',
			recompiled: true
		});

		const savePromiseA = store.save();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(1));
		expect(store.saving).toBe(true);

		const blockedCompile = await store.compile();
		expect(blockedCompile).toBeNull();
		expect(saveSpy).toHaveBeenCalledTimes(1);
		expect(compileSpy).not.toHaveBeenCalled();

		saveGateA.resolve(saveResult(3));
		await savePromiseA;
		expect(store.version).toBe(3);
		expect(store.saving).toBe(false);

		// Subcase B: save() rejected while compile() is in flight
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty B: "'));
		const compileSaveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		const compileGate = createDeferred<Awaited<ReturnType<typeof core.compileWorkflow>>>();
		saveSpy.mockImplementationOnce(() => compileSaveGate.promise);
		compileSpy.mockImplementationOnce(() => compileGate.promise);

		const compilePromiseB = store.compile();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(2));
		expect(store.compiling).toBe(true);

		const blockedSave = await store.save();
		expect(blockedSave).toBeNull();
		expect(saveSpy).toHaveBeenCalledTimes(2);

		compileSaveGate.resolve(saveResult(4));
		await vi.waitFor(() => expect(compileSpy).toHaveBeenCalledTimes(1));
		compileGate.resolve({ success: true, workflowId: 'wf_c2', version: '4', recompiled: true });
		await compilePromiseB;
		expect(store.version).toBe(4);
		expect(store.compiling).toBe(false);

		// Subcase C: monotonic version ignores older server version
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty C: "'));
		saveSpy.mockResolvedValueOnce(saveResult(2));
		await store.save();
		expect(store.version).toBe(4);

		// Subcase D: load() flag isolation prevents stale wf_1 finally from clearing wf_2.saving
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Workflow One',
			version: 1
		});
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"WF1 Dirty: "'));

		const wf1SaveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		const wf2SaveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		saveSpy.mockImplementation((wfId) =>
			wfId === 'wf_1' ? wf1SaveGate.promise : wf2SaveGate.promise
		);
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_2',
			name: 'Workflow Two',
			description: 'Second',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 7,
			lastVersionNumber: 7,
			lispSource: SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two"'),
			layoutSidecar: null,
			version: 7
		});
		vi.spyOn(core, 'workflowSource').mockResolvedValue(
			storedSource('wf_2', SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two"'), 7)
		);

		const wf1SavePromise = store.save();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledWith('wf_1', expect.anything()));

		await store.load('wf_2');
		expect(store.workflowId).toBe('wf_2');
		expect(store.version).toBe(7);
		expect(store.saving).toBe(false);

		await store.setSource(SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two Dirty"'));
		const wf2SavePromise = store.save();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledWith('wf_2', expect.anything()));
		expect(store.saving).toBe(true);

		wf1SaveGate.resolve(saveResult(99));
		expect(await wf1SavePromise).toBeNull();
		expect(store.version).toBe(7);
		expect(store.saving).toBe(true);

		wf2SaveGate.resolve(saveResult(8));
		const wf2Res = await wf2SavePromise;
		expect(wf2Res?.saved).toBe(true);
		expect(saveSpy.mock.calls.at(-1)?.[1].base).toEqual({ version: 7, checksum: 'sum-7' });
		expect(store.version).toBe(8);
		expect(store.sourceBase).toEqual({ version: 8, checksum: 'sum-8' });
		expect(store.saving).toBe(false);
	});

	it('load({ live: true }) shows the live version, not a newer draft', async () => {
		const store = new LispStudioState();
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_live',
			name: 'Live one',
			description: '',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 3,
			lastVersionNumber: 5,
			lispSource: null,
			layoutSidecar: null,
			version: 5
		});
		const liveSource = SMOKE_SOURCE.replace('"Studio Smoke"', '"Live three"');
		const draftSource = SMOKE_SOURCE.replace('"Studio Smoke"', '"Draft five"');
		const sourceSpy = vi
			.spyOn(core, 'workflowSource')
			.mockImplementation((_id, opts) =>
				Promise.resolve(
					opts?.version === 3
						? storedSource('wf_live', liveSource, 3, { latestVersion: 5, isLatest: false })
						: storedSource('wf_live', draftSource, 5, { currentVersion: 3, isCurrent: false })
				)
			);
		await store.load('wf_live', { live: true });
		expect(store.version).toBe(3);
		expect(store.lispSource).toBe(liveSource);
		expect(sourceSpy).toHaveBeenCalledWith('wf_live', { version: 3, includeSidecar: true });

		// Someone editing gets the draft.
		await store.load('wf_live');
		expect(store.version).toBe(5);
		expect(store.lispSource).toBe(draftSource);
	});

	it('guards run() activeRunId, lastError, and running across concurrent load()', async () => {
		const store = new LispStudioState();
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_2',
			name: 'Workflow Two',
			description: 'Second',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 3,
			lastVersionNumber: 3,
			lispSource: SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow Two"'),
			layoutSidecar: null,
			version: 3
		});
		vi.spyOn(core, 'workflowSource').mockRejectedValue(sourceNotFound());

		// Subcase A: stale wf_1 executeWorkflow resolve cannot clobber wf_2 activeRunId or running
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Workflow One',
			version: 1
		});
		const execGate1 = createDeferred<Awaited<ReturnType<typeof core.executeWorkflow>>>();
		const execGate2 = createDeferred<Awaited<ReturnType<typeof core.executeWorkflow>>>();
		const executeSpy = vi
			.spyOn(core, 'executeWorkflow')
			.mockImplementation((wfId) => (wfId === 'wf_1' ? execGate1.promise : execGate2.promise));

		const run1Promise = store.run({ data: { amount: 10 } });
		await vi.waitFor(() =>
			expect(executeSpy).toHaveBeenCalledWith('wf_1', expect.anything(), expect.any(Number))
		);

		await store.load('wf_2');
		expect(store.workflowId).toBe('wf_2');
		expect(store.running).toBe(false);
		expect(store.activeRunId).toBeNull();

		const run2Promise = store.run({ data: { amount: 20 } });
		await vi.waitFor(() =>
			expect(executeSpy).toHaveBeenCalledWith('wf_2', expect.anything(), expect.any(Number))
		);
		expect(store.running).toBe(true);

		execGate1.resolve({ instanceId: 'run_wf1', status: 'running' });
		expect(await run1Promise).toBeNull();
		expect(store.activeRunId).toBeNull();
		expect(store.running).toBe(true);

		execGate2.resolve({ instanceId: 'run_wf2', status: 'running' });
		expect(await run2Promise).toBe('run_wf2');
		expect(store.activeRunId).toBe('run_wf2');
		expect(store.running).toBe(false);

		// Subcase B: stale wf_1 executeWorkflow rejection cannot clobber wf_2 lastError
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Workflow One',
			version: 1
		});
		let rejectExec1!: (err: Error) => void;
		executeSpy.mockImplementationOnce(
			() =>
				new Promise((_, reject) => {
					rejectExec1 = reject;
				})
		);

		const failingRun1 = store.run({ data: { amount: 10 } });
		await vi.waitFor(() => expect(rejectExec1).toBeTypeOf('function'));

		await store.load('wf_2');
		rejectExec1(new Error('wf_1 execute failed'));
		expect(await failingRun1).toBeNull();
		expect(store.workflowId).toBe('wf_2');
		expect(store.lastError).toBeNull();
		expect(store.running).toBe(false);
	});

	it('re-prunes orphaned keys in prepareSidecarForSave() during concurrent sidecar edits/setViewport() and >8 mutation bursts', async () => {
		const store = new LispStudioState();
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));

		// Subcase A: concurrent node-layout edit + setViewport during 1st prune triggers re-prune & strips stale-orphan
		await store.initFromSource(
			SMOKE_SOURCE,
			{
				schemaVersion: 1,
				nodes: {
					'log-total': { collapsed: false },
					'stale-orphan': { collapsed: true }
				}
			},
			{ workflowId: 'wf_prep_1', workflowName: 'Prep 1', version: 1 }
		);

		const gateA = createDeferred();
		let pruneCallsA = 0;
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			pruneCallsA += 1;
			if (pruneCallsA === 1) {
				await gateA.promise;
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const savePromiseA = store.save();
		await vi.waitFor(() => expect(pruneCallsA).toBe(1));
		store.layoutSidecar = normalizeLayoutSidecar({
			...store.layoutSidecar,
			nodes: { ...store.layoutSidecar.nodes, 'split-delay': { position: { x: 25, y: 35 } } }
		});
		store.setViewport({ x: 55, y: 65, zoom: 1.4 });
		gateA.resolve();

		const saveResA = await savePromiseA;
		expect(saveResA?.saved).toBe(true);
		expect(pruneCallsA).toBe(2);
		expect(store.layoutSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(store.layoutSidecar.nodes['log-total']).toBeDefined();
		expect(store.layoutSidecar.nodes['split-delay']?.position).toEqual({ x: 25, y: 35 });
		expect(store.layoutSidecar.viewport).toEqual({ x: 55, y: 65, zoom: 1.4 });
		expect(store.dirty).toBe(false);
		const payloadA = saveSpy.mock.calls[0][1].layoutSidecar!;
		expect(payloadA.nodes['stale-orphan']).toBeUndefined();
		expect(payloadA.nodes['log-total']).toBeDefined();
		expect(payloadA.nodes['split-delay']?.position).toEqual({ x: 25, y: 35 });
		expect(payloadA.viewport).toEqual({ x: 55, y: 65, zoom: 1.4 });

		// Subcase B: >8 concurrent setViewport bursts converge via fallback removedKeys merge
		await store.initFromSource(
			SMOKE_SOURCE,
			{
				schemaVersion: 1,
				nodes: {
					'log-total': { collapsed: false },
					'stale-orphan': { collapsed: true }
				}
			},
			{ workflowId: 'wf_prep_2', workflowName: 'Prep 2', version: 1 }
		);

		const gatesB = Array.from({ length: 8 }, () => createDeferred());
		let pruneCallsB = 0;
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCallsB++;
			if (gatesB[idx]) {
				await gatesB[idx].promise;
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const savePromiseB = store.save();
		for (let i = 0; i < 8; i++) {
			await vi.waitFor(() => expect(pruneCallsB).toBe(i + 1));
			store.setViewport({ x: (i + 1) * 15, y: (i + 1) * 15, zoom: 1 });
			gatesB[i].resolve();
		}

		const saveResB = await savePromiseB;
		expect(saveResB?.saved).toBe(true);
		expect(pruneCallsB).toBe(8);
		expect(store.layoutSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(store.layoutSidecar.nodes['log-total']).toBeDefined();
		expect(store.layoutSidecar.viewport).toEqual({ x: 120, y: 120, zoom: 1 });
		expect(store.dirty).toBe(false);
		const payloadB = saveSpy.mock.calls[1][1].layoutSidecar!;
		expect(payloadB.nodes['stale-orphan']).toBeUndefined();
		expect(payloadB.nodes['log-total']).toBeDefined();
		expect(payloadB.viewport).toEqual({ x: 120, y: 120, zoom: 1 });
	});

	it('handles >8 applyEdit() prune non-convergence with late deleted-key toggle and failed attempt 8', async () => {
		const store = new LispStudioState();

		// Subcase A (Probe 1c): >8 mutations during deleteNode with late toggleContainerCollapsed on deleted key
		await store.initFromSource(SMOKE_SOURCE, {
			schemaVersion: 1,
			nodes: { 'split-items': { collapsed: false } }
		});

		const editGateA = createDeferred();
		const pruneGatesA = Array.from({ length: 8 }, () => createDeferred());
		let editStartedA = false;
		let pruneCallsA = 0;

		wasmOverrides.applyLispUiEdit = async (actual, ...args) => {
			editStartedA = true;
			await editGateA.promise;
			return actual.applyLispUiEdit(...args);
		};
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCallsA++;
			if (pruneGatesA[idx]) {
				await pruneGatesA[idx].promise;
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const deletePromise = store.applyEdit({ op: 'deleteNode', nodeId: 'split-items' });
		await vi.waitFor(() => expect(editStartedA).toBe(true));
		// Force prune path by changing layoutSidecar while applyLispUiEdit awaits
		store.setViewport({ x: 5, y: 5, zoom: 1 });
		editGateA.resolve();

		for (let i = 0; i < 7; i++) {
			await vi.waitFor(() => expect(pruneCallsA).toBe(i + 1));
			store.setViewport({ x: (i + 1) * 10, y: (i + 1) * 10, zoom: 1 });
			pruneGatesA[i].resolve();
		}

		await vi.waitFor(() => expect(pruneCallsA).toBe(8));
		await store.toggleContainerCollapsed('split-items');
		pruneGatesA[7].resolve();

		expect(await deletePromise).toBe(true);
		expect(pruneCallsA).toBe(8);
		expect(store.lispSource).not.toContain('split-items');
		expect(store.layoutSidecar.nodes['split-items']).toBeUndefined();
		expect(store.layoutSidecar.viewport).toEqual({ x: 70, y: 70, zoom: 1 });

		// Subcase B (Probe 1d): >8 mutations where attempt 8 prune fails after attempt 7 succeeded
		await store.initFromSource(SMOKE_SOURCE);
		const editGateB = createDeferred();
		const pruneGatesB = Array.from({ length: 8 }, () => createDeferred());
		let editStartedB = false;
		let pruneCallsB = 0;

		wasmOverrides.applyLispUiEdit = async (actual, ...args) => {
			editStartedB = true;
			await editGateB.promise;
			return actual.applyLispUiEdit(...args);
		};
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCallsB++;
			if (pruneGatesB[idx]) {
				await pruneGatesB[idx].promise;
			}
			if (idx === 7) {
				return { success: false, error: 'prune failed' };
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const insertPromise = store.applyEdit({
			op: 'insertAt',
			anchor: { kind: 'afterNode', afterNodeId: 'log-total' },
			exprSource: '^{:id "probe-1d-delay"} (wf/delay 40)'
		});
		await vi.waitFor(() => expect(editStartedB).toBe(true));
		store.setViewport({ x: 5, y: 5, zoom: 1 });
		editGateB.resolve();

		for (let i = 0; i < 6; i++) {
			await vi.waitFor(() => expect(pruneCallsB).toBe(i + 1));
			store.setViewport({ x: (i + 1) * 10, y: (i + 1) * 10, zoom: 1 });
			pruneGatesB[i].resolve();
		}

		await vi.waitFor(() => expect(pruneCallsB).toBe(7));
		await store.toggleContainerCollapsed('split-items');
		pruneGatesB[6].resolve();

		await vi.waitFor(() => expect(pruneCallsB).toBe(8));
		store.setViewport({ x: 99, y: 99, zoom: 1 });
		pruneGatesB[7].resolve();

		expect(await insertPromise).toBe(true);
		expect(pruneCallsB).toBe(8);
		expect(store.lispSource).toContain('probe-1d-delay');
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);
		expect(store.layoutSidecar.viewport).toEqual({ x: 99, y: 99, zoom: 1 });
	});

	it('ignores pre-commit run() resolution after same-workflow load() reload (New Challenge A)', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Workflow One',
			version: 1
		});

		const detailGate = createDeferred<Awaited<ReturnType<typeof core.workflowDetail>>>();
		const execGate = createDeferred<Awaited<ReturnType<typeof core.executeWorkflow>>>();
		const sourceGate = createDeferred<WorkflowSource>();
		const detailSpy = vi.spyOn(core, 'workflowDetail').mockImplementation(() => detailGate.promise);
		vi.spyOn(core, 'workflowSource').mockImplementation(() => sourceGate.promise);
		const executeSpy = vi.spyOn(core, 'executeWorkflow').mockImplementation(() => execGate.promise);

		const reloadPromise = store.load('wf_1');
		await vi.waitFor(() => expect(detailSpy).toHaveBeenCalledWith('wf_1'));

		const midRunPromise = store.run({ data: { amount: 50 } });
		await vi.waitFor(() =>
			expect(executeSpy).toHaveBeenCalledWith('wf_1', expect.anything(), expect.any(Number))
		);
		expect(store.running).toBe(true);

		detailGate.resolve({
			id: 'wf_1',
			name: 'Workflow One Reloaded',
			description: 'Reloaded',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 2,
			lastVersionNumber: 2,
			lispSource: SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow One Reloaded"'),
			layoutSidecar: null,
			version: 2
		});
		sourceGate.resolve(
			storedSource('wf_1', SMOKE_SOURCE.replace('"Studio Smoke"', '"Workflow One Reloaded"'), 2)
		);
		await reloadPromise;

		expect(store.workflowId).toBe('wf_1');
		expect(store.version).toBe(2);
		expect(store.activeRunId).toBeNull();
		expect(store.running).toBe(false);

		execGate.resolve({ instanceId: 'stale_pre_reload_run', status: 'running' });
		expect(await midRunPromise).toBeNull();
		expect(store.activeRunId).toBeNull();
		expect(store.running).toBe(false);
		expect(store.lastError).toBeNull();
	});

	it('aborts compile() and preserves dirty/lastError when saveWorkflowSource() rejects with a validation error (New Challenge B)', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_b',
			workflowName: 'Challenge B',
			version: 2,
			sourceBase: { version: 2, checksum: 'sum-2' }
		});
		const dirtySource = SMOKE_SOURCE.replace('"Total: "', '"Dirty B: "');
		await store.setSource(dirtySource);
		expect(store.dirty).toBe(true);

		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockRejectedValueOnce(new ApiRequestError(400, 'validation_error', 'Validation rejected'));
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_b',
			version: '3',
			recompiled: true
		});

		const compileRes = await store.compile();
		expect(compileRes).toBeNull();
		expect(saveSpy).toHaveBeenCalledTimes(1);
		expect(compileSpy).not.toHaveBeenCalled();
		expect(store.dirty).toBe(true);
		expect(store.version).toBe(2);
		expect(store.lispSource).toBe(dirtySource);
		expect(store.sourceBase).toEqual({ version: 2, checksum: 'sum-2' });
		expect(store.conflict).toBeNull();
		expect(store.lastError).toBe('Validation rejected');
		expect(store.compiling).toBe(false);

		// Also verify save() surfaces a thrown validation error and keeps dirty/version/base
		saveSpy.mockRejectedValueOnce(new ApiRequestError(400, 'validation_error', 'Save rejected'));
		const saveRes = await store.save();
		expect(saveRes).toBeNull();
		expect(store.dirty).toBe(true);
		expect(store.version).toBe(2);
		expect(store.sourceBase).toEqual({ version: 2, checksum: 'sum-2' });
		expect(store.lastError).toBe('Save rejected');
		expect(store.saving).toBe(false);
	});

	it('preserves active wf_1 save() state and completion when concurrent load(wf_2) rejects 404 (New Challenge C)', async () => {
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_1',
			workflowName: 'Workflow One',
			version: 1
		});
		await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty WF1: "'));

		const saveGate = createDeferred<Awaited<ReturnType<typeof core.saveWorkflowSource>>>();
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockImplementation(() => saveGate.promise);

		let rejectDetail!: (err: Error) => void;
		const detailSpy = vi.spyOn(core, 'workflowDetail').mockImplementation(
			() =>
				new Promise((_, reject) => {
					rejectDetail = reject;
				})
		);

		vi.spyOn(core, 'workflowSource').mockRejectedValue(sourceNotFound());

		const savePromise = store.save();
		await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(1));
		expect(store.saving).toBe(true);

		const loadPromise = store.load('wf_2').catch((err: unknown) => err);
		await vi.waitFor(() => expect(detailSpy).toHaveBeenCalledWith('wf_2'));
		expect(store.saving).toBe(true);
		expect(store.workflowId).toBe('wf_1');

		rejectDetail(new Error('404 not found'));
		const loadErr = await loadPromise;
		expect(loadErr).toBeInstanceOf(Error);

		expect(store.saving).toBe(true);
		expect(store.workflowId).toBe('wf_1');
		expect(store.dirty).toBe(true);
		expect(store.version).toBe(1);

		saveGate.resolve(saveResult(2));
		const saveRes = await savePromise;
		expect(saveRes?.saved).toBe(true);
		expect(store.saving).toBe(false);
		expect(store.version).toBe(2);
		expect(store.dirty).toBe(false);
		expect(store.workflowId).toBe('wf_1');
	});

	it('prunes both stale-orphan and removed log-total on >8 prepareSidecarForSave() burst with setSource() on attempt 8 (New Challenge D)', async () => {
		const SOURCE_WITHOUT_LOG = SMOKE_SOURCE.replace(
			'        total (+ (:amount data) tax)\n        _ ^{:id "log-total"} (wf/log :info (str "Total: " total))]\n',
			'        total (+ (:amount data) tax)]\n'
		);
		expect(SOURCE_WITHOUT_LOG).not.toContain('log-total');

		const store = new LispStudioState();
		await store.initFromSource(
			SMOKE_SOURCE,
			{
				schemaVersion: 1,
				nodes: {
					'log-total': { collapsed: false },
					'stale-orphan': { collapsed: true }
				}
			},
			{ workflowId: 'wf_d', workflowName: 'Challenge D', version: 1 }
		);

		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));

		const gates = Array.from({ length: 8 }, () => createDeferred());
		let pruneCalls = 0;
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCalls++;
			if (gates[idx]) {
				await gates[idx].promise;
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const savePromise = store.save();
		for (let i = 0; i < 7; i++) {
			await vi.waitFor(() => expect(pruneCalls).toBe(i + 1));
			store.setViewport({ x: (i + 1) * 15, y: (i + 1) * 15, zoom: 1 });
			gates[i].resolve();
		}

		await vi.waitFor(() => expect(pruneCalls).toBe(8));
		const setSourcePromise = store.setSource(SOURCE_WITHOUT_LOG);
		store.setViewport({ x: 120, y: 120, zoom: 1 });
		gates[7].resolve();

		const [saveRes] = await Promise.all([savePromise, setSourcePromise]);
		expect(saveRes?.saved).toBe(true);
		expect(saveSpy).toHaveBeenCalledTimes(1);

		const sentSidecar = saveSpy.mock.calls[0][1].layoutSidecar!;
		expect(sentSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(sentSidecar.nodes['log-total']).toBeUndefined();
		expect(sentSidecar.viewport).toEqual({ x: 120, y: 120, zoom: 1 });
		expect(store.layoutSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(store.layoutSidecar.nodes['log-total']).toBeUndefined();
		expect(store.layoutSidecar.viewport).toEqual({ x: 120, y: 120, zoom: 1 });
		expect(store.dirty).toBe(false);
	});

	it('prunes both stale-orphan and removed log-total across a 3-stage setSource() burst during prepareSidecarForSave() (New Challenge D3)', async () => {
		const STAGE_1 = SMOKE_SOURCE.replace('"Total: "', '"Stage 1: "');
		const STAGE_2 = SMOKE_SOURCE.replace('"Total: "', '"Stage 2: "');
		const STAGE_3 = SMOKE_SOURCE.replace(
			'        total (+ (:amount data) tax)\n        _ ^{:id "log-total"} (wf/log :info (str "Total: " total))]\n',
			'        total (+ (:amount data) tax)]\n'
		);
		expect(STAGE_3).not.toContain('log-total');

		const store = new LispStudioState();
		await store.initFromSource(
			SMOKE_SOURCE,
			{
				schemaVersion: 1,
				nodes: {
					'log-total': { collapsed: false },
					'stale-orphan': { collapsed: true }
				}
			},
			{ workflowId: 'wf_d3', workflowName: 'Challenge D3', version: 1 }
		);

		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));

		const gates = Array.from({ length: 8 }, () => createDeferred());
		let pruneCalls = 0;
		const postLoopPruneGate = createDeferred();
		wasmOverrides.pruneLispLayoutSidecar = async (actual, ...args) => {
			const idx = pruneCalls++;
			if (gates[idx]) {
				await gates[idx].promise;
			} else if (idx === 8) {
				await postLoopPruneGate.promise;
			}
			return actual.pruneLispLayoutSidecar(...args);
		};

		const revalGate1 = createDeferred();
		let revalStartedForStage2 = false;
		wasmOverrides.validateLispWorkflow = async (actual, src, ...rest) => {
			if (src === STAGE_2 && !revalStartedForStage2) {
				revalStartedForStage2 = true;
				await revalGate1.promise;
			}
			return actual.validateLispWorkflow(src, ...rest);
		};

		const savePromise = store.save();
		for (let i = 0; i < 7; i++) {
			await vi.waitFor(() => expect(pruneCalls).toBe(i + 1));
			store.setViewport({ x: (i + 1) * 10, y: (i + 1) * 10, zoom: 1 });
			gates[i].resolve();
		}

		// Stage 1: setSource(STAGE_1) on attempt 8
		await vi.waitFor(() => expect(pruneCalls).toBe(8));
		const p1 = store.setSource(STAGE_1);
		gates[7].resolve();

		// Stage 2: setSource(STAGE_2) while Promise.all([prune(STAGE_1), validate(STAGE_1)]) is awaiting
		await vi.waitFor(() => expect(pruneCalls).toBe(9));
		const p2 = store.setSource(STAGE_2);
		postLoopPruneGate.resolve();

		// Stage 3: setSource(STAGE_3) while secondary validateLispWorkflow(STAGE_2) is awaiting
		await vi.waitFor(() => expect(revalStartedForStage2).toBe(true));
		const p3 = store.setSource(STAGE_3);
		store.setViewport({ x: 99, y: 99, zoom: 1 });
		revalGate1.resolve();

		const [saveRes] = await Promise.all([savePromise, p1, p2, p3]);
		expect(saveRes?.saved).toBe(true);
		expect(saveSpy).toHaveBeenCalledTimes(1);

		const sentSidecar = saveSpy.mock.calls[0][1].layoutSidecar!;
		expect(sentSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(sentSidecar.nodes['log-total']).toBeUndefined();
		expect(sentSidecar.viewport).toEqual({ x: 99, y: 99, zoom: 1 });
		expect(store.layoutSidecar.nodes['stale-orphan']).toBeUndefined();
		expect(store.layoutSidecar.nodes['log-total']).toBeUndefined();
		expect(store.layoutSidecar.viewport).toEqual({ x: 99, y: 99, zoom: 1 });
		expect(store.dirty).toBe(false);
	});
	it('load() takes source, sidecar and base from workflowSource and save() advances the base', async () => {
		const STORED = SMOKE_SOURCE.replace('"Total: "', '"Stored: "');
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_src',
			name: 'Source Workflow',
			description: 'Desc',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 5,
			lastVersionNumber: 5,
			lispSource: SMOKE_SOURCE,
			layoutSidecar: null
		});
		const sourceSpy = vi.spyOn(core, 'workflowSource').mockResolvedValue(
			storedSource('wf_src', STORED, 5, {
				layoutSidecar: 'present',
				layoutSidecarJson: { schemaVersion: 1, nodes: { 'split-items': { collapsed: true } } }
			})
		);
		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockResolvedValueOnce(saveResult(6))
			.mockResolvedValueOnce(saveResult(6, { createdVersion: false, checksum: 'sum-6b' }));

		const store = new LispStudioState();
		await store.load('wf_src');

		expect(sourceSpy).toHaveBeenCalledWith('wf_src', { includeSidecar: true });
		expect(store.lispSource).toBe(STORED);
		expect(store.sourceBase).toEqual({ version: 5, checksum: 'sum-5' });
		expect(store.layoutSidecar.nodes['split-items']?.collapsed).toBe(true);
		expect(store.flowGraph?.nodes.find((n) => n.id === 'split-items')?.collapsed).toBe(true);
		expect(store.dirty).toBe(false);

		const edit1 = STORED.replace('"Stored: "', '"Edit 1: "');
		await store.setSource(edit1);
		const res1 = await store.save();
		expect(res1?.saved).toBe(true);
		expect(saveSpy).toHaveBeenCalledTimes(1);
		const [savedId, body1] = saveSpy.mock.calls[0];
		expect(savedId).toBe('wf_src');
		expect(body1.source).toBe(edit1);
		expect(body1.base).toEqual({ version: 5, checksum: 'sum-5' });
		expect(body1.layoutSidecar?.nodes['split-items']?.collapsed).toBe(true);
		expect(store.sourceBase).toEqual({ version: 6, checksum: 'sum-6' });
		expect(store.version).toBe(6);
		expect(store.dirty).toBe(false);

		// The next save is based on what the previous save wrote
		const edit2 = STORED.replace('"Stored: "', '"Edit 2: "');
		await store.setSource(edit2);
		const res2 = await store.save();
		expect(res2?.saved).toBe(true);
		expect(saveSpy.mock.calls[1][1].source).toBe(edit2);
		expect(saveSpy.mock.calls[1][1].base).toEqual({ version: 6, checksum: 'sum-6' });
		expect(store.sourceBase).toEqual({ version: 6, checksum: 'sum-6b' });
		expect(store.dirty).toBe(false);
	});

	it('records a 409 source_conflict on save() and takeTheirs() swaps in the stored source (undo restores mine)', async () => {
		const MINE = SMOKE_SOURCE.replace('"Total: "', '"Mine: "');
		const THEIRS = SMOKE_SOURCE.replace(
			'^{:id "split-delay"} (wf/delay 10)',
			'^{:id "theirs-delay"} (wf/delay 10)'
		);
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_conflict',
			workflowName: 'Conflict',
			version: 3,
			sourceBase: { version: 3, checksum: 'sum-3' }
		});
		await store.setSource(MINE);

		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockRejectedValueOnce(sourceConflict(4, THEIRS));

		const res = await store.save();
		expect(res).toBeNull();
		expect(saveSpy.mock.calls[0][1].base).toEqual({ version: 3, checksum: 'sum-3' });
		expect(store.conflict).toEqual({ version: 4, checksum: 'sum-4', source: THEIRS });
		expect(store.lastError).toContain('Version 4');
		expect(store.dirty).toBe(true);
		expect(store.lispSource).toBe(MINE);
		expect(store.sourceBase).toEqual({ version: 3, checksum: 'sum-3' });
		expect(store.version).toBe(3);
		expect(store.saving).toBe(false);

		await store.takeTheirs();
		expect(store.lispSource).toBe(THEIRS);
		expect(store.sourceBase).toEqual({ version: 4, checksum: 'sum-4' });
		expect(store.version).toBe(4);
		expect(store.conflict).toBeNull();
		expect(store.lastError).toBeNull();
		expect(store.dirty).toBe(false);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'theirs-delay')).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'split-delay')).toBe(false);

		// takeTheirs() with no pending conflict is a no-op
		await store.takeTheirs();
		expect(store.lispSource).toBe(THEIRS);

		expect(await store.undo()).toBe(true);
		expect(store.lispSource).toBe(MINE);
		expect(store.dirty).toBe(true);
		expect(store.flowGraph?.nodes.some((n) => n.id === 'split-delay')).toBe(true);
	});

	it('overwrite() re-saves mine against the conflicting version and clears the conflict', async () => {
		const MINE = SMOKE_SOURCE.replace('"Total: "', '"Mine: "');
		const THEIRS = SMOKE_SOURCE.replace('"Total: "', '"Theirs: "');
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_over',
			workflowName: 'Overwrite',
			version: 3,
			sourceBase: { version: 3, checksum: 'sum-3' }
		});
		await store.setSource(MINE);

		expect(await store.overwrite()).toBeNull();

		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockRejectedValueOnce(sourceConflict(4, THEIRS))
			.mockResolvedValueOnce(saveResult(5));

		expect(await store.save()).toBeNull();
		expect(store.conflict?.version).toBe(4);

		const res = await store.overwrite();
		expect(res?.saved).toBe(true);
		expect(saveSpy).toHaveBeenCalledTimes(2);
		expect(saveSpy.mock.calls[1][1].source).toBe(MINE);
		expect(saveSpy.mock.calls[1][1].base).toEqual({ version: 4, checksum: 'sum-4' });
		expect(store.conflict).toBeNull();
		expect(store.lastError).toBeNull();
		expect(store.lispSource).toBe(MINE);
		expect(store.sourceBase).toEqual({ version: 5, checksum: 'sum-5' });
		expect(store.version).toBe(5);
		expect(store.dirty).toBe(false);
	});

	it('compile() does not compile when its auto-save hits a source conflict', async () => {
		const MINE = SMOKE_SOURCE.replace('"Total: "', '"Mine: "');
		const THEIRS = SMOKE_SOURCE.replace('"Total: "', '"Theirs: "');
		const store = new LispStudioState();
		await store.initFromSource(SMOKE_SOURCE, undefined, {
			workflowId: 'wf_cc',
			workflowName: 'Compile Conflict',
			version: 3,
			sourceBase: { version: 3, checksum: 'sum-3' }
		});
		await store.setSource(MINE);

		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockRejectedValueOnce(sourceConflict(4, THEIRS));
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_cc',
			version: '4',
			recompiled: true
		});

		const res = await store.compile();
		expect(res).toBeNull();
		expect(saveSpy).toHaveBeenCalledTimes(1);
		expect(compileSpy).not.toHaveBeenCalled();
		expect(store.conflict).toEqual({ version: 4, checksum: 'sum-4', source: THEIRS });
		expect(store.lastError).toContain('Version 4');
		expect(store.dirty).toBe(true);
		expect(store.lispSource).toBe(MINE);
		expect(store.version).toBe(3);
		expect(store.compiling).toBe(false);
	});

	it('edits, compiles and test-runs the latest version by number while an older one is live', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_draft',
			name: 'Draft Workflow',
			description: '',
			created: '2026-11-29T00:00:00Z',
			updated: '2026-11-29T00:00:00Z',
			currentVersionNumber: 4,
			lastVersionNumber: 5,
			lispSource: SMOKE_SOURCE,
			layoutSidecar: null
		});
		const sourceSpy = vi
			.spyOn(core, 'workflowSource')
			.mockResolvedValue(
				storedSource('wf_draft', SMOKE_SOURCE, 5, { currentVersion: 4, isCurrent: false })
			);
		const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
			success: true,
			workflowId: 'wf_draft',
			version: '5'
		});
		const executeSpy = vi
			.spyOn(core, 'executeWorkflow')
			.mockResolvedValue({ instanceId: 'run_draft', status: 'running' });

		const store = new LispStudioState();
		await store.load('wf_draft');
		expect(store.version).toBe(5);
		expect(store.publishedVersion).toBe(4);
		expect(store.isDraft).toBe(true);

		await store.compile();
		expect(compileSpy).toHaveBeenCalledWith('wf_draft', 5);
		await store.run({ data: {} });
		expect(executeSpy).toHaveBeenCalledWith('wf_draft', expect.anything(), 5);

		// Saving in place keeps the draft; a save that makes a new version re-reads what is live.
		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockResolvedValueOnce(saveResult(5, { createdVersion: false, checksum: 'sum-5b' }));
		await store.setSource(SMOKE_SOURCE.replace('"Studio Smoke"', '"Studio Smoke v6"'));
		await store.save();
		expect(saveSpy).toHaveBeenLastCalledWith(
			'wf_draft',
			expect.objectContaining({ base: { version: 5, checksum: 'sum-5' } })
		);
		expect(store.version).toBe(5);
		// Once on load, once for the live version's source (the change count and Discard draft).
		expect(sourceSpy).toHaveBeenCalledTimes(2);
		expect(sourceSpy).toHaveBeenCalledWith('wf_draft', { version: 4, includeSidecar: true });

		sourceSpy.mockResolvedValue(storedSource('wf_draft', SMOKE_SOURCE, 6, { currentVersion: 6 }));
		saveSpy.mockResolvedValueOnce(saveResult(6));
		await store.setSource(SMOKE_SOURCE.replace('"Studio Smoke"', '"Studio Smoke v7"'));
		await store.save();
		expect(store.version).toBe(6);
		await vi.waitFor(() => expect(store.publishedVersion).toBe(6));
		expect(store.isDraft).toBe(false);
	});

	describe('draft, autosave, publish and discard', () => {
		const LIVE = SMOKE_SOURCE;
		const DRAFT = SMOKE_SOURCE.replace('"Total: "', '"Draft total: "');

		function detail(id: string, current: number, latest: number) {
			return {
				id,
				name: 'Draft Model',
				description: '',
				created: '2026-11-29T00:00:00Z',
				updated: '2026-11-29T00:00:00Z',
				currentVersionNumber: current,
				lastVersionNumber: latest,
				lispSource: LIVE,
				layoutSidecar: null
			};
		}

		/** A workflow whose latest is `latest` and live is `current`; sources per version. */
		function serveVersions(id: string, current: number, latest: number, draft = LIVE) {
			vi.spyOn(core, 'workflowDetail').mockResolvedValue(detail(id, current, latest));
			return vi.spyOn(core, 'workflowSource').mockImplementation((_id, opts) =>
				Promise.resolve(
					opts?.version !== undefined && opts.version !== latest
						? storedSource(id, LIVE, opts.version, {
								latestVersion: latest,
								currentVersion: current,
								isLatest: false
							})
						: storedSource(id, current === latest ? LIVE : draft, latest, {
								currentVersion: current,
								isCurrent: current === latest
							})
				)
			);
		}

		beforeEach(() => {
			legacyAutosave?.mockRestore();
		});

		it('pins the live version before the first save, so the save makes a draft', async () => {
			serveVersions('wf_pin', 3, 3);
			const pinSpy = vi.spyOn(core, 'setCurrentVersion').mockResolvedValue(undefined);
			const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(4));
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_pin');
			expect(store.publishedVersion).toBe(3);
			expect(store.isDraft).toBe(false);
			expect(store.changeCount).toBe(0);

			await store.setSource(DRAFT);
			expect(store.changeCount).toBe(1);
			expect(store.draftChanges?.[0]).toMatchObject({ kind: 'changed', id: 'log-total' });
			await store.save();
			expect(pinSpy).toHaveBeenCalledWith('wf_pin', 3);
			expect(pinSpy.mock.invocationCallOrder[0]).toBeLessThan(saveSpy.mock.invocationCallOrder[0]);
			expect(store.version).toBe(4);
			expect(store.publishedVersion).toBe(3);
			expect(store.isDraft).toBe(true);
			expect(store.justSaved).toBe(true);

			// The draft exists now: later saves rewrite it in place without pinning again.
			saveSpy.mockResolvedValueOnce(saveResult(4, { createdVersion: false, checksum: 'sum-4b' }));
			await store.setSource(DRAFT.replace('Draft total', 'Draft total 2'));
			await store.save();
			expect(pinSpy).toHaveBeenCalledTimes(1);
			expect(store.version).toBe(4);
		});

		it('does not save when pinning the live version fails', async () => {
			serveVersions('wf_pin_fail', 2, 2);
			vi.spyOn(core, 'setCurrentVersion').mockRejectedValue(
				new ApiRequestError(403, 'forbidden', 'No')
			);
			const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(3));
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_pin_fail');
			await store.setSource(DRAFT);
			expect(await store.save()).toBeNull();
			expect(saveSpy).not.toHaveBeenCalled();
			expect(store.dirty).toBe(true);
			expect(store.lastError).toContain('version 2 live');
		});

		it('autosaves once after a burst of edits, and not while the source has errors', async () => {
			const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));
			const store = new LispStudioState();
			await store.initFromSource(LIVE, undefined, {
				workflowId: 'wf_auto',
				version: 1,
				sourceBase: { version: 1, checksum: 'sum-1' }
			});
			store.autosaveDelayMs = 40;

			await store.setSource(LIVE.replace('"Total: "', '"A: "'));
			await store.setSource(LIVE.replace('"Total: "', '"AB: "'));
			await store.setSource(DRAFT);
			expect(store.autosavePending).toBe(true);
			expect(saveSpy).not.toHaveBeenCalled();
			await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(1));
			expect(saveSpy.mock.calls[0][1].source).toBe(DRAFT);
			await vi.waitFor(() => expect(store.dirty).toBe(false));
			expect(store.justSaved).toBe(true);

			// Errors: the draft stays unsaved until they are fixed.
			await store.setSource(BROKEN_SYNTAX_SOURCE);
			expect(store.justSaved).toBe(false);
			expect(store.hasErrorDiagnostics).toBe(true);
			await new Promise((r) => setTimeout(r, 120));
			expect(saveSpy).toHaveBeenCalledTimes(1);
			expect(store.dirty).toBe(true);
			expect(await store.saveNow()).toBeNull();
			expect(saveSpy).toHaveBeenCalledTimes(1);

			await store.setSource(DRAFT.replace('Draft total', 'Fixed'));
			await vi.waitFor(() => expect(saveSpy).toHaveBeenCalledTimes(2));

			// Read-only views never autosave.
			store.autosaveEnabled = false;
			await store.setSource(DRAFT);
			expect(store.autosavePending).toBe(false);
		});

		it('saveNow() saves at once and cancels the pending autosave', async () => {
			const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue(saveResult(2));
			const store = new LispStudioState();
			await store.initFromSource(LIVE, undefined, { workflowId: 'wf_now', version: 1 });
			store.autosaveDelayMs = 10_000;
			await store.setSource(DRAFT);
			expect(store.autosavePending).toBe(true);
			const res = await store.saveNow();
			expect(res?.saved).toBe(true);
			expect(store.autosavePending).toBe(false);
			expect(saveSpy).toHaveBeenCalledTimes(1);
		});

		it('publish() saves what is unsaved, compiles the draft, then makes it live', async () => {
			serveVersions('wf_pub', 4, 5, DRAFT);
			const saveSpy = vi
				.spyOn(core, 'saveWorkflowSource')
				.mockResolvedValue(saveResult(5, { createdVersion: false, checksum: 'sum-5b' }));
			const compileSpy = vi
				.spyOn(core, 'compileWorkflow')
				.mockResolvedValue({ success: true, workflowId: 'wf_pub', version: '5' });
			const pinSpy = vi.spyOn(core, 'setCurrentVersion').mockResolvedValue(undefined);

			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_pub');
			expect(store.isDraft).toBe(true);
			await vi.waitFor(() => expect(store.liveSource).toBe(LIVE));
			expect(store.changeCount).toBe(1);

			const more = DRAFT.replace('(wf/delay 10', '(wf/delay 20');
			await store.setSource(more);
			expect(store.changeCount).toBe(2);

			expect(await store.publish()).toBe(true);
			expect(saveSpy).toHaveBeenCalledTimes(1);
			expect(saveSpy.mock.calls[0][1].source).toBe(more);
			expect(compileSpy).toHaveBeenCalledWith('wf_pub', 5);
			expect(pinSpy).toHaveBeenCalledTimes(1);
			expect(pinSpy).toHaveBeenCalledWith('wf_pub', 5);
			expect(compileSpy.mock.invocationCallOrder[0]).toBeLessThan(
				pinSpy.mock.invocationCallOrder[0]
			);
			expect(store.publishedVersion).toBe(5);
			expect(store.isDraft).toBe(false);
			expect(store.changeCount).toBe(0);
			expect(store.publishing).toBe(false);
		});

		it('publish() is blocked by errors and stops when the compile fails', async () => {
			serveVersions('wf_pub_err', 4, 5, DRAFT);
			const compileSpy = vi.spyOn(core, 'compileWorkflow').mockResolvedValue({
				success: false,
				workflowId: 'wf_pub_err',
				version: '5',
				error: 'bad'
			});
			const pinSpy = vi.spyOn(core, 'setCurrentVersion').mockResolvedValue(undefined);
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_pub_err');

			await store.setSource(BROKEN_SYNTAX_SOURCE);
			expect(await store.publish()).toBe(false);
			expect(compileSpy).not.toHaveBeenCalled();
			expect(store.lastError).toContain('problems');

			await store.undo();
			store.dirty = false;
			expect(await store.publish()).toBe(false);
			expect(compileSpy).toHaveBeenCalledTimes(1);
			expect(pinSpy).not.toHaveBeenCalled();
			expect(store.publishedVersion).toBe(4);
			expect(store.lastError).toBe('bad');
		});

		it('discardDraft() saves the live source over the draft and starts undo over', async () => {
			serveVersions('wf_discard', 4, 5, DRAFT);
			const saveSpy = vi
				.spyOn(core, 'saveWorkflowSource')
				.mockResolvedValue(saveResult(5, { createdVersion: false, checksum: 'sum-5c' }));
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_discard');
			await vi.waitFor(() => expect(store.liveSource).toBe(LIVE));
			await store.setSource(DRAFT.replace('(wf/delay 10', '(wf/delay 30'));
			expect(store.canUndo).toBe(true);

			expect(await store.discardDraft()).toBe(true);
			expect(store.justSaved).toBe(false);
			expect(saveSpy).toHaveBeenCalledTimes(1);
			expect(saveSpy.mock.calls[0][1]).toMatchObject({
				source: LIVE,
				base: { version: 5, checksum: 'sum-5' }
			});
			expect(store.lispSource).toBe(LIVE);
			expect(store.dirty).toBe(false);
			expect(store.canUndo).toBe(false);
			expect(store.canRedo).toBe(false);
			expect(store.changeCount).toBe(0);
			expect(store.sourceBase).toEqual({ version: 5, checksum: 'sum-5c' });
		});

		it('discardDraft() with no draft on the server just drops the unsaved edits', async () => {
			serveVersions('wf_discard_local', 3, 3);
			const saveSpy = vi.spyOn(core, 'saveWorkflowSource');
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_discard_local');
			await store.setSource(DRAFT);
			expect(await store.discardDraft()).toBe(true);
			expect(saveSpy).not.toHaveBeenCalled();
			expect(store.lispSource).toBe(LIVE);
			expect(store.dirty).toBe(false);
			expect(store.canUndo).toBe(false);
		});

		it('discardDraft() on a draft over an uninitialized v1 (empty source) restores defaultLispTemplate', async () => {
			const expectedStarter = defaultLispTemplate('Ops Audit Workflow');
			const v2Draft = expectedStarter.replace('{:ok true}', '{:ok true :edited true}');
			vi.spyOn(core, 'workflowDetail').mockResolvedValue({
				...detail('wf_empty_v1', 1, 2),
				name: 'Ops Audit Workflow',
				lispSource: v2Draft
			});
			vi.spyOn(core, 'workflowSource').mockImplementation((_id, opts) =>
				Promise.resolve(
					opts?.version === 1
						? storedSource('wf_empty_v1', '', 1, {
								latestVersion: 2,
								currentVersion: 1,
								isLatest: false
							})
						: storedSource('wf_empty_v1', v2Draft, 2, {
								currentVersion: 1,
								isCurrent: false
							})
				)
			);
			const saveSpy = vi
				.spyOn(core, 'saveWorkflowSource')
				.mockResolvedValue(saveResult(2, { createdVersion: false, checksum: 'sum-2b' }));

			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_empty_v1');
			await vi.waitFor(() => expect(store.liveSource).toBe(expectedStarter));
			expect(store.changeCount).not.toBeNull();

			expect(await store.discardDraft()).toBe(true);
			expect(saveSpy).toHaveBeenCalledTimes(1);
			expect(saveSpy.mock.calls[0][1].source).toBe(expectedStarter);
			expect(store.lispSource).toBe(expectedStarter);
			expect(store.hasSyntaxError).toBe(false);
			expect(store.dirty).toBe(false);
			expect(store.changeCount).toBe(0);
			expect(store.discarding).toBe(false);
		});

		it('discardDraft() fetches empty v1 source when liveSource is still null and falls back to defaultLispTemplate', async () => {
			const expectedStarter = defaultLispTemplate('Ops Audit Workflow');
			const v2Draft = expectedStarter.replace('{:ok true}', '{:ok true :step 1}');
			vi.spyOn(core, 'workflowDetail').mockResolvedValue({
				...detail('wf_empty_v1_lazy', 1, 2),
				name: 'Ops Audit Workflow',
				lispSource: v2Draft
			});
			vi.spyOn(core, 'workflowSource').mockImplementation((_id, opts) =>
				Promise.resolve(
					opts?.version === 1
						? storedSource('wf_empty_v1_lazy', '', 1, {
								latestVersion: 2,
								currentVersion: 1,
								isLatest: false
							})
						: storedSource('wf_empty_v1_lazy', v2Draft, 2, {
								currentVersion: 1,
								isCurrent: false
							})
				)
			);
			const saveSpy = vi
				.spyOn(core, 'saveWorkflowSource')
				.mockResolvedValue(saveResult(2, { createdVersion: false, checksum: 'sum-2c' }));

			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_empty_v1_lazy');
			// Simulate clicking Discard draft before background loadLiveSource resolves.
			store.liveSource = null;

			expect(await store.discardDraft()).toBe(true);
			expect(saveSpy).toHaveBeenCalledTimes(1);
			expect(saveSpy.mock.calls[0][1].source).toBe(expectedStarter);
			expect(store.lispSource).toBe(expectedStarter);
			expect(store.hasSyntaxError).toBe(false);
			expect(store.dirty).toBe(false);
		});

		it('discardDraft() restores previous draft state when saving the revert fails', async () => {
			serveVersions('wf_discard_fail', 4, 5, DRAFT);
			vi.spyOn(core, 'saveWorkflowSource').mockRejectedValue(
				new ApiRequestError(500, 'server_error', 'Could not write source')
			);
			const store = new LispStudioState();
			store.autosaveEnabled = false;
			await store.load('wf_discard_fail');
			await vi.waitFor(() => expect(store.liveSource).toBe(LIVE));
			const edited = DRAFT.replace('(wf/delay 10', '(wf/delay 30');
			await store.setSource(edited);
			expect(store.canUndo).toBe(true);

			expect(await store.discardDraft()).toBe(false);
			expect(store.lispSource).toBe(edited);
			expect(store.dirty).toBe(true);
			expect(store.canUndo).toBe(true);
			expect(store.hasSyntaxError).toBe(false);
			expect(store.lastError).toBe('Could not write source');
			expect(store.discarding).toBe(false);
		});
	});

	describe('server validation errors (SYN-976)', () => {
		const CONNECTION_BODY = {
			validationErrors: [
				{
					code: 'E042',
					message: "Agent 'ai-tools' requires a connection (:connection)",
					fieldName: 'connection_id',
					stepId: 'log-total',
					line: 12,
					col: 5
				}
			]
		};

		function validationRefusal(): ApiRequestError {
			return new ApiRequestError(
				400,
				'workflow_validation_error',
				'Connection validation failed',
				CONNECTION_BODY
			);
		}

		/** The source a save made a new version of (the real fetch would 404 in a test). */
		function serveSource(workflowId: string): void {
			vi.spyOn(core, 'workflowSource').mockResolvedValue(storedSource(workflowId, SMOKE_SOURCE, 3));
		}

		it('keeps a 400 body as structured diagnostics without touching the save gate', async () => {
			serveSource('wf_server_1');
			const store = new LispStudioState();
			await store.initFromSource(SMOKE_SOURCE, undefined, {
				workflowId: 'wf_server_1',
				workflowName: 'Server errors',
				version: 2,
				sourceBase: { version: 2, checksum: 'sum-2' }
			});
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty: "'));

			vi.spyOn(core, 'saveWorkflowSource').mockRejectedValueOnce(validationRefusal());
			expect(await store.save()).toBeNull();

			expect(store.lastError).toBe('Connection validation failed');
			expect(store.serverDiagnostics).toHaveLength(1);
			const diag = store.serverDiagnostics[0];
			expect(diag.code).toBe('E042');
			expect(diag.nodeId).toBe('log-total');
			expect(diag.fieldName).toBe('connection_id');
			// The step's own span, so its byte offsets are real and the editor can underline it.
			expect(diag.span).toEqual(store.flowGraph?.nodes.find((n) => n.id === 'log-total')?.span);
			expect(store.hasServerErrors).toBe(true);
			expect(store.allDiagnostics).toEqual([...store.diagnostics, ...store.serverDiagnostics]);
			// A connection error is fixed outside the source: it must not switch off saving.
			expect(store.hasErrorDiagnostics).toBe(false);
		});

		it('drops a stale 400 as soon as the next save is attempted and when the source changes', async () => {
			serveSource('wf_server_2');
			const store = new LispStudioState();
			await store.initFromSource(SMOKE_SOURCE, undefined, {
				workflowId: 'wf_server_2',
				workflowName: 'Server errors',
				version: 2,
				sourceBase: { version: 2, checksum: 'sum-2' }
			});
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty: "'));

			const saveSpy = vi
				.spyOn(core, 'saveWorkflowSource')
				.mockRejectedValueOnce(validationRefusal());
			expect(await store.save()).toBeNull();
			expect(store.hasServerErrors).toBe(true);

			// Retried after the app was connected elsewhere: the same source saves.
			saveSpy.mockResolvedValueOnce(saveResult(3));
			expect(await store.save()).not.toBeNull();
			expect(store.serverDiagnostics).toEqual([]);
			expect(store.hasServerErrors).toBe(false);

			// And an edit clears one that was left behind.
			saveSpy.mockRejectedValueOnce(validationRefusal());
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty again: "'));
			expect(await store.save()).toBeNull();
			expect(store.hasServerErrors).toBe(true);
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Fixed: "'));
			expect(store.serverDiagnostics).toEqual([]);
		});

		it('ignores a refusal for a source that changed while the save was in flight', async () => {
			serveSource('wf_server_3');
			const store = new LispStudioState();
			await store.initFromSource(SMOKE_SOURCE, undefined, {
				workflowId: 'wf_server_3',
				workflowName: 'Server errors',
				version: 2,
				sourceBase: { version: 2, checksum: 'sum-2' }
			});
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Dirty: "'));

			let rejectSave!: (err: unknown) => void;
			const gate = new Promise<never>((_, reject) => {
				rejectSave = reject;
			});
			vi.spyOn(core, 'saveWorkflowSource').mockImplementationOnce(() => gate);

			const saving = store.save();
			// The person keeps editing while the request is out: the refusal is about old text.
			await store.setSource(SMOKE_SOURCE.replace('"Total: "', '"Edited during save: "'));
			rejectSave(validationRefusal());
			expect(await saving).toBeNull();

			expect(store.serverDiagnostics).toEqual([]);
			expect(store.hasServerErrors).toBe(false);
			expect(store.lastError).toBe('Connection validation failed');
		});
	});

	it('preserves selectedNodeId when a step :id is renamed via updateStepConfig or updateAgentStep (P1-11)', async () => {
		const agentAndLogSource = `(ns studio.rename
  (:require [runtara.core :as wf]
            [http :as http]))

(def config {:name "Rename Test"})

(defn run [data]
  (let [req ^{:id "fetch-order"} (http/http-request {:url "https://example.com"})
        _ ^{:id "log-total"} (wf/log :info "done")]
    req))
`;
		const store = new LispStudioState();
		await store.initFromSource(agentAndLogSource);

		store.selectedNodeId = 'log-total';
		const stepOk = await store.applyEdit({
			op: 'updateStepConfig',
			nodeId: 'log-total',
			id: 'log-summary'
		});
		expect(stepOk).toBe(true);
		expect(store.selectedNodeId).toBe('log-summary');
		expect(store.selectedNode?.id).toBe('log-summary');

		store.selectedNodeId = 'fetch-order';
		const agentOk = await store.applyEdit({
			op: 'updateAgentStep',
			nodeId: 'fetch-order',
			id: 'load-order'
		});
		expect(agentOk).toBe(true);
		expect(store.selectedNodeId).toBe('load-order');
		expect(store.selectedNode?.id).toBe('load-order');
	});

	it('resolves transitive child workflows with cycle protection and forwards children to inspectLispHorizonPlan and diffLispWorkflows (R3-1)', async () => {
		const parentLive = `(ns workflow.parent
  (:require [runtara.core :as wf]
            [workflow.child-a :as child-a]))
(def config {:name "Parent"})
(defn run [data]
  (let [a ^{:id "call-a"} (child-a/run {:x 1})]
    a))`;
		const parentDraft = `(ns workflow.parent
  (:require [runtara.core :as wf]
            [workflow.child-a :as child-a]
            [workflow.child-missing :as missing]))
(def config {:name "Parent"})
(defn run [data]
  (let [a ^{:id "call-a"} (child-a/run {:x 1})
        b ^{:id "call-m"} (missing/run {})]
    [a b]))`;
		const childASource = `(ns workflow.child-a
  (:require [runtara.core :as wf]
            [workflow.child-b :as child-b]))
(def config {:name "Child A"})
(defn run [data]
  (child-b/run {:y (:x data)}))`;
		const childBSource = `(ns workflow.child-b
  (:require [runtara.core :as wf]
            [workflow.child-a :as child-a]))
(def config {:name "Child B"})
(defn run [data]
  {:ok true})`;

		const sourceSpy = vi.spyOn(core, 'workflowSource').mockImplementation((id, opts) => {
			if (id === 'child-a') {
				if (opts?.version === 2) {
					return Promise.resolve(storedSource('child-a', childASource, 2));
				}
				return Promise.resolve(
					storedSource('child-a', '(ns workflow.child-a) (defn run [d] d)', 3, {
						currentVersion: 2,
						isCurrent: false
					})
				);
			}
			if (id === 'child-b') {
				return Promise.resolve(storedSource('child-b', childBSource, 1));
			}
			return Promise.reject(sourceNotFound());
		});

		const horizonCalls: Array<Record<string, string> | null | undefined> = [];
		wasmOverrides.inspectLispHorizonPlan = (actual, src, children) => {
			horizonCalls.push(children);
			return actual.inspectLispHorizonPlan(src, children);
		};
		const diffCalls: Array<Record<string, string> | null | undefined> = [];
		wasmOverrides.diffLispWorkflows = (actual, v1, v2, children) => {
			diffCalls.push(children);
			return actual.diffLispWorkflows(v1, v2, children);
		};

		const store = new LispStudioState();
		await store.initFromSource(parentDraft, undefined, {
			workflowId: 'wf_parent',
			version: 2
		});
		store.liveSource = parentLive;

		const resolved = await store.resolveChildSources([parentLive, parentDraft]);
		expect(Object.keys(resolved).sort()).toEqual(['child-a', 'child-b']);
		expect(resolved['child-a']).toBe(childASource);
		expect(resolved['child-b']).toBe(childBSource);
		expect(resolved['workflow.child-a']).toBeUndefined();
		// Uses published version for child-a (v2) and caches across subsequent calls.
		expect(sourceSpy).toHaveBeenCalledWith('child-a', { version: 2 });

		const callsBeforeCached = sourceSpy.mock.calls.length;
		await store.refreshHorizonPlan(true);
		expect(horizonCalls).toHaveLength(1);
		expect(horizonCalls[0]).toEqual({ 'child-a': childASource, 'child-b': childBSource });

		await store.computeUpgradeDiff(true);
		expect(diffCalls).toHaveLength(1);
		expect(diffCalls[0]).toEqual({ 'child-a': childASource, 'child-b': childBSource });
		// child-a and child-b were served from session cache (only missing child retried).
		expect(
			sourceSpy.mock.calls
				.slice(callsBeforeCached)
				.filter(([id]) => id === 'child-a' || id === 'child-b')
		).toHaveLength(0);
	});

	it('hydrates and saves memoryMb, enforces memoryFloorBytes, and polls compilationProgress on forceRecompile (R3-4)', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue({
			id: 'wf_mem',
			name: 'Memory Flow',
			description: '',
			created: '2026-12-01T00:00:00Z',
			updated: '2026-12-01T00:00:00Z',
			currentVersionNumber: 1,
			lastVersionNumber: 1,
			lispSource: SMOKE_SOURCE,
			layoutSidecar: null,
			memoryMb: 512
		});
		vi.spyOn(core, 'workflowSource').mockResolvedValue(
			storedSource('wf_mem', SMOKE_SOURCE, 1, { memoryMb: 512 })
		);
		vi.spyOn(core, 'workflowVersions').mockResolvedValue({
			data: [
				{
					versionId: 'v1',
					workflowId: 'wf_mem',
					versionNumber: 1,
					isActive: true,
					compiled: true,
					compilationStatus: 'success',
					memoryFloorBytes: 64 * 1024 * 1024,
					createdAt: '2026-12-01T00:00:00Z',
					updatedAt: '2026-12-01T00:00:00Z'
				}
			],
			cursor: '1'
		});
		const saveSpy = vi
			.spyOn(core, 'saveWorkflowSource')
			.mockResolvedValue(saveResult(1, { createdVersion: false }));

		const store = new LispStudioState();
		store.autosaveEnabled = false;
		await store.load('wf_mem');
		expect(store.memoryMb).toBe(512);
		await vi.waitFor(() => expect(store.memoryFloorBytes).toBe(64 * 1024 * 1024));

		// Rejects out-of-range and below-floor memory values
		expect(store.setMemoryMb(0)).toBe(false);
		expect(store.setMemoryMb(70_000)).toBe(false);
		expect(store.setMemoryMb(32)).toBe(false);
		expect(store.memoryMb).toBe(512);

		// Accepts valid update, marks dirty, and saves in-place with memoryMb
		expect(store.setMemoryMb(1024)).toBe(true);
		expect(store.memoryMb).toBe(1024);
		expect(store.dirty).toBe(true);
		await store.save();
		expect(saveSpy).toHaveBeenCalledWith('wf_mem', expect.objectContaining({ memoryMb: 1024 }));

		// Subsequent source-only save omits unchanged memoryMb for rolling-upgrade compatibility
		await store.setSource(`${SMOKE_SOURCE}\n;; comment`);
		await store.save();
		expect(saveSpy.mock.calls.at(-1)?.[1]).not.toHaveProperty('memoryMb');

		// Force rebuild polls compilationProgress and passes forceRecompile: true
		vi.useFakeTimers();
		try {
			const compileGate = createDeferred<Awaited<ReturnType<typeof core.compileWorkflow>>>();
			const compileSpy = vi
				.spyOn(core, 'compileWorkflow')
				.mockImplementation(() => compileGate.promise);
			const progressSpy = vi.spyOn(core, 'compilationProgress').mockResolvedValue({
				status: 'in_progress',
				stage: 'linking',
				stageIndex: 3,
				totalStages: 5,
				message: 'Linking workflow components'
			});

			const compilingPromise = store.compile({ forceRecompile: true });
			await vi.advanceTimersByTimeAsync(1100);
			expect(progressSpy).toHaveBeenCalledWith('wf_mem', 1);
			expect(store.compilationProgress?.stage).toBe('linking');
			expect(store.compilationProgress?.stageIndex).toBe(3);

			compileGate.resolve({
				success: true,
				workflowId: 'wf_mem',
				version: '1',
				recompiled: true
			});
			const res = await compilingPromise;
			expect(res?.success).toBe(true);
			expect(compileSpy).toHaveBeenCalledWith('wf_mem', 1, { forceRecompile: true });
		} finally {
			vi.useRealTimers();
		}
	});
});
