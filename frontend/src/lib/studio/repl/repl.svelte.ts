import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { core } from '#lib/api/client.js';
import type {
	ReplEvalRequest,
	ReplEvalResponse,
	RunDetail,
	RunPermissions,
	RunStep
} from '#lib/api/types.js';
import {
	extractBindingPreviewValue,
	extractBindingPreviewValues,
	extractEffectfulBindingValues,
	seedWorkflowSampleData,
	seedWorkflowVariables
} from '../inspector/inspector-helpers';
import type { FlowGraphView, FlowNode } from '../types';
import { buildReplStepContext, evaluateLispExpression, projectLispFlowGraph } from '../wasm';
import {
	expandDefnHelperCalls,
	extractHelperName,
	isRecord,
	nowIso,
	parseDefnHelpers
} from './repl-helpers';

export interface ReplHistoryEntry {
	id: string;
	source: string;
	timestamp: string;
	response: ReplEvalResponse | null;
	transportError?: string | null;
}

export interface SeedFromStepOptions {
	lispSource: string;
	flowGraph: FlowGraphView | null;
	nodeId: string;
	runDetail?: RunDetail | null;
	runSteps?: Record<string, RunStep> | Map<string, RunStep> | null;
}

const MAX_HISTORY_ENTRIES = 50;

function lookupRunStep(
	runSteps: Record<string, RunStep> | Map<string, RunStep> | null | undefined,
	runtimeStepId: string | undefined,
	altRuntimeStepIds?: string[]
): RunStep | undefined {
	if (!runSteps) return undefined;
	const read = (id: string): RunStep | undefined =>
		runSteps instanceof Map ? runSteps.get(id) : runSteps[id];
	if (runtimeStepId) {
		const primary = read(runtimeStepId);
		if (primary) return primary;
	}
	if (altRuntimeStepIds) {
		for (const altId of altRuntimeStepIds) {
			const alt = read(altId);
			if (alt) return alt;
		}
	}
	return undefined;
}

function mergeHelpers(baseHelpers: string[], sessionHelpers: Record<string, string>): string[] {
	const merged = new SvelteMap<string, string>();
	const anon: string[] = [];
	for (const h of baseHelpers) {
		const trimmed = h.trim();
		if (!trimmed) continue;
		const name = extractHelperName(trimmed);
		if (name) {
			merged.set(name, trimmed);
		} else {
			anon.push(trimmed);
		}
	}
	for (const [name, src] of Object.entries(sessionHelpers)) {
		merged.set(name, src);
	}
	return [...anon, ...merged.values()];
}

function mapStateSchema(rawSchema: Record<string, unknown> | undefined): Record<string, string> {
	const out: Record<string, string> = {};
	if (!rawSchema) return out;
	for (const [key, field] of Object.entries(rawSchema)) {
		if (typeof field === 'string') {
			out[key] = field;
		} else if (isRecord(field) && typeof field.type === 'string') {
			out[key] = field.type;
		}
	}
	return out;
}

export class ReplSessionState {
	open = $state<boolean>(false);
	input = $state<string>('');
	traceEnabled = $state<boolean>(true);
	evaluating = $state<boolean>(false);
	requires = $state.raw<Array<{ namespace: string; alias?: string }>>([]);
	helpers = $state.raw<string[]>([]);
	locals = $state.raw<Record<string, unknown>>({});
	data = $state.raw<unknown>({});
	variables = $state.raw<Record<string, unknown>>({});
	state = $state.raw<Record<string, unknown>>({});
	stateSchema = $state.raw<Record<string, string>>({});
	lastResponse = $state.raw<ReplEvalResponse | null>(null);
	errorMessage = $state<string | null>(null);
	history = $state.raw<ReplHistoryEntry[]>([]);
	permissions = $state.raw<RunPermissions | null>(null);

	private sessionHelpers: Record<string, string> = {};
	private workflowHelpers: string[] = [];
	private dataOverriddenByReplay = false;
	private evalSeq = 0;
	private seedSeq = 0;

	syncWorkflowContext(flowGraph: FlowGraphView | null): void {
		if (!flowGraph) {
			this.requires = [];
			this.workflowHelpers = [];
			this.helpers = mergeHelpers([], this.sessionHelpers);
			this.variables = {};
			this.stateSchema = {};
			if (!this.dataOverriddenByReplay) {
				this.data = {};
			}
			return;
		}

		this.requires = (flowGraph.config.requires ?? []).map((r) =>
			r.alias ? { namespace: r.namespace, alias: r.alias } : { namespace: r.namespace }
		);
		this.workflowHelpers = (flowGraph.helpers ?? [])
			.map((h) => h.sourceSnippet?.trim() ?? '')
			.filter(Boolean);
		this.helpers = mergeHelpers(this.workflowHelpers, this.sessionHelpers);
		this.variables = seedWorkflowVariables(flowGraph.config);
		this.stateSchema = mapStateSchema(flowGraph.config.state);
		if (!this.dataOverriddenByReplay) {
			this.data = seedWorkflowSampleData(flowGraph.config);
		}
	}

	async evaluate(overrideSource?: string): Promise<ReplEvalResponse | null> {
		const source = (overrideSource ?? this.input).trim();
		if (!source) {
			this.errorMessage = 'Enter a Clojure expression to evaluate.';
			return null;
		}

		const mySeq = ++this.evalSeq;
		this.errorMessage = null;
		this.evaluating = true;

		const req: ReplEvalRequest = {
			source,
			requires: this.requires,
			helpers: this.helpers,
			locals: this.locals,
			data: this.data,
			variables: this.variables,
			state: this.state,
			stateSchema: this.stateSchema,
			trace: this.traceEnabled,
			...(this.permissions ? { permissions: this.permissions } : {})
		};

		let response: ReplEvalResponse | null = null;
		let transportError: string | null = null;

		try {
			const res = await core.replEval(req);
			if (mySeq !== this.evalSeq) {
				return res;
			}
			response = res;
			this.lastResponse = res;

			if (res.success) {
				this.errorMessage = null;
				if (res.binding) {
					this.locals = {
						...this.locals,
						[res.binding.name]: res.binding.value
					};
				}
				if (res.helperAdded) {
					this.sessionHelpers[res.helperAdded] = source;
					this.helpers = mergeHelpers(this.workflowHelpers, this.sessionHelpers);
				}
				if (res.state && isRecord(res.state)) {
					this.state = { ...res.state };
				}
			} else {
				this.errorMessage = res.error || res.diagnostics?.[0]?.message || 'Evaluation failed.';
			}
			return res;
		} catch (err) {
			transportError = err instanceof Error && err.message ? err.message : String(err);
			if (mySeq !== this.evalSeq) {
				return null;
			}
			this.lastResponse = null;
			this.errorMessage = transportError;
			return null;
		} finally {
			if (mySeq === this.evalSeq) {
				const entry: ReplHistoryEntry = {
					id: `repl_${crypto.randomUUID().slice(0, 8)}`,
					source,
					timestamp: nowIso(),
					response,
					transportError
				};
				const next = [...this.history, entry];
				this.history =
					next.length > MAX_HISTORY_ENTRIES ? next.slice(next.length - MAX_HISTORY_ENTRIES) : next;
				this.evaluating = false;
			}
		}
	}

	async seedFromStep(opts: SeedFromStepOptions): Promise<ReplEvalResponse | null> {
		const mySeedSeq = ++this.seedSeq;
		const ctxRes = await buildReplStepContext(opts.lispSource, opts.nodeId);
		if (mySeedSeq !== this.seedSeq) return null;

		let flowGraph = opts.flowGraph;
		if (
			ctxRes.success &&
			opts.lispSource.trim() &&
			(!flowGraph ||
				flowGraph.edges.some((e) => (e.collapsedBindings?.length ?? 0) > 0) ||
				ctxRes.inScopeBindings.some(
					(b) => b.kind === 'binding' && !flowGraph!.nodes.some((n) => n.id === b.producerNodeId)
				))
		) {
			const fullProj = await projectLispFlowGraph(opts.lispSource, null, {
				includePureBindings: true,
				includeHelpers: false
			});
			if (mySeedSeq !== this.seedSeq) return null;
			if (fullProj.success) {
				flowGraph = fullProj.flowGraph;
			}
		}

		// Cancel any earlier in-flight evaluate() before applying seeded context
		// so stale completions cannot overwrite seeded locals/state even if expr is empty.
		this.evalSeq += 1;
		this.evaluating = false;
		this.lastResponse = null;
		this.errorMessage = null;

		if (ctxRes.success) {
			this.requires = ctxRes.requires.map((r) =>
				r.alias ? { namespace: r.namespace, alias: r.alias } : { namespace: r.namespace }
			);
			this.workflowHelpers = ctxRes.helpers.map((h) => h.trim()).filter(Boolean);
			this.helpers = mergeHelpers(this.workflowHelpers, this.sessionHelpers);
			this.stateSchema = mapStateSchema(ctxRes.stateSchema);
		} else if (flowGraph) {
			this.syncWorkflowContext(flowGraph);
		}

		const baseVars = flowGraph ? seedWorkflowVariables(flowGraph.config) : {};
		const ctxVars = ctxRes.success && isRecord(ctxRes.variables) ? ctxRes.variables : {};
		let nextVars: Record<string, unknown> = { ...baseVars, ...ctxVars };

		const sampleData = flowGraph ? seedWorkflowSampleData(flowGraph.config) : {};
		let nextData: unknown = sampleData;

		if (opts.runDetail?.inputs && isRecord(opts.runDetail.inputs)) {
			this.dataOverriddenByReplay = true;
			const inputs = opts.runDetail.inputs;
			if ('data' in inputs && isRecord(inputs.data)) {
				nextData = { ...sampleData, ...inputs.data };
			} else if ('data' in inputs && inputs.data !== undefined) {
				nextData = inputs.data;
			} else {
				nextData = { ...sampleData, ...inputs };
			}
			if ('variables' in inputs && isRecord(inputs.variables)) {
				nextVars = { ...nextVars, ...inputs.variables };
			}
		} else {
			this.dataOverriddenByReplay = false;
		}

		this.data = nextData;
		this.variables = nextVars;
		this.state =
			opts.runDetail?.state && isRecord(opts.runDetail.state) ? { ...opts.runDetail.state } : {};
		this.errorMessage = null;

		const nextLocals: Record<string, unknown> = {};
		const helpersMap = parseDefnHelpers(this.helpers);
		const evalData = isRecord(nextData) ? nextData : {};
		const evalRun = {
			id: opts.runDetail?.id ?? 'repl-preview',
			version: opts.runDetail?.version ?? 1
		};

		if (flowGraph && ctxRes.success) {
			const nodeById = new SvelteMap<string, FlowNode>();
			const nodeIndexById = new SvelteMap<string, number>();
			flowGraph.nodes.forEach((n, idx) => {
				nodeById.set(n.id, n);
				nodeIndexById.set(n.id, idx);
			});

			const findProducer = (producerNodeId: string, bindingName: string): FlowNode | undefined =>
				nodeById.get(producerNodeId) ??
				flowGraph.nodes.find((n) => (n.writes ?? []).includes(bindingName));

			const isPureBindingNode = (n: FlowNode | undefined): n is FlowNode =>
				Boolean(n && n.detail.kind === 'binding' && n.detail.isPure);

			const bindingEntries = ctxRes.inScopeBindings
				.filter((b) => b.kind === 'binding')
				.map((b) => {
					const producer = findProducer(b.producerNodeId, b.name);
					const order = producer
						? (nodeIndexById.get(producer.id) ?? Number.MAX_SAFE_INTEGER)
						: Number.MAX_SAFE_INTEGER;
					const spanStart = producer?.span.start ?? Number.MAX_SAFE_INTEGER;
					return { b, producer, order, spanStart };
				})
				.sort((a, c) => (a.order !== c.order ? a.order - c.order : a.spanStart - c.spanStart));

			type CachedResult =
				{ ok: true; value: unknown; destructured: Record<string, unknown> | null } | { ok: false };
			const cache = new SvelteMap<string, CachedResult>();

			const resolveEffectfulValue = async (
				producer: FlowNode,
				bindingName: string,
				bindingsSnapshot: Record<string, unknown>
			): Promise<{ found: true; value: unknown } | { found: false }> => {
				if (!opts.runSteps) return { found: false };
				if (!(producer.writes ?? []).includes(bindingName)) {
					return { found: false };
				}
				const step =
					lookupRunStep(opts.runSteps, producer.runtimeStepId, producer.altRuntimeStepIds) ??
					(!producer.runtimeStepId ? lookupRunStep(opts.runSteps, producer.id) : undefined);
				if (!step || step.outputs === null || step.outputs === undefined) {
					return { found: false };
				}
				const destructured = await extractEffectfulBindingValues(
					producer,
					step.outputs,
					opts.lispSource,
					{ data: evalData, variables: nextVars, run: evalRun, bindings: bindingsSnapshot }
				);
				if (destructured && Object.prototype.hasOwnProperty.call(destructured, bindingName)) {
					return { found: true, value: destructured[bindingName] };
				}
				if ((producer.writes?.length ?? 0) <= 1) {
					return { found: true, value: step.outputs };
				}
				if (isRecord(step.outputs)) {
					return {
						found: true,
						value: Object.prototype.hasOwnProperty.call(step.outputs, bindingName)
							? step.outputs[bindingName]
							: null
					};
				}
				if (Array.isArray(step.outputs)) {
					const idx = (producer.writes ?? []).indexOf(bindingName);
					return {
						found: true,
						value: idx >= 0 && idx < step.outputs.length ? step.outputs[idx] : null
					};
				}
				return { found: true, value: step.outputs };
			};

			const evalProducer = async (
				producer: FlowNode,
				visited: SvelteSet<string>
			): Promise<CachedResult> => {
				const existing = cache.get(producer.id);
				if (existing) return existing;
				if (visited.has(producer.id)) return { ok: false };
				if (!isPureBindingNode(producer) || producer.detail.kind !== 'binding') {
					return { ok: false };
				}

				visited.add(producer.id);
				const producerBindings: Record<string, unknown> = { ...nextLocals };
				for (const r of producer.reads ?? []) {
					if (r.kind !== 'binding') continue;
					let upstream = findProducer(r.producerNodeId, r.binding);
					if (upstream && !(upstream.writes ?? []).includes(r.binding)) {
						// Inner branch-attributed node (e.g. df-log-a inside a group of futures `res`):
						// walk enclosing containers first; otherwise preserve nextLocals or fall back
						// to the actual in-scope / flowGraph writer whose `writes` includes `r.binding`.
						let anc: FlowNode | undefined = upstream;
						let writer: FlowNode | undefined;
						while (anc?.parentId) {
							const parentNode = nodeById.get(anc.parentId);
							if (!parentNode) break;
							if ((parentNode.writes ?? []).includes(r.binding)) {
								writer = parentNode;
								break;
							}
							anc = parentNode;
						}
						if (!writer) {
							if (Object.prototype.hasOwnProperty.call(producerBindings, r.binding)) {
								continue;
							}
							const scopeEntry = bindingEntries.find(
								(e) => e.b.name === r.binding && (e.producer?.writes ?? []).includes(r.binding)
							);
							writer =
								scopeEntry?.producer ??
								flowGraph.nodes.find((n) => (n.writes ?? []).includes(r.binding));
						}
						upstream = writer;
					}
					if (!upstream || upstream.id === producer.id) continue;
					if (isPureBindingNode(upstream)) {
						const upRes = await evalProducer(upstream, visited);
						if (upRes.ok) {
							if (
								upRes.destructured &&
								Object.prototype.hasOwnProperty.call(upRes.destructured, r.binding)
							) {
								producerBindings[r.binding] = upRes.destructured[r.binding];
							} else {
								producerBindings[r.binding] = await extractBindingPreviewValue(
									upstream,
									r.binding,
									upRes.value,
									opts.lispSource,
									{ data: evalData, variables: nextVars, run: evalRun, bindings: producerBindings }
								);
							}
						}
					} else {
						const effRes = await resolveEffectfulValue(upstream, r.binding, producerBindings);
						if (effRes.found) {
							producerBindings[r.binding] = effRes.value;
						}
					}
				}

				let cached: CachedResult = { ok: false };
				try {
					const expandedExpr = expandDefnHelperCalls(producer.detail.exprSource, helpersMap);
					const evalPrev = await evaluateLispExpression(expandedExpr, {
						data: evalData,
						variables: nextVars,
						run: evalRun,
						bindings: producerBindings
					});
					if (evalPrev.success) {
						const destructured = await extractBindingPreviewValues(
							producer,
							evalPrev.value,
							opts.lispSource,
							{ data: evalData, variables: nextVars, run: evalRun, bindings: producerBindings }
						);
						cached = { ok: true, value: evalPrev.value, destructured };
					}
				} catch {
					cached = { ok: false };
				}

				visited.delete(producer.id);
				cache.set(producer.id, cached);
				return cached;
			};

			for (const { b, producer } of bindingEntries) {
				if (!producer) continue;
				if (isPureBindingNode(producer)) {
					const cached = await evalProducer(producer, new SvelteSet<string>());
					if (mySeedSeq !== this.seedSeq) return null;
					if (cached.ok) {
						if (
							cached.destructured &&
							Object.prototype.hasOwnProperty.call(cached.destructured, b.name)
						) {
							nextLocals[b.name] = cached.destructured[b.name];
						} else {
							nextLocals[b.name] = await extractBindingPreviewValue(
								producer,
								b.name,
								cached.value,
								opts.lispSource,
								{ data: evalData, variables: nextVars, run: evalRun, bindings: nextLocals }
							);
						}
					}
				} else {
					const effRes = await resolveEffectfulValue(producer, b.name, nextLocals);
					if (mySeedSeq !== this.seedSeq) return null;
					if (effRes.found) {
						nextLocals[b.name] = effRes.value;
					}
				}
			}
		}

		if (mySeedSeq !== this.seedSeq) return null;
		this.locals = nextLocals;

		const targetNode = flowGraph?.nodes.find((n) => n.id === opts.nodeId) ?? null;
		const expr =
			ctxRes.success && ctxRes.expression?.trim()
				? ctxRes.expression.trim()
				: (targetNode?.sourceSnippet?.trim() ?? '');
		this.input = expr;
		this.open = true;

		if (!expr) {
			return null;
		}
		return await this.evaluate(expr);
	}

	reset(flowGraph: FlowGraphView | null = null): void {
		this.evalSeq += 1;
		this.seedSeq += 1;
		this.evaluating = false;
		this.locals = {};
		this.state = {};
		this.lastResponse = null;
		this.errorMessage = null;
		this.history = [];
		this.sessionHelpers = {};
		this.dataOverriddenByReplay = false;
		this.permissions = null;
		this.syncWorkflowContext(flowGraph);
	}
}
