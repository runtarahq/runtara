import { getContext, setContext } from 'svelte';
import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { ApiRequestError, core, sourceConflictOf } from '#lib/api/client.js';
import type {
	CompilationProgressResponse,
	CompileWorkflowResult,
	ExecuteWorkflowPayload,
	PublishedWorkflowAgent,
	RunPermissions,
	SaveSourceResult,
	SourceBase,
	SourceConflict,
	WorkflowSource
} from '#lib/api/types.js';
import type {
	DiagnosticView,
	FlowGraphView,
	FlowNode,
	FlowProjectionOptions,
	HorizonPlan,
	LayoutSidecar,
	ScopeInfo,
	UiEdit,
	UpgradeReport,
	Viewport
} from './types';
import { diffDraft, type DraftChange } from './draft-diff';
import { serverDiagnosticsOf } from './server-errors';
import { loadCapabilities, missingCapabilities, workflowCapabilities } from './catalog';
import {
	analyzeLispHorizon,
	applyLispUiEdit,
	diffLispWorkflows,
	ensureWasmLoaded,
	extractLispWorkflowMetadata,
	formatLispWorkflow,
	inspectLispHorizonPlan,
	isWasmLoaded,
	normalizeLayoutSidecar,
	projectLispFlowGraphSync,
	pruneLispLayoutSidecar,
	scopeAtLispNode,
	validateLispWorkflow
} from './wasm';

export type StudioViewMode = 'flow' | 'split' | 'code';

export interface UndoSnapshot {
	lispSource: string;
	layoutSidecar: LayoutSidecar;
	selectedNodeId: string | null;
}

export const STUDIO_CONTEXT_KEY = Symbol('runtara-lisp-studio-store');

const MAX_UNDO_DEPTH = 100;

export const DEFAULT_MEMORY_MB = 256;
export const MAX_MEMORY_MB = 65_536;

function normalizeMemoryMb(raw: number | null | undefined): number {
	if (typeof raw === 'number' && Number.isInteger(raw) && raw >= 1 && raw <= MAX_MEMORY_MB) {
		return raw;
	}
	return DEFAULT_MEMORY_MB;
}

/** How long after the last edit the draft is saved (spec 15: every change goes to a draft). */
export const AUTOSAVE_DELAY_MS = 1000;

/** Live and draft are projected the same way for the change count, whatever the view shows. */
const DIFF_OPTIONS: FlowProjectionOptions = { includePureBindings: true, includeHelpers: true };

function projectForDiff(source: string): FlowGraphView | null {
	if (!isWasmLoaded()) return null;
	try {
		const res = projectLispFlowGraphSync(source, null, DIFF_OPTIONS);
		return res.success ? res.flowGraph : null;
	} catch {
		return null;
	}
}

export function defaultLispTemplate(name = 'Untitled Workflow'): string {
	const safeName = JSON.stringify(name.trim() || 'Untitled Workflow');
	return `(ns workflow.main
  (:require [runtara.core :as wf]))

(def config
  {:name ${safeName}})

(defn run [data]
  {:ok true})
`;
}

/** Empty stored source (an uninitialized v1) falls back to the starter template. */
function resolveWorkflowSource(source: string | null | undefined, workflowName: string): string {
	return typeof source === 'string' && source.trim().length > 0
		? source
		: defaultLispTemplate(workflowName);
}

/** The capabilities `source` uses, read from its graph (empty when it does not parse). */
function capabilitiesOf(source: string) {
	try {
		const res = projectLispFlowGraphSync(source, null, {
			includePureBindings: false,
			includeHelpers: true
		});
		return res.success ? workflowCapabilities(res.flowGraph) : [];
	} catch {
		return [];
	}
}

function errorMessage(err: unknown): string {
	if (err instanceof Error && err.message) return err.message;
	return String(err);
}

export class LispStudioState {
	workflowId = $state<string>('');
	workflowName = $state<string>('');
	spaceId = $state<string | null>(null);
	/** The version being edited: the latest. Compile and test runs use it by number. */
	version = $state<number>(1);
	/** The live (current) version new runs get, when known; below `version` while drafting. */
	publishedVersion = $state<number | null>(null);
	/** Published reusable agent metadata, if this workflow is published as an agent. */
	publishedAgent = $state.raw<PublishedWorkflowAgent | null>(null);
	lispSource = $state<string>('');
	/** The stored version and checksum the source was read at; sent as `base` on save. */
	sourceBase = $state.raw<SourceBase | null>(null);
	/** Memory allocation in MiB for compiled workflow runs (1..65536, default 256). */
	memoryMb = $state<number>(DEFAULT_MEMORY_MB);
	/** Last persisted memory allocation; omitted from PUT /source when unchanged. */
	private savedMemoryMb = DEFAULT_MEMORY_MB;
	/** Compiled linear memory floor in bytes when known from version metadata. */
	memoryFloorBytes = $state<number | null>(null);
	/** Live compilation progress polled during compile(). */
	compilationProgress = $state.raw<CompilationProgressResponse | null>(null);
	/** A save collided with a newer stored version: resolve with takeTheirs() or overwrite(). */
	conflict = $state.raw<SourceConflict | null>(null);
	layoutSidecar = $state.raw<LayoutSidecar>({ schemaVersion: 1, nodes: {} });
	flowGraph = $state.raw<FlowGraphView | null>(null);
	lastValidFlowGraph = $state.raw<FlowGraphView | null>(null);
	diagnostics = $state.raw<DiagnosticView[]>([]);
	hasSyntaxError = $state<boolean>(false);
	selectedNodeId = $state<string | null>(null);
	hoveredNodeId = $state<string | null>(null);
	viewMode = $state<StudioViewMode>('flow');
	showBindings = $state<boolean>(true);
	/** Note cards beside their nodes on the canvas (a view preference, not saved). */
	showNotes = $state<boolean>(true);
	/** Optional canvas pill overlay showing live snapshot slot counts and wave overlap. */
	showSnapshotWeights = $state<boolean>(false);
	/** Typed lexical scope at the currently selected node (cached per sourceSeq + nodeId). */
	selectedScope = $state.raw<ScopeInfo | null>(null);
	/** Exact post-sm Event-Horizon & snapshot plan (computed lazily when requested). */
	horizonPlan = $state.raw<HorizonPlan | null>(null);
	/** Horizon advisories (from `horizonPlan.diagnostics` or AST-level fallback). */
	horizonDiagnostics = $state.raw<DiagnosticView[]>([]);
	horizonLoading = $state<boolean>(false);
	horizonError = $state<string | null>(null);
	/** Static upgrade compatibility diff between `liveSource` and `lispSource`. */
	upgradeReport = $state.raw<UpgradeReport | null>(null);
	upgradeDiffLoading = $state<boolean>(false);
	upgradeDiffError = $state<string | null>(null);
	undoStack = $state.raw<UndoSnapshot[]>([]);
	redoStack = $state.raw<UndoSnapshot[]>([]);
	dirty = $state<boolean>(false);
	/** View-only layout changed (a folded group): kept by the next save, or an explicit one. */
	layoutPending = $state<boolean>(false);
	saving = $state<boolean>(false);
	compiling = $state<boolean>(false);
	running = $state<boolean>(false);
	lastError = $state<string | null>(null);
	activeRunId = $state<string | null>(null);
	/** Publish in progress: save, compile, then make the draft live. */
	publishing = $state<boolean>(false);
	/** Discard in progress: restoring the live version over the draft. */
	discarding = $state<boolean>(false);
	/** The last save went through and nothing changed since ("Saved" in the header). */
	justSaved = $state<boolean>(false);
	/** The live version's source and sidecar (cached per load); what Discard draft returns to. */
	liveSource = $state<string | null>(null);
	liveSidecar = $state.raw<LayoutSidecar | null>(null);
	/** Save the draft by itself after edits; off for read-only views. */
	autosaveEnabled = $state<boolean>(true);
	/** Delay before an autosave; tests shorten it. */
	autosaveDelayMs = AUTOSAVE_DELAY_MS;

	private liveGraph = $derived<FlowGraphView | null>(
		this.liveSource === null ? null : projectForDiff(this.liveSource)
	);
	/** Changes against the live version; null while unknown (no live source, or it does not parse). */
	draftChanges = $derived.by<DraftChange[] | null>(() => {
		const liveGraph = this.liveGraph;
		const live = this.liveSource;
		if (!liveGraph || live === null) return null;
		if (live === this.lispSource) return [];
		const draftGraph = projectForDiff(this.lispSource);
		if (!draftGraph) return null;
		return diffDraft(
			{ graph: liveGraph, source: live },
			{ graph: draftGraph, source: this.lispSource }
		);
	});
	changeCount = $derived<number | null>(this.draftChanges?.length ?? null);

	canUndo = $derived(this.undoStack.length > 0);
	canRedo = $derived(this.redoStack.length > 0);
	selectedNode = $derived<FlowNode | null>(
		this.flowGraph?.nodes.find((n) => n.id === this.selectedNodeId) ?? null
	);
	downstreamConsumers = $derived<string[]>(
		this.selectedNodeId ? this.getDownstreamConsumers(this.selectedNodeId) : []
	);
	hasErrorDiagnostics = $derived<boolean>(
		this.hasSyntaxError || this.diagnostics.some((d) => d.severity === 'error')
	);
	/**
	 * What the server refused the source for (a missing connection, say), as diagnostics: it
	 * knows the tenant's connections, the validator here does not (SYN-976). Kept apart from
	 * `hasErrorDiagnostics` on purpose — that one stops saving, and a connection is fixed
	 * outside the source, so the next save must still be tried.
	 */
	serverDiagnostics = $state.raw<DiagnosticView[]>([]);
	hasServerErrors = $derived(this.serverDiagnostics.length > 0);
	/** Everything wrong with the draft: what the browser found and what the server did. */
	allDiagnostics = $derived<DiagnosticView[]>([...this.diagnostics, ...this.serverDiagnostics]);

	private validateSeq = 0;
	sourceSeq = $state(0);
	private loadSeq = 0;
	private fetchSeq = 0;
	private hasViewportBaseline = false;
	private scopeCache: Record<string, ScopeInfo> = {};
	private scopeCacheKeys: string[] = [];
	private scopeSeq = 0;
	private horizonSeq = 0;
	private lastHorizonKey = '';
	private upgradeDiffSeq = 0;
	private lastUpgradeKey = '';
	private liveMemoryMb = DEFAULT_MEMORY_MB;
	private childSourceCache = new SvelteMap<string, string>();
	private childVersionCache = new SvelteMap<string, number>();

	private collectLiveNodeIds(flowGraph: FlowGraphView): Record<string, true> {
		const liveNodeIds: Record<string, true> = {};
		for (const node of flowGraph.nodes) {
			liveNodeIds[node.id] = true;
		}
		for (const edge of flowGraph.edges) {
			for (const cb of edge.collapsedBindings ?? []) {
				liveNodeIds[cb.nodeId] = true;
			}
		}
		return liveNodeIds;
	}

	private projectionOptions(): FlowProjectionOptions {
		return {
			includePureBindings: this.showBindings,
			includeHelpers: true
		};
	}

	private pushUndoSnapshot(): void {
		const snapshot: UndoSnapshot = {
			lispSource: this.lispSource,
			layoutSidecar: normalizeLayoutSidecar(this.layoutSidecar),
			selectedNodeId: this.selectedNodeId
		};
		const next = [...this.undoStack, snapshot];
		this.undoStack = next.length > MAX_UNDO_DEPTH ? next.slice(next.length - MAX_UNDO_DEPTH) : next;
		this.redoStack = [];
	}

	private syncFlowGraphSidecar(flowGraph: FlowGraphView, sidecar: LayoutSidecar): FlowGraphView {
		const synced: FlowGraphView = {
			...flowGraph,
			nodes: flowGraph.nodes.map((node) => {
				const entry = sidecar.nodes[node.id];
				if (entry?.collapsed !== undefined && entry.collapsed !== node.collapsed) {
					return { ...node, collapsed: entry.collapsed };
				}
				if (entry?.collapsed === undefined && node.collapsed === true) {
					return { ...node, collapsed: false };
				}
				return node;
			})
		};
		if (sidecar.viewport) {
			synced.viewport = { ...sidecar.viewport };
		} else {
			delete synced.viewport;
		}
		return synced;
	}

	private applyMonotonicVersion(rawVersion: string | number | undefined): void {
		const parsedVer = Number(rawVersion);
		if (Number.isFinite(parsedVer) && parsedVer > this.version) {
			this.version = parsedVer;
		}
	}

	private async reproject(source: string, sidecar: LayoutSidecar): Promise<boolean> {
		const seq = ++this.validateSeq;
		// A new projection is a new look at the source: what the server last refused it for
		// is stale now (it may also have been fixed outside the source, by connecting an app).
		this.serverDiagnostics = [];
		const res = await validateLispWorkflow(source, sidecar, this.projectionOptions());
		if (seq !== this.validateSeq || source !== this.lispSource) return false;

		this.diagnostics = res.diagnostics;
		this.scopeCache = {};
		this.scopeCacheKeys = [];
		this.lastHorizonKey = '';
		this.lastUpgradeKey = '';
		this.upgradeReport = null;
		this.upgradeDiffError = null;
		if (res.success && res.flowGraph) {
			this.loadMissingCapabilities(res.flowGraph, source);
			const syncedFlowGraph =
				this.layoutSidecar === sidecar
					? res.flowGraph
					: this.syncFlowGraphSidecar(res.flowGraph, this.layoutSidecar);
			this.flowGraph = syncedFlowGraph;
			this.lastValidFlowGraph = syncedFlowGraph;
			this.hasSyntaxError = false;
			if (syncedFlowGraph.workflowName) {
				this.workflowName = syncedFlowGraph.workflowName;
			}
			void this.refreshSelectedScope(this.selectedNodeId);
			return true;
		}

		this.hasSyntaxError = true;
		this.flowGraph = this.lastValidFlowGraph;
		if (!res.success) {
			this.lastError = res.error;
		}
		return false;
	}

	/**
	 * A step added or changed to use a capability the validator has not loaded: load its schema,
	 * then validate again with it.
	 */
	private loadMissingCapabilities(graph: FlowGraphView, source: string): void {
		const missing = missingCapabilities(workflowCapabilities(graph));
		if (missing.length === 0) return;
		void loadCapabilities(missing)
			.then((added) => {
				if (added && source === this.lispSource) {
					void this.reproject(this.lispSource, this.layoutSidecar);
				}
			})
			.catch(() => undefined);
	}

	/**
	 * Load a workflow. `live`: show the version new runs get, not a newer draft (someone who
	 * cannot edit sees, and test-runs, what is live).
	 */
	async load(workflowId: string, opts: { live?: boolean } = {}): Promise<void> {
		const myFetchSeq = ++this.fetchSeq;
		let wf: Awaited<ReturnType<typeof core.workflowDetail>>;
		let stored: WorkflowSource | null;
		try {
			await ensureWasmLoaded();
			if (myFetchSeq !== this.fetchSeq) return;
			[wf, stored] = await Promise.all([
				core.workflowDetail(workflowId),
				readStoredSource(workflowId)
			]);
			if (myFetchSeq !== this.fetchSeq) return;
			const liveNumber = stored?.currentVersion ?? null;
			if (opts.live && stored && liveNumber !== null && liveNumber < stored.version) {
				stored = await core.workflowSource(workflowId, {
					version: liveNumber,
					includeSidecar: true
				});
				if (myFetchSeq !== this.fetchSeq) return;
			}
		} catch (err) {
			if (myFetchSeq === this.fetchSeq) {
				this.lastError = errorMessage(err);
			}
			throw err;
		}
		// The Studio edits the latest version (a draft once something newer than the live
		// version exists); compile and test runs target it by number, never "current".
		const parsedVer = Number(
			stored?.version ?? wf.lastVersionNumber ?? wf.currentVersionNumber ?? wf.version ?? 1
		);
		const source = resolveWorkflowSource(stored?.source || wf.lispSource, wf.name);
		const sidecar = normalizeLayoutSidecar(stored?.layoutSidecarJson ?? wf.layoutSidecar);
		// The schemas of the capabilities this workflow uses, in one request, before it is
		// validated; nothing else of the agent catalog is loaded to open it.
		await loadCapabilities(capabilitiesOf(source)).catch(() => false);
		if (myFetchSeq !== this.fetchSeq) return;

		const initialMemoryMb = normalizeMemoryMb(stored?.memoryMb ?? wf.memoryMb);
		this.loadSeq += 1;
		this.sourceSeq += 1;
		this.validateSeq += 1;
		this.workflowId = wf.id;
		this.workflowName = wf.name;
		this.spaceId = wf.spaceId ?? null;
		this.version = Number.isFinite(parsedVer) && parsedVer > 0 ? parsedVer : 1;
		this.publishedVersion = stored?.currentVersion ?? wf.currentVersionNumber ?? null;
		this.publishedAgent = wf.publishedAgent ?? null;
		this.lispSource = source;
		this.memoryMb = initialMemoryMb;
		this.savedMemoryMb = initialMemoryMb;
		this.memoryFloorBytes = null;
		this.sourceBase = stored ? { version: stored.version, checksum: stored.checksum } : null;
		this.conflict = null;
		this.layoutSidecar = sidecar;
		this.flowGraph = null;
		this.lastValidFlowGraph = null;
		this.diagnostics = [];
		this.hasSyntaxError = false;
		this.selectedNodeId = null;
		this.hoveredNodeId = null;
		this.undoStack = [];
		this.redoStack = [];
		this.dirty = false;
		this.layoutPending = false;
		this.saving = false;
		this.compiling = false;
		this.running = false;
		this.lastError = null;
		this.activeRunId = null;
		this.hasViewportBaseline = Boolean(sidecar.viewport);
		this.resetDraftState();
		this.liveMemoryMb = initialMemoryMb;
		if (stored && this.publishedVersion !== null && this.publishedVersion < this.version) {
			void this.loadLiveSource(wf.id, this.publishedVersion, this.loadSeq);
		} else {
			this.liveSource = source;
			this.liveSidecar = sidecar;
		}
		void core
			.workflowVersions(wf.id)
			.then((res) => {
				if (myFetchSeq !== this.fetchSeq || this.workflowId !== wf.id) return;
				const match = res.data.find((v) => v.versionNumber === this.version);
				this.memoryFloorBytes = match?.memoryFloorBytes ?? null;
			})
			.catch(() => undefined);

		await this.reproject(source, sidecar);
	}

	private resetDraftState(): void {
		this.cancelAutosave();
		this.publishing = false;
		this.discarding = false;
		this.justSaved = false;
		this.liveSource = null;
		this.liveSidecar = null;
		this.liveMemoryMb = DEFAULT_MEMORY_MB;
		this.compilationProgress = null;
		this.childSourceCache.clear();
		this.childVersionCache.clear();
	}

	/** The live version's source, for the change count and Discard draft. */
	private async loadLiveSource(workflowId: string, version: number, expectedLoadSeq: number) {
		const live = await core
			.workflowSource(workflowId, { version, includeSidecar: true })
			.catch(() => null);
		if (!live || expectedLoadSeq !== this.loadSeq || workflowId !== this.workflowId) return;
		this.liveSource = resolveWorkflowSource(live.source, this.workflowName);
		this.liveSidecar = normalizeLayoutSidecar(live.layoutSidecarJson);
		this.liveMemoryMb = normalizeMemoryMb(live.memoryMb);
	}

	async initFromSource(
		source: string,
		sidecar?: LayoutSidecar | null,
		meta?: {
			workflowId?: string;
			workflowName?: string;
			spaceId?: string | null;
			version?: number;
			sourceBase?: SourceBase | null;
			memoryMb?: number;
			memoryFloorBytes?: number | null;
		}
	): Promise<void> {
		const myFetchSeq = ++this.fetchSeq;
		try {
			await ensureWasmLoaded();
			if (myFetchSeq !== this.fetchSeq) return;
		} catch (err) {
			if (myFetchSeq === this.fetchSeq) {
				this.lastError = errorMessage(err);
			}
			throw err;
		}
		const normalizedSidecar = normalizeLayoutSidecar(sidecar);
		const initialMemoryMb = normalizeMemoryMb(meta?.memoryMb);
		this.loadSeq += 1;
		this.sourceSeq += 1;
		this.validateSeq += 1;
		this.workflowId = meta?.workflowId ?? '';
		this.workflowName = meta?.workflowName ?? '';
		this.spaceId = meta?.spaceId ?? null;
		this.version = meta?.version ?? 1;
		this.publishedVersion = null;
		this.publishedAgent = null;
		this.lispSource = source;
		this.memoryMb = initialMemoryMb;
		this.savedMemoryMb = initialMemoryMb;
		this.memoryFloorBytes = meta?.memoryFloorBytes ?? null;
		this.sourceBase = meta?.sourceBase ?? null;
		this.conflict = null;
		this.layoutSidecar = normalizedSidecar;
		this.flowGraph = null;
		this.lastValidFlowGraph = null;
		this.diagnostics = [];
		this.hasSyntaxError = false;
		this.selectedNodeId = null;
		this.hoveredNodeId = null;
		this.undoStack = [];
		this.redoStack = [];
		this.dirty = false;
		this.layoutPending = false;
		this.saving = false;
		this.compiling = false;
		this.running = false;
		this.lastError = null;
		this.activeRunId = null;
		this.hasViewportBaseline = Boolean(normalizedSidecar.viewport);
		this.resetDraftState();
		this.liveSource = source;
		this.liveSidecar = normalizedSidecar;
		this.liveMemoryMb = initialMemoryMb;

		await this.reproject(source, normalizedSidecar);
	}

	setMemoryMb(mb: number): boolean {
		if (!Number.isInteger(mb) || mb < 1 || mb > MAX_MEMORY_MB) return false;
		if (this.memoryFloorBytes !== null && mb * 1024 * 1024 < this.memoryFloorBytes) return false;
		if (mb === this.memoryMb) return true;
		this.memoryMb = mb;
		this.markEdited();
		this.lastError = null;
		return true;
	}

	async setSource(src: string, opts?: { recordUndo?: boolean }): Promise<void> {
		if (src === this.lispSource) return;
		this.sourceSeq += 1;
		if (opts?.recordUndo !== false) {
			this.pushUndoSnapshot();
		}
		this.lispSource = src;
		this.markEdited();
		this.lastError = null;
		await this.reproject(src, this.layoutSidecar);
	}

	async applyEdit(edit: UiEdit): Promise<boolean> {
		const baseSource = this.lispSource;
		const baseSidecar = this.layoutSidecar;
		const baseShowBindings = this.showBindings;
		const editSeq = ++this.sourceSeq;
		let res: Awaited<ReturnType<typeof applyLispUiEdit>>;
		try {
			res = await applyLispUiEdit(baseSource, edit, baseSidecar, this.projectionOptions());
		} catch (err) {
			if (this.lispSource === baseSource && editSeq === this.sourceSeq) {
				this.lastError = errorMessage(err);
			}
			return false;
		}
		if (this.lispSource !== baseSource || editSeq !== this.sourceSeq) {
			return false;
		}
		if (!res.success) {
			this.diagnostics = res.diagnostics ?? (res.diagnostic ? [res.diagnostic] : this.diagnostics);
			this.lastError = res.error;
			return false;
		}

		let nextSidecar = this.layoutSidecar;
		if (this.layoutSidecar === baseSidecar && res.sidecarJson) {
			nextSidecar = normalizeLayoutSidecar(JSON.parse(res.sidecarJson) as LayoutSidecar);
		} else {
			const MAX_PRUNE_ATTEMPTS = 8;
			let converged = false;
			let lastPruneInput: LayoutSidecar | null = null;
			let lastPrunedLayout: LayoutSidecar | null = null;
			const liveNodeIds = this.collectLiveNodeIds(res.flowGraph);
			try {
				for (let attempt = 0; attempt < MAX_PRUNE_ATTEMPTS; attempt++) {
					const sidecarToPrune = this.layoutSidecar;
					const pruned = await pruneLispLayoutSidecar(res.source, sidecarToPrune);
					if (this.lispSource !== baseSource || editSeq !== this.sourceSeq) {
						return false;
					}
					if (pruned.success) {
						lastPruneInput = sidecarToPrune;
						lastPrunedLayout = normalizeLayoutSidecar(pruned.layout);
					}
					if (this.layoutSidecar === sidecarToPrune) {
						nextSidecar = pruned.success
							? normalizeLayoutSidecar(pruned.layout)
							: normalizeLayoutSidecar(sidecarToPrune);
						converged = true;
						break;
					}
				}
				if (!converged) {
					const latest = normalizeLayoutSidecar(this.layoutSidecar);
					const removedKeys: Record<string, true> = {};
					if (lastPruneInput && lastPrunedLayout) {
						const prunedNodes = lastPrunedLayout.nodes;
						for (const k of Object.keys(lastPruneInput.nodes)) {
							if (!(k in prunedNodes)) {
								removedKeys[k] = true;
							}
						}
					}
					const mergedNodes: LayoutSidecar['nodes'] = {};
					for (const [k, v] of Object.entries(latest.nodes)) {
						if (!removedKeys[k] && liveNodeIds[k]) {
							mergedNodes[k] = v;
						}
					}
					nextSidecar = normalizeLayoutSidecar({ ...latest, nodes: mergedNodes });
				}
			} catch {
				if (this.lispSource !== baseSource || editSeq !== this.sourceSeq) {
					return false;
				}
				const latest = normalizeLayoutSidecar(this.layoutSidecar);
				const mergedNodes: LayoutSidecar['nodes'] = {};
				for (const [k, v] of Object.entries(latest.nodes)) {
					if (liveNodeIds[k]) {
						mergedNodes[k] = v;
					}
				}
				nextSidecar = normalizeLayoutSidecar({ ...latest, nodes: mergedNodes });
			}
		}

		const needsReproject =
			this.layoutSidecar !== baseSidecar || this.showBindings !== baseShowBindings;

		this.pushUndoSnapshot();
		this.validateSeq += 1;
		this.lispSource = res.source;
		this.layoutSidecar = nextSidecar;
		this.markEdited();
		this.lastError = null;
		if (needsReproject) {
			await this.reproject(res.source, nextSidecar);
		} else {
			this.flowGraph = res.flowGraph;
			this.lastValidFlowGraph = res.flowGraph;
			this.diagnostics = res.diagnostics;
			this.hasSyntaxError = false;
			if (res.flowGraph.workflowName) {
				this.workflowName = res.flowGraph.workflowName;
			}
		}
		if (
			this.selectedNodeId &&
			'nodeId' in edit &&
			edit.nodeId === this.selectedNodeId &&
			'id' in edit &&
			typeof edit.id === 'string'
		) {
			const nextId = edit.id.trim();
			const nodes = this.flowGraph?.nodes ?? [];
			if (nextId && nextId !== this.selectedNodeId && nodes.some((n) => n.id === nextId)) {
				this.selectedNodeId = nextId;
			}
		}
		return true;
	}

	async format(): Promise<boolean> {
		const baseSource = this.lispSource;
		const seq = this.sourceSeq;
		const res = await formatLispWorkflow(baseSource);
		if (seq !== this.sourceSeq || this.lispSource !== baseSource) {
			return false;
		}
		if (!res.success) {
			this.diagnostics = res.diagnostics;
			this.lastError = res.error;
			return false;
		}
		if (res.formatted !== baseSource) {
			await this.setSource(res.formatted, { recordUndo: true });
		}
		return true;
	}

	async validate(): Promise<boolean> {
		await this.reproject(this.lispSource, this.layoutSidecar);
		return !this.hasSyntaxError && this.diagnostics.every((d) => d.severity !== 'error');
	}

	async undo(): Promise<boolean> {
		if (this.undoStack.length === 0) return false;
		this.sourceSeq += 1;
		const prev = this.undoStack[this.undoStack.length - 1];
		const current: UndoSnapshot = {
			lispSource: this.lispSource,
			layoutSidecar: normalizeLayoutSidecar(this.layoutSidecar),
			selectedNodeId: this.selectedNodeId
		};
		this.undoStack = this.undoStack.slice(0, -1);
		this.redoStack = [...this.redoStack, current];
		this.lispSource = prev.lispSource;
		this.layoutSidecar = normalizeLayoutSidecar(prev.layoutSidecar);
		this.selectedNodeId = prev.selectedNodeId;
		this.markEdited();
		this.lastError = null;
		await this.reproject(this.lispSource, this.layoutSidecar);
		return true;
	}

	async redo(): Promise<boolean> {
		if (this.redoStack.length === 0) return false;
		this.sourceSeq += 1;
		const next = this.redoStack[this.redoStack.length - 1];
		const current: UndoSnapshot = {
			lispSource: this.lispSource,
			layoutSidecar: normalizeLayoutSidecar(this.layoutSidecar),
			selectedNodeId: this.selectedNodeId
		};
		this.redoStack = this.redoStack.slice(0, -1);
		this.undoStack = [...this.undoStack, current];
		this.lispSource = next.lispSource;
		this.layoutSidecar = normalizeLayoutSidecar(next.layoutSidecar);
		this.selectedNodeId = next.selectedNodeId;
		this.markEdited();
		this.lastError = null;
		await this.reproject(this.lispSource, this.layoutSidecar);
		return true;
	}

	async toggleShowBindings(enabled?: boolean): Promise<void> {
		this.showBindings = enabled ?? !this.showBindings;
		await this.reproject(this.lispSource, this.layoutSidecar);
	}

	toggleNotes(enabled?: boolean): void {
		this.showNotes = enabled ?? !this.showNotes;
	}

	setViewport(viewport: Viewport): void {
		if (
			!Number.isFinite(viewport.x) ||
			!Number.isFinite(viewport.y) ||
			!Number.isFinite(viewport.zoom)
		) {
			return;
		}
		const prev = this.layoutSidecar.viewport;
		const changed =
			!prev ||
			Math.abs(prev.x - viewport.x) > 0.5 ||
			Math.abs(prev.y - viewport.y) > 0.5 ||
			Math.abs(prev.zoom - viewport.zoom) > 0.005;
		if (!changed) return;

		this.layoutSidecar = normalizeLayoutSidecar({
			...this.layoutSidecar,
			viewport
		});
		// Where the person is looking is a view preference, not a change to the workflow: it
		// rides along with the next save and never starts a draft on its own.
		this.hasViewportBaseline = true;
	}

	async toggleContainerCollapsed(nodeId: string): Promise<void> {
		this.pushUndoSnapshot();
		const current = Boolean(this.layoutSidecar.nodes[nodeId]?.collapsed);
		const existingNode = this.layoutSidecar.nodes[nodeId] ?? {};
		const nextSidecar = normalizeLayoutSidecar({
			...this.layoutSidecar,
			nodes: {
				...this.layoutSidecar.nodes,
				[nodeId]: { ...existingNode, collapsed: !current }
			}
		});
		this.layoutSidecar = nextSidecar;
		// Folding a group away is how the person looks at it, like the viewport: it rides along
		// with the next save (or an explicit one) and never starts a draft on its own.
		this.layoutPending = true;
		await this.reproject(this.lispSource, nextSidecar);
	}

	getDownstreamConsumers(nodeId: string): string[] {
		const edges = this.flowGraph?.dataFlowEdges ?? [];
		if (edges.length === 0) return [];
		const result: string[] = [];
		const visited: Record<string, true> = {};
		const seen: Record<string, true> = { [nodeId]: true };
		const queue: string[] = [nodeId];

		while (queue.length > 0) {
			const cur = queue.shift()!;
			for (const edge of edges) {
				if (edge.fromNodeId !== cur) continue;
				if (!visited[edge.toNodeId] && edge.toNodeId !== nodeId) {
					visited[edge.toNodeId] = true;
					result.push(edge.toNodeId);
				}
				if (!seen[edge.toNodeId]) {
					seen[edge.toNodeId] = true;
					queue.push(edge.toNodeId);
				}
			}
		}

		return result;
	}

	private async prepareSidecarForSave(
		expectedLoadSeq: number,
		expectedWorkflowId: string
	): Promise<LayoutSidecar | null> {
		const MAX_PRUNE_ATTEMPTS = 8;
		let lastPruneSource: string | null = null;
		let lastPruneInput: LayoutSidecar | null = null;
		let lastPrunedLayout: LayoutSidecar | null = null;

		for (let attempt = 0; attempt < MAX_PRUNE_ATTEMPTS; attempt++) {
			const sourceSnapshot = this.lispSource;
			const sidecarSnapshot = this.layoutSidecar;
			const normalizedSnapshot = normalizeLayoutSidecar(sidecarSnapshot);
			try {
				const pruned = await pruneLispLayoutSidecar(sourceSnapshot, normalizedSnapshot);
				if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
					return null;
				}
				if (pruned.success) {
					lastPruneSource = sourceSnapshot;
					lastPruneInput = normalizedSnapshot;
					lastPrunedLayout = normalizeLayoutSidecar(pruned.layout);
				}
				if (this.lispSource === sourceSnapshot && this.layoutSidecar === sidecarSnapshot) {
					const nextSidecar = pruned.success
						? normalizeLayoutSidecar(pruned.layout)
						: normalizedSnapshot;
					if (pruned.success) {
						this.layoutSidecar = nextSidecar;
					}
					return nextSidecar;
				}
			} catch {
				if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
					return null;
				}
				if (this.lispSource === sourceSnapshot && this.layoutSidecar === sidecarSnapshot) {
					return normalizedSnapshot;
				}
			}
		}

		if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
			return null;
		}

		const latest = normalizeLayoutSidecar(this.layoutSidecar);
		if (lastPruneSource === this.lispSource && lastPruneInput && lastPrunedLayout) {
			const prunedNodes = lastPrunedLayout.nodes;
			const removedKeys: Record<string, true> = {};
			for (const k of Object.keys(lastPruneInput.nodes)) {
				if (!(k in prunedNodes)) {
					removedKeys[k] = true;
				}
			}
			const mergedNodes: LayoutSidecar['nodes'] = {};
			for (const [k, v] of Object.entries(latest.nodes)) {
				if (!removedKeys[k]) {
					mergedNodes[k] = v;
				}
			}
			const merged = normalizeLayoutSidecar({ ...latest, nodes: mergedNodes });
			this.layoutSidecar = merged;
			return merged;
		}

		const finalSource = this.lispSource;
		const finalSidecarSnapshot = this.layoutSidecar;
		const finalNormalized = latest;
		try {
			const [finalPruned, finalValidated] = await Promise.all([
				pruneLispLayoutSidecar(finalSource, finalNormalized).catch(() => null),
				validateLispWorkflow(finalSource, finalNormalized, this.projectionOptions()).catch(
					() => null
				)
			]);
			if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
				return null;
			}
			const currentSource = this.lispSource;
			let postAwaitLatest = normalizeLayoutSidecar(this.layoutSidecar);
			if (currentSource === finalSource && this.layoutSidecar === finalSidecarSnapshot) {
				if (finalPruned?.success) {
					const chosen = normalizeLayoutSidecar(finalPruned.layout);
					this.layoutSidecar = chosen;
					return chosen;
				}
				if (finalValidated?.success && finalValidated.flowGraph) {
					const liveNodeIds = this.collectLiveNodeIds(finalValidated.flowGraph);
					const filteredNodes: LayoutSidecar['nodes'] = {};
					for (const [k, v] of Object.entries(postAwaitLatest.nodes)) {
						if (liveNodeIds[k]) {
							filteredNodes[k] = v;
						}
					}
					const chosen = normalizeLayoutSidecar({ ...postAwaitLatest, nodes: filteredNodes });
					this.layoutSidecar = chosen;
					return chosen;
				}
				return postAwaitLatest;
			}

			let fg: FlowGraphView | null =
				currentSource === finalSource && finalValidated?.success && finalValidated.flowGraph
					? finalValidated.flowGraph
					: null;
			let lastRevalidatedFg: FlowGraphView | null = fg;
			for (let retry = 0; retry < MAX_PRUNE_ATTEMPTS && !fg; retry++) {
				const checkedSource = this.lispSource;
				const revalidated = await validateLispWorkflow(
					checkedSource,
					postAwaitLatest,
					this.projectionOptions()
				).catch(() => null);
				if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
					return null;
				}
				postAwaitLatest = normalizeLayoutSidecar(this.layoutSidecar);
				if (revalidated?.success && revalidated.flowGraph) {
					lastRevalidatedFg = revalidated.flowGraph;
					if (this.lispSource === checkedSource) {
						fg = revalidated.flowGraph;
					}
				}
			}
			const pruneGraph = fg ?? this.flowGraph ?? lastRevalidatedFg ?? this.lastValidFlowGraph;
			if (pruneGraph) {
				const liveNodeIds = this.collectLiveNodeIds(pruneGraph);
				const filteredNodes: LayoutSidecar['nodes'] = {};
				for (const [k, v] of Object.entries(postAwaitLatest.nodes)) {
					if (liveNodeIds[k]) {
						filteredNodes[k] = v;
					}
				}
				const filtered = normalizeLayoutSidecar({ ...postAwaitLatest, nodes: filteredNodes });
				this.layoutSidecar = filtered;
				return filtered;
			}
			return postAwaitLatest;
		} catch {
			if (expectedLoadSeq !== this.loadSeq || expectedWorkflowId !== this.workflowId) {
				return null;
			}
			return normalizeLayoutSidecar(this.layoutSidecar);
		}
	}

	/**
	 * PUT the source against `sourceBase`. On success the saved version becomes the new base;
	 * on 409 source_conflict, `conflict` holds what is stored now and nothing is overwritten.
	 */
	private async writeSource(
		targetWorkflowId: string,
		expectedLoadSeq: number,
		sidecarToSave: LayoutSidecar
	): Promise<SaveSourceResult | null> {
		if (!(await this.pinLiveVersion(targetWorkflowId, expectedLoadSeq))) return null;
		const sentSource = this.lispSource;
		const sentSidecar = this.layoutSidecar;
		const sentMemoryMb = this.memoryMb;
		const includeMemoryMb = sentMemoryMb !== this.savedMemoryMb;
		let res: SaveSourceResult;
		try {
			res = await core.saveWorkflowSource(targetWorkflowId, {
				source: sentSource,
				base: this.sourceBase,
				layoutSidecar: sidecarToSave,
				...(includeMemoryMb ? { memoryMb: sentMemoryMb } : {})
			});
		} catch (err) {
			const current = sourceConflictOf(err);
			if (current && expectedLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.conflict = current;
				// Who saved it is not known: it may be someone else, or this person in another tab.
				this.lastError = `Version ${current.version} was saved elsewhere since you opened it, by someone else or in another tab. Load that version, or overwrite it with yours.`;
				return null;
			}
			throw err;
		}
		if (expectedLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
			return null;
		}
		this.sourceBase = { version: res.version, checksum: res.checksum };
		this.savedMemoryMb = sentMemoryMb;
		this.conflict = null;
		this.applyMonotonicVersion(res.version);
		if (res.createdVersion) void this.refreshPublishedVersion(targetWorkflowId, expectedLoadSeq);
		if (
			this.lispSource === sentSource &&
			this.layoutSidecar === sentSidecar &&
			this.memoryMb === sentMemoryMb
		) {
			this.dirty = false;
			this.layoutPending = false;
			this.justSaved = true;
		}
		return res;
	}

	/**
	 * Before the first write with no draft yet, make the live version explicitly current, so the
	 * write makes a new version (the draft) instead of changing what new runs get. Older
	 * workflows have no current version set and the server follows the latest until it is.
	 */
	private async pinLiveVersion(workflowId: string, expectedLoadSeq: number): Promise<boolean> {
		const live = this.publishedVersion;
		if (live === null || live !== this.version || live < 1) return true;
		try {
			await core.setCurrentVersion(workflowId, live);
		} catch (err) {
			if (expectedLoadSeq === this.loadSeq && workflowId === this.workflowId) {
				this.lastError = `Could not keep version ${live} live while you edit, so nothing was saved: ${errorMessage(err)}`;
			}
			return false;
		}
		return expectedLoadSeq === this.loadSeq && workflowId === this.workflowId;
	}

	// ------------------------------------------------------------------ draft, autosave, publish

	private autosaveTimer: ReturnType<typeof setTimeout> | null = null;
	private inflightSave: Promise<SaveSourceResult | null> | null = null;

	/** An edit to the source or steps: mark dirty and save the draft a moment later. */
	private markEdited(): void {
		this.dirty = true;
		this.justSaved = false;
		this.scheduleAutosave();
	}

	/** (Re)start the autosave countdown. */
	scheduleAutosave(): void {
		this.cancelAutosave();
		if (!this.autosaveEnabled || !this.workflowId) return;
		this.autosaveTimer = setTimeout(() => {
			this.autosaveTimer = null;
			void this.autosave();
		}, this.autosaveDelayMs);
	}

	cancelAutosave(): void {
		if (this.autosaveTimer !== null) {
			clearTimeout(this.autosaveTimer);
			this.autosaveTimer = null;
		}
	}

	/** True while an autosave is waiting to fire. */
	get autosavePending(): boolean {
		return this.autosaveTimer !== null;
	}

	/** Errors keep the draft unsaved (the header says so); a conflict waits for the person. */
	private async autosave(): Promise<void> {
		if (!this.dirty || this.conflict || this.publishing) return;
		if (this.saving || this.compiling) {
			this.scheduleAutosave();
			return;
		}
		if (this.hasErrorDiagnostics) return;
		await this.save();
	}

	/** Save now (Cmd/Ctrl+S, or leaving the editor): same rules as autosave, without the wait. */
	async saveNow(): Promise<SaveSourceResult | null> {
		this.cancelAutosave();
		if (this.inflightSave) await this.inflightSave;
		// An explicit save also keeps view-only layout (a folded group), which autosave does not.
		if (!(this.dirty || this.layoutPending) || this.conflict || this.hasErrorDiagnostics)
			return null;
		return this.save();
	}

	/** Make the draft live: save what is unsaved, compile it, then set it current. */
	async publish(): Promise<boolean> {
		if (this.publishing || !this.workflowId) return false;
		if (this.hasErrorDiagnostics) {
			this.lastError = 'Fix the problems before publishing.';
			return false;
		}
		const loadSeq = this.loadSeq;
		const workflowId = this.workflowId;
		this.publishing = true;
		this.cancelAutosave();
		try {
			if (this.inflightSave) await this.inflightSave;
			if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
			if (this.dirty) {
				const saved = await this.save();
				if (!saved || this.dirty) return false;
			}
			if (this.conflict) return false;
			const compiled = await this.compile();
			if (!compiled || compiled.success === false) return false;
			if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
			const version = this.version;
			await core.setCurrentVersion(workflowId, version);
			if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
			this.publishedVersion = version;
			this.liveSource = this.lispSource;
			this.liveSidecar = normalizeLayoutSidecar(this.layoutSidecar);
			this.liveMemoryMb = this.memoryMb;
			return true;
		} catch (err) {
			if (loadSeq === this.loadSeq && workflowId === this.workflowId) {
				this.lastError = errorMessage(err);
			}
			return false;
		} finally {
			if (loadSeq === this.loadSeq && workflowId === this.workflowId) {
				this.publishing = false;
			}
		}
	}

	/**
	 * Return to the live version: its source is saved over the draft (against the base), and
	 * undo starts over. Unsaved edits with no draft on the server are simply dropped.
	 */
	async discardDraft(): Promise<boolean> {
		if (this.publishing || this.discarding || this.compiling || !this.workflowId) return false;
		const loadSeq = this.loadSeq;
		const workflowId = this.workflowId;
		this.discarding = true;
		this.cancelAutosave();
		try {
			if (this.inflightSave) await this.inflightSave;
			if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
			let liveSource = this.liveSource;
			let liveSidecar = this.liveSidecar;
			if (liveSource === null && this.publishedVersion !== null) {
				const live = await core
					.workflowSource(workflowId, { version: this.publishedVersion, includeSidecar: true })
					.catch((err: unknown) => {
						this.lastError = errorMessage(err);
						return null;
					});
				if (!live || loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
				liveSource = this.liveSource = resolveWorkflowSource(live.source, this.workflowName);
				liveSidecar = this.liveSidecar = normalizeLayoutSidecar(live.layoutSidecarJson);
				this.liveMemoryMb = normalizeMemoryMb(live.memoryMb);
			}
			if (liveSource === null) {
				this.lastError = 'No live version to return to.';
				return false;
			}
			if (liveSource.trim().length === 0) {
				liveSource = this.liveSource = defaultLispTemplate(this.workflowName);
			}

			const prevSource = this.lispSource;
			const prevSidecar = normalizeLayoutSidecar(this.layoutSidecar);
			const prevMemoryMb = this.memoryMb;
			const prevDirty = this.dirty;
			const prevJustSaved = this.justSaved;
			const prevSelectedNodeId = this.selectedNodeId;
			const prevUndoStack = this.undoStack;
			const prevRedoStack = this.redoStack;

			const restorePrevious = async (err: string | null, conflict: SourceConflict | null) => {
				if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return;
				this.sourceSeq += 1;
				this.lispSource = prevSource;
				this.layoutSidecar = prevSidecar;
				this.memoryMb = prevMemoryMb;
				this.dirty = prevDirty;
				this.justSaved = prevJustSaved;
				this.selectedNodeId = prevSelectedNodeId;
				this.undoStack = prevUndoStack;
				this.redoStack = prevRedoStack;
				await this.reproject(prevSource, prevSidecar);
				if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return;
				this.lastError = err;
				this.conflict = conflict;
			};

			this.pushUndoSnapshot();
			this.sourceSeq += 1;
			this.lispSource = liveSource;
			this.memoryMb = this.liveMemoryMb;
			if (liveSidecar) this.layoutSidecar = normalizeLayoutSidecar(liveSidecar);
			this.lastError = null;
			this.dirty = true;
			const reprojected = await this.reproject(this.lispSource, this.layoutSidecar);
			if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;

			if (this.isDraft) {
				if (!reprojected) {
					await restorePrevious(this.lastError ?? 'The live version could not be parsed.', null);
					return false;
				}
				const res = await this.save();
				if (loadSeq !== this.loadSeq || workflowId !== this.workflowId) return false;
				if (!res) {
					await restorePrevious(this.lastError, this.conflict);
					return false;
				}
			} else {
				this.dirty = false;
			}
			this.undoStack = [];
			this.redoStack = [];
			// Back to the live version: there is nothing "Saved" to report, only what is live.
			this.justSaved = false;
			return true;
		} finally {
			if (loadSeq === this.loadSeq && workflowId === this.workflowId) {
				this.discarding = false;
			}
		}
	}

	/** A new version may or may not be live (the server's current may follow the latest). */
	private async refreshPublishedVersion(workflowId: string, expectedLoadSeq: number) {
		const stored = await readStoredSource(workflowId).catch(() => null);
		if (stored && expectedLoadSeq === this.loadSeq && workflowId === this.workflowId) {
			this.publishedVersion = stored.currentVersion;
		}
	}

	/** Editing a version newer than the live one: new runs still get the live version. */
	get isDraft(): boolean {
		return this.publishedVersion !== null && this.publishedVersion < this.version;
	}

	/** Resolve a save conflict by taking the stored source; Undo brings yours back. */
	async takeTheirs(): Promise<void> {
		const current = this.conflict;
		if (!current) return;
		const workflowId = this.workflowId;
		const loadSeq = this.loadSeq;
		this.cancelAutosave();
		this.pushUndoSnapshot();
		this.conflict = null;
		this.lastError = null;
		this.sourceBase = { version: current.version, checksum: current.checksum };
		this.sourceSeq += 1;
		this.lispSource = current.source;
		this.version = current.version;
		this.dirty = false;
		if (workflowId) {
			const stored = await readStoredSource(workflowId).catch(() => null);
			if (stored && loadSeq === this.loadSeq && workflowId === this.workflowId) {
				this.publishedVersion = stored.currentVersion;
				if (stored.layoutSidecarJson !== undefined) {
					this.layoutSidecar = normalizeLayoutSidecar(stored.layoutSidecarJson);
				}
				if (stored.memoryMb !== undefined && stored.memoryMb !== null) {
					const nextMem = normalizeMemoryMb(stored.memoryMb);
					this.memoryMb = nextMem;
					this.savedMemoryMb = nextMem;
				}
				if (stored.currentVersion === stored.version) {
					this.liveSource = resolveWorkflowSource(stored.source, this.workflowName);
					this.liveSidecar = normalizeLayoutSidecar(stored.layoutSidecarJson);
				} else {
					this.liveSource = null;
					this.liveSidecar = null;
				}
			}
		}
		await this.reproject(this.lispSource, this.layoutSidecar);
	}

	/** Resolve a save conflict by writing your source over the stored one. */
	async overwrite(): Promise<SaveSourceResult | null> {
		const current = this.conflict;
		if (!current) return null;
		this.sourceBase = { version: current.version, checksum: current.checksum };
		this.conflict = null;
		return this.save();
	}

	async save(): Promise<SaveSourceResult | null> {
		if (this.saving || this.compiling || !this.workflowId) return null;
		this.cancelAutosave();
		const run = this.runSave();
		this.inflightSave = run;
		try {
			return await run;
		} finally {
			if (this.inflightSave === run) this.inflightSave = null;
		}
	}

	private async runSave(): Promise<SaveSourceResult | null> {
		this.saving = true;
		this.lastError = null;
		// Every attempt asks the server again, so a refusal from an earlier attempt expires.
		this.serverDiagnostics = [];
		const saveLoadSeq = this.loadSeq;
		const saveSourceSeq = this.sourceSeq;
		const targetWorkflowId = this.workflowId;
		try {
			const sidecarToSave = await this.prepareSidecarForSave(saveLoadSeq, targetWorkflowId);
			if (!sidecarToSave || saveLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
				return null;
			}
			return await this.writeSource(targetWorkflowId, saveLoadSeq, sidecarToSave);
		} catch (err) {
			if (saveLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				// An edit during the request belongs to a newer source: its refusal says
				// nothing about what is on screen now.
				if (saveSourceSeq === this.sourceSeq) {
					this.serverDiagnostics = serverDiagnosticsOf(err, this.flowGraph);
				}
				this.lastError = errorMessage(err);
			}
			return null;
		} finally {
			if (saveLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.saving = false;
			}
		}
	}

	async compile(opts?: { forceRecompile?: boolean }): Promise<CompileWorkflowResult | null> {
		if (this.compiling || this.saving || !this.workflowId) return null;
		this.compiling = true;
		this.lastError = null;
		this.compilationProgress = null;
		const compileLoadSeq = this.loadSeq;
		const targetWorkflowId = this.workflowId;
		let stopped = false;
		let pollTimer: ReturnType<typeof setTimeout> | null = null;
		const startPolling = (targetVersion: number) => {
			const poll = async () => {
				if (stopped || compileLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
					return;
				}
				try {
					const progress = await core.compilationProgress(targetWorkflowId, targetVersion);
					if (!stopped && compileLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
						this.compilationProgress = progress;
					}
				} catch {
					// Best-effort progress polling; compileWorkflow result is authoritative.
				}
				if (!stopped && compileLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
					pollTimer = setTimeout(() => void poll(), 1000);
				}
			};
			pollTimer = setTimeout(() => void poll(), 1000);
		};
		try {
			if (this.dirty) {
				this.cancelAutosave();
				const sidecarToSave = await this.prepareSidecarForSave(compileLoadSeq, targetWorkflowId);
				if (
					!sidecarToSave ||
					compileLoadSeq !== this.loadSeq ||
					targetWorkflowId !== this.workflowId
				) {
					return null;
				}
				const saved = await this.writeSource(targetWorkflowId, compileLoadSeq, sidecarToSave);
				if (!saved) return null;
			}
			const targetVersion = this.version;
			startPolling(targetVersion);
			const compileRes = opts?.forceRecompile
				? await core.compileWorkflow(targetWorkflowId, targetVersion, { forceRecompile: true })
				: await core.compileWorkflow(targetWorkflowId, targetVersion);
			if (compileLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
				return null;
			}
			if (compileRes.success === false) {
				this.lastError = compileRes.error ?? compileRes.message ?? 'Compile failed';
			} else {
				void core
					.workflowVersions(targetWorkflowId)
					.then((res) => {
						if (compileLoadSeq !== this.loadSeq || this.workflowId !== targetWorkflowId) return;
						const match = res.data.find((v) => v.versionNumber === targetVersion);
						if (match?.memoryFloorBytes !== undefined) {
							this.memoryFloorBytes = match.memoryFloorBytes ?? null;
						}
					})
					.catch(() => undefined);
			}
			return compileRes;
		} catch (err) {
			if (compileLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.lastError = errorMessage(err);
			}
			return null;
		} finally {
			stopped = true;
			if (pollTimer !== null) clearTimeout(pollTimer);
			if (compileLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.compiling = false;
			}
		}
	}

	/** Query and cache the typed lexical scope at `nodeId` (null = top-level `run` scope). */
	async queryScopeAt(nodeId: string | null): Promise<ScopeInfo | null> {
		if (!this.lispSource || this.hasSyntaxError) return this.selectedScope;
		const key = `${this.sourceSeq}::${nodeId ?? ''}`;
		const cached = this.scopeCache[key];
		if (cached) return cached;
		try {
			const res = await scopeAtLispNode(this.lispSource, nodeId);
			if (!res.success) return null;
			this.scopeCache[key] = res.scope;
			this.scopeCacheKeys.push(key);
			if (this.scopeCacheKeys.length > 64) {
				const oldest = this.scopeCacheKeys.shift();
				if (oldest !== undefined) delete this.scopeCache[oldest];
			}
			return res.scope;
		} catch {
			return null;
		}
	}

	/** Refresh `selectedScope` for the currently selected node (guarded against stale races). */
	async refreshSelectedScope(nodeId: string | null): Promise<void> {
		const seq = ++this.scopeSeq;
		const scope = await this.queryScopeAt(nodeId);
		if (seq === this.scopeSeq && nodeId === this.selectedNodeId) {
			this.selectedScope = scope;
		}
	}

	/** Toggle the optional canvas snapshot-weight / wave-overlap pill overlay. */
	toggleSnapshotWeights(): void {
		this.showSnapshotWeights = !this.showSnapshotWeights;
		if (this.showSnapshotWeights) {
			void this.refreshHorizonPlan();
		}
	}

	private async extractChildIds(source: string): Promise<string[]> {
		if (!source.trim()) return [];
		const ids: string[] = [];
		const seen = new SvelteSet<string>();
		const pushId = (raw: string) => {
			const bare = raw.replace(/^workflow\./, '').trim();
			if (bare && !seen.has(bare)) {
				seen.add(bare);
				ids.push(bare);
			}
		};
		try {
			const meta = await extractLispWorkflowMetadata(source);
			if (meta.success) {
				for (const childId of meta.metadata.childWorkflows) {
					pushId(childId);
				}
				return ids;
			}
		} catch {
			// Fall through to regex extraction if metadata parsing fails.
		}
		const reqMatch = /\(:require\b([\s\S]*?)\)\s*\)/.exec(source);
		const hay = reqMatch ? reqMatch[1] : source;
		const re = /\[workflow\.([^\s\]]+)/g;
		let m: RegExpExecArray | null;
		while ((m = re.exec(hay)) !== null) {
			pushId(m[1]);
		}
		return ids;
	}

	private async fetchChildSource(childId: string): Promise<string | null> {
		const cachedVer = this.childVersionCache.get(childId);
		if (cachedVer !== undefined) {
			const cached = this.childSourceCache.get(`${childId}::${cachedVer}`);
			if (cached !== undefined) return cached;
		}
		try {
			const latest = await core.workflowSource(childId);
			const targetVer = latest.currentVersion ?? latest.version;
			const cacheKey = `${childId}::${targetVer}`;
			const cached = this.childSourceCache.get(cacheKey);
			if (cached !== undefined) {
				this.childVersionCache.set(childId, targetVer);
				return cached;
			}
			let resolvedSource = latest.source;
			if (
				latest.currentVersion !== null &&
				latest.currentVersion !== undefined &&
				latest.currentVersion !== latest.version
			) {
				try {
					const published = await core.workflowSource(childId, {
						version: latest.currentVersion
					});
					resolvedSource = published.source;
				} catch {
					// Fall back to latest if published version fetch fails.
				}
			}
			if (typeof resolvedSource === 'string' && resolvedSource.trim().length > 0) {
				this.childSourceCache.set(cacheKey, resolvedSource);
				this.childVersionCache.set(childId, targetVer);
				return resolvedSource;
			}
			return null;
		} catch {
			return null;
		}
	}

	/**
	 * Resolve the transitive closure of `(:require [workflow.<id> :as ...])` child workflows
	 * across `sources` (bounded against cycles, omitting any child that fails to load),
	 * keyed strictly by bare `<id>` stripped of `"workflow."` to match `RuntaraForms::children`.
	 */
	async resolveChildSources(sources: string[]): Promise<Record<string, string>> {
		const children: Record<string, string> = {};
		const visited = new SvelteSet<string>();
		const queue: string[] = [];

		for (const src of sources) {
			const direct = await this.extractChildIds(src);
			for (const id of direct) {
				if (!visited.has(id)) queue.push(id);
			}
		}

		while (queue.length > 0) {
			const childId = queue.shift()!;
			if (visited.has(childId)) continue;
			visited.add(childId);
			const childSrc = await this.fetchChildSource(childId);
			if (!childSrc) continue;
			children[childId] = childSrc;
			const nested = await this.extractChildIds(childSrc);
			for (const id of nested) {
				if (!visited.has(id)) queue.push(id);
			}
		}

		return children;
	}

	/**
	 * Compute the exact post-`sm` Event-Horizon & snapshot plan (waves, elided buffers,
	 * auto-narrowed slots, `SnapshotBudget`, and `W101`–`W109`). Falls back to AST-level
	 * `analyzeLispHorizon` when lowering cannot run (e.g. embedded child workflow not loaded).
	 */
	async refreshHorizonPlan(force = false): Promise<HorizonPlan | null> {
		const source = this.lispSource;
		if (!source) return null;
		const key = `${this.sourceSeq}::${source.length}`;
		if (
			!force &&
			key === this.lastHorizonKey &&
			(this.horizonPlan || this.horizonDiagnostics.length > 0)
		) {
			return this.horizonPlan;
		}
		const seq = ++this.horizonSeq;
		this.horizonLoading = true;
		this.horizonError = null;
		try {
			const children = await this.resolveChildSources([source]);
			if (seq !== this.horizonSeq || source !== this.lispSource) return this.horizonPlan;
			const res = await inspectLispHorizonPlan(source, children);
			if (seq !== this.horizonSeq || source !== this.lispSource) return this.horizonPlan;
			if (res.success) {
				this.horizonPlan = res.plan;
				this.horizonDiagnostics = res.plan.diagnostics;
				this.lastHorizonKey = key;
				return res.plan;
			}
			// Fallback to AST-level horizon lints when full lowering cannot complete (e.g. syntax or child workflow).
			const fallback = await analyzeLispHorizon(source);
			if (seq !== this.horizonSeq || source !== this.lispSource) return this.horizonPlan;
			this.horizonPlan = null;
			this.horizonDiagnostics = fallback.success
				? fallback.diagnostics.filter((d) => /^W(084|099|10\d)$/.test(d.code))
				: [];
			this.horizonError = res.error;
			this.lastHorizonKey = key;
			return null;
		} catch (err) {
			if (seq === this.horizonSeq) {
				this.horizonError = errorMessage(err);
			}
			return null;
		} finally {
			if (seq === this.horizonSeq) {
				this.horizonLoading = false;
			}
		}
	}

	/**
	 * Statically diff `liveSource -> lispSource` to classify parked-run upgrade compatibility
	 * (`fast-restore`, `safe-replay`, `needs-attention`, `incompatible`).
	 */
	async computeUpgradeDiff(force = false): Promise<UpgradeReport | null> {
		const live = this.liveSource;
		const draft = this.lispSource;
		if (!live || !draft || this.hasErrorDiagnostics) {
			this.upgradeReport = null;
			this.upgradeDiffError = null;
			return null;
		}
		const key = `${live.length}:${draft.length}:${this.sourceSeq}`;
		if (!force && key === this.lastUpgradeKey && this.upgradeReport) {
			return this.upgradeReport;
		}
		const seq = ++this.upgradeDiffSeq;
		this.upgradeDiffLoading = true;
		this.upgradeDiffError = null;
		try {
			const children = await this.resolveChildSources([live, draft]);
			if (seq !== this.upgradeDiffSeq || draft !== this.lispSource) return this.upgradeReport;
			const res = await diffLispWorkflows(live, draft, children);
			if (seq !== this.upgradeDiffSeq || draft !== this.lispSource) return this.upgradeReport;
			if (res.success) {
				this.upgradeReport = res.report;
				this.lastUpgradeKey = key;
				return res.report;
			}
			this.upgradeReport = null;
			this.upgradeDiffError = res.error;
			return null;
		} catch (err) {
			if (seq === this.upgradeDiffSeq) {
				this.upgradeDiffError = errorMessage(err);
			}
			return null;
		} finally {
			if (seq === this.upgradeDiffSeq) {
				this.upgradeDiffLoading = false;
			}
		}
	}

	async run(inputs?: {
		data?: Record<string, unknown>;
		variables?: Record<string, unknown>;
		debug?: boolean;
		runLabel?: string;
		permissions?: RunPermissions | null;
	}): Promise<string | null> {
		if (this.running || !this.workflowId || this.conflict !== null) return null;
		this.running = true;
		this.lastError = null;
		const runLoadSeq = this.loadSeq;
		const targetWorkflowId = this.workflowId;
		try {
			if (this.inflightSave) {
				await this.inflightSave;
				if (runLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) return null;
			}
			if (this.dirty) {
				const saved = await this.save();
				if (!saved || runLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
					return null;
				}
			}
			const payload: ExecuteWorkflowPayload = {
				inputs: {
					data: inputs?.data ?? {},
					variables: inputs?.variables ?? {}
				},
				...(inputs?.debug !== undefined ? { debug: inputs.debug } : {}),
				...(inputs?.runLabel !== undefined ? { runLabel: inputs.runLabel } : {}),
				...(inputs?.permissions ? { permissions: inputs.permissions } : {})
			};
			const res = await core.executeWorkflow(targetWorkflowId, payload, this.version);
			if (runLoadSeq !== this.loadSeq || targetWorkflowId !== this.workflowId) {
				return null;
			}
			this.activeRunId = res.instanceId;
			return res.instanceId;
		} catch (err) {
			if (runLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.lastError = errorMessage(err);
			}
			return null;
		} finally {
			if (runLoadSeq === this.loadSeq && targetWorkflowId === this.workflowId) {
				this.running = false;
			}
		}
	}
}

/** The latest stored source, or null when the workflow has none yet (404). */
async function readStoredSource(workflowId: string): Promise<WorkflowSource | null> {
	try {
		return await core.workflowSource(workflowId, { includeSidecar: true });
	} catch (err) {
		if (err instanceof ApiRequestError && err.status === 404) return null;
		throw err;
	}
}

export function createStudioStore(store = new LispStudioState()): LispStudioState {
	setContext(STUDIO_CONTEXT_KEY, store);
	return store;
}

export function useStudioStore(): LispStudioState {
	return getContext<LispStudioState>(STUDIO_CONTEXT_KEY);
}
