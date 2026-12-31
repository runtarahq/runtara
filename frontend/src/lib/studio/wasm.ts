import initWasm, {
	addAgentCapabilities,
	agentCatalogComplete,
	agentCatalogLoaded,
	analyzeLispHorizonJson,
	applyLispUiEditJson,
	buildReplStepContextJson,
	compileExpression,
	diffLispWorkflowsJson,
	extractLispWorkflowMetadataJson,
	findLispNodeAtOffsetJson,
	formatLispWorkflowJson,
	getAgentJson,
	getAgentsJson,
	getCapabilitySchemaJson,
	initAgentCatalog,
	initSync,
	inspectLispHorizonPlanJson,
	projectLispFlowGraphJson,
	pruneLispLayoutSidecarJson,
	scopeAtLispNodeJson,
	validateLispExprJson,
	validateLispWorkflowJson
} from 'runtara-validation-wasm';
import wasmUrl from 'runtara-validation-wasm/runtara_validation_bg.wasm?url';
import runtimeUrl from 'runtara-validation-wasm/runtara_rt_plain.wasm?url';
import { runCompiledExpression, type ExpressionRun } from './expression-run';
import type {
	AddAgentCapabilitiesResult,
	AnalyzeLispHorizonResult,
	ApplyLispUiEditResult,
	DiagnosticView,
	DiffLispWorkflowsResult,
	BuildReplStepContextResult,
	EvalExpressionContext,
	EvaluateLispExpressionResult,
	ExtractLispWorkflowMetadataResult,
	FindLispNodeAtOffsetResult,
	FlowGraphView,
	FlowProjectionOptions,
	FormatLispWorkflowResult,
	HorizonPlan,
	InitAgentCatalogResult,
	InspectLispHorizonPlanResult,
	LayoutSidecar,
	NodeLayout,
	ProjectLispFlowGraphResult,
	PruneLispLayoutSidecarResult,
	ScopeAtLispNodeResult,
	UiEdit,
	ValidateLispExprResult,
	ValidateLispWorkflowResult,
	WasmAgentInfo,
	WasmCapabilityInfo
} from './types';

let initPromise: Promise<unknown> | null = null;
let wasmReady = false;

function isNodeRuntime(): boolean {
	return typeof process !== 'undefined' && Boolean(process.versions?.node);
}

function parseJson<T>(raw: string): T {
	return JSON.parse(raw) as T;
}

/**
 * Names the compiler makes for itself (a group of futures binds `__futures_<offset>`,
 * synthetic temps start with `#`): not the author's, so they are never shown or read as a step's
 * values.
 */
const INTERNAL_NAME = /^(?:__futures_|#)/;

/** Drops compiler-internal names from a projected graph's writes and reads, in place. */
function withoutInternalNames<T>(result: T): T {
	const graph = (result as { flowGraph?: FlowGraphView } | null)?.flowGraph;
	for (const node of graph?.nodes ?? []) {
		if (node.writes) node.writes = node.writes.filter((w) => !INTERNAL_NAME.test(w));
		if (node.reads) node.reads = node.reads.filter((r) => !INTERNAL_NAME.test(r.binding));
	}
	return result;
}

function cleanHorizonPlan(plan: HorizonPlan): HorizonPlan {
	for (const branch of plan.branches) {
		for (const sp of branch.suspensionPoints) {
			sp.liveSlots = sp.liveSlots.filter((name) => !INTERNAL_NAME.test(name));
		}
	}
	return plan;
}

function loadWasmBytesInNode(): Uint8Array {
	const fs = process.getBuiltinModule('node:fs');
	const mod = process.getBuiltinModule('node:module');
	const require = mod.createRequire(import.meta.url);
	const wasmPath = require.resolve('runtara-validation-wasm/runtara_validation_bg.wasm');
	return fs.readFileSync(wasmPath);
}

export function isWasmLoaded(): boolean {
	return wasmReady;
}

export function ensureWasmLoaded(): Promise<unknown> {
	if (wasmReady && initPromise) {
		return initPromise;
	}
	initPromise ??= (async () => {
		const out = isNodeRuntime()
			? await initWasm({ module_or_path: loadWasmBytesInNode() })
			: await initWasm({ module_or_path: wasmUrl });
		wasmReady = true;
		return out;
	})().catch((error: unknown) => {
		wasmReady = false;
		initPromise = null;
		throw error;
	});
	return initPromise;
}

/**
 * Synchronously instantiates the WASM module when running under Node (e.g., Vitest `server`
 * tests or synchronous mock step synthesis). Returns `false` in browser runtimes where async
 * `ensureWasmLoaded()` must be used.
 */
export function ensureWasmLoadedSyncInNode(): boolean {
	if (wasmReady) return true;
	if (!isNodeRuntime()) return false;
	const out = initSync({ module: loadWasmBytesInNode() });
	wasmReady = true;
	initPromise = Promise.resolve(out);
	return true;
}

export function normalizeLayoutSidecar(
	sidecar?: Partial<LayoutSidecar> | LayoutSidecar | null
): LayoutSidecar {
	const schemaVersion =
		typeof sidecar?.schemaVersion === 'number' && Number.isFinite(sidecar.schemaVersion)
			? sidecar.schemaVersion
			: 1;

	const nodes: Record<string, NodeLayout> = {};
	if (sidecar?.nodes && typeof sidecar.nodes === 'object' && !Array.isArray(sidecar.nodes)) {
		for (const [key, raw] of Object.entries(sidecar.nodes)) {
			if (!raw || typeof raw !== 'object') continue;
			const entry: NodeLayout = {};
			if (
				raw.position &&
				typeof raw.position.x === 'number' &&
				typeof raw.position.y === 'number' &&
				Number.isFinite(raw.position.x) &&
				Number.isFinite(raw.position.y)
			) {
				entry.position = { x: raw.position.x, y: raw.position.y };
			}
			if (typeof raw.collapsed === 'boolean') {
				entry.collapsed = raw.collapsed;
			}
			nodes[key] = entry;
		}
	}

	const normalized: LayoutSidecar = {
		schemaVersion,
		nodes
	};

	if (
		sidecar?.viewport &&
		typeof sidecar.viewport.x === 'number' &&
		typeof sidecar.viewport.y === 'number' &&
		typeof sidecar.viewport.zoom === 'number' &&
		Number.isFinite(sidecar.viewport.x) &&
		Number.isFinite(sidecar.viewport.y) &&
		Number.isFinite(sidecar.viewport.zoom)
	) {
		normalized.viewport = {
			x: sidecar.viewport.x,
			y: sidecar.viewport.y,
			zoom: sidecar.viewport.zoom
		};
	}

	return normalized;
}

function serializeSidecar(sidecar?: LayoutSidecar | string | null): string | undefined {
	if (sidecar === undefined || sidecar === null) return undefined;
	if (typeof sidecar === 'string') return sidecar;
	return JSON.stringify(normalizeLayoutSidecar(sidecar));
}

function serializeOptions(options?: FlowProjectionOptions): string | undefined {
	if (options === undefined) return undefined;
	return JSON.stringify(options);
}

// ---------------------------------------------------------------------------
// Agent Catalog Initialization & Inspection
// ---------------------------------------------------------------------------

export function isAgentCatalogLoaded(): boolean {
	return wasmReady && agentCatalogLoaded();
}

/**
 * Whether the loaded catalog is complete (pushed whole with `setAgentCatalog`). The Studio's is
 * partial: only the capabilities it has needed, an agent or capability it does not hold being
 * not loaded yet rather than missing (no error for it, nothing checked of its step).
 */
export function isAgentCatalogComplete(): boolean {
	return wasmReady && agentCatalogComplete();
}

/** A whole catalog (tests, the mock server): the validator then knows every agent there is. */
export async function setAgentCatalog(agents: WasmAgentInfo[]): Promise<InitAgentCatalogResult> {
	await ensureWasmLoaded();
	return parseJson<InitAgentCatalogResult>(initAgentCatalog(JSON.stringify(agents)));
}

export const initAgentCatalogWasm = setAgentCatalog;

/**
 * Merges agents, each with the capabilities to add (full schemas), into the loaded catalog,
 * making a partial one when none is loaded. Takes `POST /capabilities/schemas`'s answer as is.
 */
export async function addAgentCapabilitiesToCatalog(
	agents: WasmAgentInfo[] | { agents: WasmAgentInfo[] }
): Promise<AddAgentCapabilitiesResult> {
	await ensureWasmLoaded();
	return parseJson<AddAgentCapabilitiesResult>(addAgentCapabilities(JSON.stringify(agents)));
}

/** Whether the loaded catalog holds this capability's schema (false before the WASM loads). */
export function hasCapabilitySchema(agentId: string, capabilityId: string): boolean {
	if (!wasmReady || !agentCatalogLoaded()) return false;
	return (
		parseJson<WasmCapabilityInfo | null>(getCapabilitySchemaJson(agentId, capabilityId)) !== null
	);
}

/** The agents the loaded catalog holds (in the Studio, only those it has needed so far). */
export async function getAgentsFromWasm(): Promise<WasmAgentInfo[]> {
	await ensureWasmLoaded();
	return parseJson<{ agents: WasmAgentInfo[] }>(getAgentsJson()).agents;
}

export async function getAgentFromWasm(agentId: string): Promise<WasmAgentInfo | null> {
	await ensureWasmLoaded();
	return parseJson<WasmAgentInfo | null>(getAgentJson(agentId));
}

export async function getCapabilitySchemaFromWasm(
	agentId: string,
	capabilityId: string
): Promise<WasmCapabilityInfo | null> {
	await ensureWasmLoaded();
	return parseJson<WasmCapabilityInfo | null>(getCapabilitySchemaJson(agentId, capabilityId));
}

// ---------------------------------------------------------------------------
// DSL 4.0 Lisp WASM Bindings
// ---------------------------------------------------------------------------

export async function validateLispWorkflow(
	source: string,
	sidecar?: LayoutSidecar | string | null,
	options?: FlowProjectionOptions
): Promise<ValidateLispWorkflowResult> {
	await ensureWasmLoaded();
	return withoutInternalNames(
		parseJson<ValidateLispWorkflowResult>(
			validateLispWorkflowJson(source, serializeSidecar(sidecar), serializeOptions(options))
		)
	);
}

export async function validateLispExpr(
	workflowSource: string,
	exprSource: string,
	atNodeId?: string | null,
	extraLocals?: string[]
): Promise<ValidateLispExprResult> {
	await ensureWasmLoaded();
	const extraJson = extraLocals && extraLocals.length > 0 ? JSON.stringify(extraLocals) : undefined;
	return parseJson<ValidateLispExprResult>(
		validateLispExprJson(workflowSource, exprSource, atNodeId ?? undefined, extraJson)
	);
}

export async function formatLispWorkflow(source: string): Promise<FormatLispWorkflowResult> {
	await ensureWasmLoaded();
	return parseJson<FormatLispWorkflowResult>(formatLispWorkflowJson(source));
}

export async function projectLispFlowGraph(
	source: string,
	sidecar?: LayoutSidecar | string | null,
	options?: FlowProjectionOptions
): Promise<ProjectLispFlowGraphResult> {
	await ensureWasmLoaded();
	return withoutInternalNames(
		parseJson<ProjectLispFlowGraphResult>(
			projectLispFlowGraphJson(source, serializeSidecar(sidecar), serializeOptions(options))
		)
	);
}

/**
 * Synchronous flow projection helper for callers that have already ensured WASM is loaded
 * (or are running under Node where `ensureWasmLoadedSyncInNode()` can load it).
 */
export function projectLispFlowGraphSync(
	source: string,
	sidecar?: LayoutSidecar | string | null,
	options?: FlowProjectionOptions
): ProjectLispFlowGraphResult {
	if (!wasmReady && !ensureWasmLoadedSyncInNode()) {
		return { success: false, error: 'WASM module is not loaded yet.' };
	}
	return withoutInternalNames(
		parseJson<ProjectLispFlowGraphResult>(
			projectLispFlowGraphJson(source, serializeSidecar(sidecar), serializeOptions(options))
		)
	);
}

export async function applyLispUiEdit(
	source: string,
	edit: UiEdit,
	sidecar?: LayoutSidecar | string | null,
	options?: FlowProjectionOptions
): Promise<ApplyLispUiEditResult> {
	await ensureWasmLoaded();
	const raw = applyLispUiEditJson(
		source,
		JSON.stringify(edit),
		serializeSidecar(sidecar),
		serializeOptions(options)
	);
	const parsed = parseJson<ApplyLispUiEditResult>(raw);
	if (!parsed.success) {
		return {
			success: false,
			diagnostic: parsed.diagnostic,
			diagnostics: parsed.diagnostics,
			error: parsed.error
		};
	}
	return withoutInternalNames(parsed);
}

export async function findLispNodeAtOffset(
	source: string,
	byteOffset: number,
	options?: FlowProjectionOptions
): Promise<FindLispNodeAtOffsetResult> {
	await ensureWasmLoaded();
	return parseJson<FindLispNodeAtOffsetResult>(
		findLispNodeAtOffsetJson(source, byteOffset, serializeOptions(options))
	);
}

export async function buildReplStepContext(
	source: string,
	nodeId: string
): Promise<BuildReplStepContextResult> {
	await ensureWasmLoaded();
	return parseJson<BuildReplStepContextResult>(buildReplStepContextJson(source, nodeId));
}

/** How long one expression may run before it is stopped. */
const EXPRESSION_TIME_MS = 2_000;
/** How many compiled expressions are kept before the cache starts again. */
const KEPT_EXPRESSIONS = 256;

let runtimeBytes: Promise<Uint8Array> | null = null;
const compiled = new Map<string, Uint8Array>();
let worker: Worker | null = null;

/** The plain runtime module the package ships: what expressions are compiled with. */
function plainRuntime(): Promise<Uint8Array> {
	runtimeBytes ??= (async () => {
		if (isNodeRuntime()) {
			const fs = process.getBuiltinModule('node:fs');
			const mod = process.getBuiltinModule('node:module');
			const require = mod.createRequire(import.meta.url);
			return fs.readFileSync(require.resolve('runtara-validation-wasm/runtara_rt_plain.wasm'));
		}
		const response = await fetch(runtimeUrl);
		if (!response.ok) throw new Error(`the plain runtime module: ${response.status}`);
		return new Uint8Array(await response.arrayBuffer());
	})().catch((error: unknown) => {
		runtimeBytes = null;
		throw error;
	});
	return runtimeBytes;
}

/** How long the worker may take to load before expressions are given up on. */
const WORKER_START_MS = 30_000;

let workerReady: Promise<Worker> | null = null;
let queue: Promise<unknown> = Promise.resolve();

/** The expression worker, once it has loaded; a worker that fails to load is dropped. */
function readyWorker(): Promise<Worker> {
	workerReady ??= new Promise<Worker>((resolve, reject) => {
		const starting = new Worker(new URL('./expression.worker.ts', import.meta.url), {
			type: 'module'
		});
		worker = starting;
		const timer = setTimeout(() => fail('the expression worker did not start'), WORKER_START_MS);
		function fail(reason: string) {
			clearTimeout(timer);
			starting.terminate();
			if (worker === starting) {
				worker = null;
				workerReady = null;
			}
			reject(new Error(reason));
		}
		starting.onerror = () => fail('the expression worker could not load');
		starting.onmessage = (event: MessageEvent<{ ready?: boolean }>) => {
			if (!event.data?.ready) return;
			clearTimeout(timer);
			starting.onerror = null;
			resolve(starting);
		};
	});
	return workerReady;
}

/** Runs one expression in the loaded worker; only its own running counts against its time. */
async function runInWorker(bytes: Uint8Array, input: string): Promise<ExpressionRun> {
	let running: Worker;
	try {
		running = await readyWorker();
	} catch (error) {
		return { ok: false, error: error instanceof Error ? error.message : String(error) };
	}
	return new Promise((resolve) => {
		const timer = setTimeout(() => {
			running.terminate();
			if (worker === running) {
				worker = null;
				workerReady = null;
			}
			resolve({ ok: false, error: 'The expression ran past its limits.' });
		}, EXPRESSION_TIME_MS);
		running.onmessage = (event: MessageEvent<ExpressionRun>) => {
			clearTimeout(timer);
			resolve(event.data);
		};
		running.postMessage({ bytes, input });
	});
}

/**
 * Runs a compiled expression: in a worker in the browser, stopped past its time; inline in Node.
 * Runs go one at a time, so each answer reaches the run that asked and stopping one stops no other.
 */
function runWithLimit(bytes: Uint8Array, input: string): Promise<ExpressionRun> {
	if (isNodeRuntime() || typeof Worker === 'undefined') {
		return runCompiledExpression(bytes, input);
	}
	const run = queue.then(() => runInWorker(bytes, input));
	queue = run.catch(() => undefined);
	return run;
}

/**
 * Evaluates one pure expression here, in the browser: runtara compiles it (`compileExpression`,
 * with the plain runtime module) into a module that imports nothing, and the module runs in a
 * worker, stopped past its time. The server evaluates nothing. With `form`, the expression is a
 * schema field's `:visible-when` or `:required-when`, and a bare name is one of the form's fields.
 */
export async function evaluateLispExpression(
	exprSource: string,
	context: EvalExpressionContext
): Promise<EvaluateLispExpressionResult> {
	try {
		await ensureWasmLoaded();
		const form = 'form' in context;
		const bindings = form ? {} : (context.bindings ?? {});
		const names = Object.keys(bindings).sort();
		const key = JSON.stringify([exprSource, names, form]);
		let bytes = compiled.get(key);
		if (!bytes) {
			try {
				bytes = compileExpression(await plainRuntime(), exprSource, JSON.stringify(names), form);
			} catch (refusal) {
				const raw = typeof refusal === 'string' ? refusal : String(refusal);
				try {
					const parsed = JSON.parse(raw) as { error?: string; diagnostic?: DiagnosticView };
					return {
						success: false,
						error: parsed.error ?? raw,
						...(parsed.diagnostic ? { diagnostic: parsed.diagnostic } : {})
					};
				} catch {
					return { success: false, error: raw };
				}
			}
			if (compiled.size >= KEPT_EXPRESSIONS) compiled.clear();
			compiled.set(key, bytes);
		}
		const input = JSON.stringify(
			form
				? { data: context.form, variables: null, run: null, bindings: {} }
				: {
						data: context.data ?? {},
						variables: context.variables ?? {},
						run: context.run ?? {},
						bindings
					}
		);
		const run = await runWithLimit(bytes, input);
		return run.ok
			? { success: true, value: run.value ?? null }
			: { success: false, error: run.error };
	} catch (e) {
		return { success: false, error: e instanceof Error ? e.message : String(e) };
	}
}

export async function pruneLispLayoutSidecar(
	source: string,
	sidecar: LayoutSidecar | string
): Promise<PruneLispLayoutSidecarResult> {
	await ensureWasmLoaded();
	const serialized =
		typeof sidecar === 'string' ? sidecar : JSON.stringify(normalizeLayoutSidecar(sidecar));
	const parsed = parseJson<PruneLispLayoutSidecarResult>(
		pruneLispLayoutSidecarJson(source, serialized)
	);
	if (parsed.success) {
		return {
			success: true,
			layout: normalizeLayoutSidecar(parsed.layout)
		};
	}
	return parsed;
}

export async function extractLispWorkflowMetadata(
	source: string
): Promise<ExtractLispWorkflowMetadataResult> {
	await ensureWasmLoaded();
	return parseJson<ExtractLispWorkflowMetadataResult>(extractLispWorkflowMetadataJson(source));
}

export async function scopeAtLispNode(
	source: string,
	atNodeId?: string | null
): Promise<ScopeAtLispNodeResult> {
	await ensureWasmLoaded();
	const parsed = parseJson<ScopeAtLispNodeResult>(
		scopeAtLispNodeJson(source, atNodeId ?? undefined)
	);
	if (parsed.success) {
		parsed.scope.bindings = parsed.scope.bindings.filter((b) => !INTERNAL_NAME.test(b.name));
	}
	return parsed;
}

export async function analyzeLispHorizon(source: string): Promise<AnalyzeLispHorizonResult> {
	await ensureWasmLoaded();
	return parseJson<AnalyzeLispHorizonResult>(analyzeLispHorizonJson(source));
}

export async function inspectLispHorizonPlan(
	source: string,
	children?: Record<string, string> | null
): Promise<InspectLispHorizonPlanResult> {
	await ensureWasmLoaded();
	const childrenJson =
		children && Object.keys(children).length > 0 ? JSON.stringify(children) : undefined;
	const parsed = parseJson<InspectLispHorizonPlanResult>(
		inspectLispHorizonPlanJson(source, childrenJson)
	);
	if (parsed.success) {
		cleanHorizonPlan(parsed.plan);
	}
	return parsed;
}

export async function diffLispWorkflows(
	v1Source: string,
	v2Source: string,
	children?: Record<string, string> | null
): Promise<DiffLispWorkflowsResult> {
	await ensureWasmLoaded();
	const childrenJson =
		children && Object.keys(children).length > 0 ? JSON.stringify(children) : undefined;
	return parseJson<DiffLispWorkflowsResult>(
		diffLispWorkflowsJson(v1Source, v2Source, childrenJson)
	);
}
