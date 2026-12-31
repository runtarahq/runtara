import {
	startCompletion,
	type Completion,
	type CompletionContext,
	type CompletionResult
} from '@codemirror/autocomplete';
import type { EditorView } from '@codemirror/view';
import { core } from '#lib/api/client.js';
import type {
	AgentCapabilitiesPage,
	CapabilitySearchResponse,
	CapabilitySummary,
	CatalogAgentSummary
} from '#lib/api/types.js';
import type { EffectType, FlowGraphView, ScopeInfo } from '../types';
import {
	formatBindingOrigin,
	formatEffectType,
	resolveEffectTypePath
} from '../horizon/horizon-words';

const WF_STDLIB_COMPLETIONS: Completion[] = [
	{
		label: 'wf/log',
		type: 'function',
		detail: 'stdlib',
		info: 'Emit a structured workflow log entry: ^{:id "log-1"} (wf/log :info "message")'
	},
	{
		label: 'wf/delay',
		type: 'function',
		detail: 'stdlib',
		info: 'Durable sleep for duration in ms: ^{:id "delay-1"} (wf/delay 1000)'
	},
	{
		label: 'wf/set-state',
		type: 'function',
		detail: 'stdlib',
		info: 'Persist workflow state values: ^{:id "set-state"} (wf/set-state {:stage "done"})'
	},
	{
		label: 'wf/get-state',
		type: 'function',
		detail: 'stdlib',
		info: 'Read current workflow state: ^{:id "get-state"} (wf/get-state {})'
	},
	{
		label: 'wf/wait-for-signal',
		type: 'function',
		detail: 'stdlib',
		info: 'Pause and wait for an external signal or human decision'
	},
	{
		label: 'wf/wait-for-instances',
		type: 'function',
		detail: 'stdlib',
		info: 'Wait for child workflow instances to finish'
	},
	{
		label: 'wf/now',
		type: 'function',
		detail: 'stdlib',
		info: 'Recorded current epoch ms (replayed on resume): (wf/now)'
	},
	{
		label: 'wf/rand',
		type: 'function',
		detail: 'stdlib',
		info: 'Recorded random double in [0, 1) (replayed on resume): (wf/rand)'
	},
	{
		label: 'wf/rand-int',
		type: 'function',
		detail: 'stdlib',
		info: 'Recorded random integer in [0, n) (replayed on resume): (wf/rand-int 100)'
	},
	{
		label: 'wf/random-uuid',
		type: 'function',
		detail: 'stdlib',
		info: 'Recorded v4 UUID string (replayed on resume): (wf/random-uuid)'
	},
	{
		label: 'future',
		type: 'keyword',
		detail: 'control',
		info: 'Start a step alongside the next ones: (let [a (future ...) b (future ...)] {:a @a :b @b})'
	},
	{
		label: '@',
		type: 'keyword',
		detail: 'control',
		info: "Read a future's value, waiting for it: @a"
	},
	{
		label: 'mapv',
		type: 'function',
		detail: 'control',
		info: 'Run a step for each item, one by one: (mapv (fn [item] ...) items)'
	},
	{
		label: 'pmap',
		type: 'function',
		detail: 'control',
		info: 'Run a step for each item at the same time: ^{:parallelism 4} (pmap (fn [item] ...) items)'
	},
	{
		label: 'map-indexed',
		type: 'function',
		detail: 'control',
		info: 'Run a step for each item with its position: (map-indexed (fn [idx item] ...) items)'
	},
	{
		label: 'loop',
		type: 'keyword',
		detail: 'control',
		info: 'Repeat steps, carrying values round: (loop [prev nil idx 0] (if ... (recur ... (inc idx)) prev))'
	},
	{
		label: 'recur',
		type: 'keyword',
		detail: 'control',
		info: "Start the loop's next round with new values"
	},
	{
		label: 'try',
		type: 'function',
		detail: 'control',
		info: 'Catch a failed step: (try (fn [] ...) (fn [err] ...))'
	},
	{
		label: 'fail',
		type: 'function',
		detail: 'control',
		info: 'Fail the workflow with a structured error: (fail {:code ... :message ...})'
	}
];

const STR_STDLIB_COMPLETIONS: Completion[] = [
	{ label: 'str/trim', type: 'function', detail: 'runtara.string' },
	{ label: 'str/lower-case', type: 'function', detail: 'runtara.string' },
	{ label: 'str/upper-case', type: 'function', detail: 'runtara.string' },
	{ label: 'str/blank?', type: 'function', detail: 'runtara.string' },
	{ label: 'str/join', type: 'function', detail: 'runtara.string' },
	{ label: 'str/starts-with?', type: 'function', detail: 'runtara.string' },
	{ label: 'str/ends-with?', type: 'function', detail: 'runtara.string' },
	{ label: 'str/includes?', type: 'function', detail: 'runtara.string' },
	{ label: 'str/split', type: 'function', detail: 'runtara.string' },
	{ label: 'str/replace', type: 'function', detail: 'runtara.string' },
	{
		label: 'str/chars',
		type: 'function',
		detail: 'runtara.string',
		info: '(str/chars s) — vector of single-character strings'
	},
	{ label: 'math/round', type: 'function', detail: 'runtara.math' },
	{ label: 'math/floor', type: 'function', detail: 'runtara.math' },
	{ label: 'math/ceil', type: 'function', detail: 'runtara.math' },
	{ label: 'math/pow', type: 'function', detail: 'runtara.math' },
	{ label: 'math/sqrt', type: 'function', detail: 'runtara.math' },
	{ label: 'time/parse', type: 'function', detail: 'runtara.time' },
	{ label: 'time/format-iso', type: 'function', detail: 'runtara.time' },
	{ label: 'time/format', type: 'function', detail: 'runtara.time' },
	{ label: 'time/plus', type: 'function', detail: 'runtara.time' },
	{ label: 'time/between', type: 'function', detail: 'runtara.time' },
	{ label: 'time/round', type: 'function', detail: 'runtara.time' },
	{ label: 'time/field', type: 'function', detail: 'runtara.time' }
];

const BUILTIN_SCOPE_COMPLETIONS: Completion[] = [
	{ label: 'data', type: 'variable', detail: 'workflow input' },
	{ label: 'variables', type: 'variable', detail: 'workflow variables' },
	{ label: 'run', type: 'variable', detail: 'run metadata' },
	{ label: 'let', type: 'keyword', detail: 'binding form' },
	{ label: 'if', type: 'keyword', detail: 'branch form' },
	{ label: 'when', type: 'keyword', detail: 'branch form', info: '(when cond body...)' },
	{ label: 'when-not', type: 'keyword', detail: 'branch form', info: '(when-not cond body...)' },
	{ label: 'if-not', type: 'keyword', detail: 'branch form', info: '(if-not cond then else?)' },
	{
		label: 'if-let',
		type: 'keyword',
		detail: 'binding branch',
		info: '(if-let [x expr] then else?)'
	},
	{
		label: 'when-let',
		type: 'keyword',
		detail: 'binding branch',
		info: '(when-let [x expr] body...)'
	},
	{ label: 'cond', type: 'keyword', detail: 'multi-branch form' },
	{ label: 'case', type: 'keyword', detail: 'match branch form' },
	{ label: 'do', type: 'keyword', detail: 'sequence form' },
	{ label: 'fn', type: 'keyword', detail: 'lambda form' }
];

export interface ClojureCompletionContextData {
	flowGraph: FlowGraphView | null;
	scope?: ScopeInfo | null;
}

/** Where app actions come from: the catalog's search and one app's list (summaries only). */
export interface CapabilityLookup {
	search: (q: string) => Promise<CapabilitySearchResponse>;
	agentCapabilities: (agentId: string, q: string) => Promise<AgentCapabilitiesPage>;
}

/** Apps per search, actions per app: a completion list, not a catalog. */
export const COMPLETION_APPS = 8;
export const COMPLETION_ACTIONS_PER_APP = 5;
export const COMPLETION_ACTIONS = 50;
/** Wait this long after the last key before asking the server. */
export const COMPLETION_DEBOUNCE_MS = 150;

export const catalogLookup: CapabilityLookup = {
	search: (q) =>
		core.searchCapabilities({ q, limit: COMPLETION_APPS, perAgent: COMPLETION_ACTIONS_PER_APP }),
	agentCapabilities: (agentId, q) =>
		core.agentCapabilities(agentId, { q: q || undefined, limit: COMPLETION_ACTIONS })
};

/** Namespaces of the language's own, never an app's. */
const OWN_NAMESPACES = new Set(['wf', 'str', 'math', 'time']);

export function collectClojureCompletions(data: ClojureCompletionContextData): Completion[] {
	const seen = new Set<string>();
	const options: Completion[] = [];

	const pushUnique = (item: Completion) => {
		if (seen.has(item.label)) return;
		seen.add(item.label);
		options.push(item);
	};

	const scope = data.scope;

	for (const item of WF_STDLIB_COMPLETIONS) {
		if (scope?.mustBePure && item.label.startsWith('wf/')) continue;
		pushUnique(item);
	}
	for (const item of STR_STDLIB_COMPLETIONS) pushUnique(item);
	for (const item of BUILTIN_SCOPE_COMPLETIONS) pushUnique(item);

	if (scope) {
		if (scope.inLoop) {
			pushUnique({
				label: 'recur',
				type: 'keyword',
				detail: 'loop recur',
				boost: 2
			});
		}
		for (const binding of scope.bindings) {
			if (!binding.name || binding.name === '_') continue;
			pushUnique({
				label: binding.name,
				type: 'variable',
				detail: formatEffectType(binding.type),
				info: formatBindingOrigin(binding.origin),
				boost: 1
			});
		}
		for (const [varName, varType] of Object.entries(scope.variables ?? {})) {
			pushUnique({
				label: `:${varName}`,
				type: 'keyword',
				detail: `:variables (${formatEffectType(varType)})`
			});
		}
		for (const helper of scope.helpers ?? []) {
			pushUnique({
				label: helper.name,
				type: 'function',
				detail: `${helper.arity} arg${helper.arity === 1 ? '' : 's'}`,
				info: 'defn- workflow helper'
			});
		}
	} else if (data.flowGraph) {
		for (const node of data.flowGraph.nodes) {
			for (const binding of node.writes ?? []) {
				if (binding && binding !== '_') {
					pushUnique({
						label: binding,
						type: 'variable',
						detail: node.kind === 'Binding' ? 'pure binding' : `${node.kind} output`
					});
				}
			}
		}

		for (const helper of data.flowGraph.helpers ?? []) {
			pushUnique({
				label: helper.name,
				type: 'function',
				detail: `(${(helper.params ?? []).join(' ')})`,
				info: 'defn- workflow helper'
			});
		}
	}

	if (data.flowGraph) {
		const config = data.flowGraph.config;
		for (const key of Object.keys(config.inputs ?? {})) {
			pushUnique({ label: `:${key}`, type: 'keyword', detail: ':inputs' });
		}
		for (const key of Object.keys(config.outputs ?? {})) {
			pushUnique({ label: `:${key}`, type: 'keyword', detail: ':outputs' });
		}
		for (const key of Object.keys(config.state ?? {})) {
			pushUnique({ label: `:${key}`, type: 'keyword', detail: ':state' });
		}
		for (const key of Object.keys(config.variables ?? {})) {
			pushUnique({ label: `:${key}`, type: 'keyword', detail: ':variables' });
		}
	}

	return options;
}

/**
 * Extract typed field-keyword completions when the cursor is typing a keyword key against a
 * known in-scope binding, e.g. `(get order :`, `(get-in order [:customer :`, or `(:` before
 * `order)` on the same line.
 */
export function collectScopedFieldCompletions(
	lineBefore: string,
	lineAfter: string,
	scope: ScopeInfo | null | undefined
): Completion[] {
	if (!scope) return [];
	const bindingMap = new Map<string, EffectType>();
	for (const b of scope.bindings) {
		bindingMap.set(b.name, b.type);
	}

	let targetType: EffectType | null = null;
	// Pattern 1: `(get-in <binding> [:k1 :k2 :<prefix>`
	const getInMatch = /\(\s*get-in\s+([a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*)\s+\[([^\]]*)$/.exec(
		lineBefore
	);
	if (getInMatch) {
		const root = bindingMap.get(getInMatch[1]);
		if (root) {
			const keys: string[] = [];
			const segRe = /:([a-zA-Z0-9_-]+)/g;
			const prefixPart = getInMatch[2].replace(/:[a-zA-Z0-9_-]*$/, '');
			let m: RegExpExecArray | null;
			while ((m = segRe.exec(prefixPart)) !== null) keys.push(m[1]);
			targetType = resolveEffectTypePath(root, keys);
		}
	}

	// Pattern 2: `(get <binding> :<prefix>`
	if (!targetType) {
		const getMatch = /\(\s*get\s+([a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*)\s+:[a-zA-Z0-9_-]*$/.exec(
			lineBefore
		);
		if (getMatch) {
			targetType = bindingMap.get(getMatch[1]) ?? null;
		}
	}

	// Pattern 3: `(:<prefix> <binding>)` where `<binding>` is already written right after cursor
	if (!targetType && /\(\s*:[a-zA-Z0-9_-]*$/.test(lineBefore)) {
		const afterTarget = /^\s+([a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*)\b/.exec(lineAfter);
		if (afterTarget) {
			targetType = bindingMap.get(afterTarget[1]) ?? null;
		}
	}

	// Pattern 4: inside `(:<prefix> (:k1 <binding>))`
	if (!targetType && /\(\s*:[a-zA-Z0-9_-]*$/.test(lineBefore)) {
		const nestedAfter =
			/^\s+\(\s*:([a-zA-Z0-9_-]+)\s+([a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*)\s*\)/.exec(lineAfter);
		if (nestedAfter) {
			const root = bindingMap.get(nestedAfter[2]);
			if (root) targetType = resolveEffectTypePath(root, [nestedAfter[1]]);
		}
	}

	if (!targetType || targetType.type !== 'object' || !targetType.fields) return [];
	return Object.entries(targetType.fields).map(([fieldName, fieldType]) => ({
		label: `:${fieldName}`,
		type: 'property',
		detail: formatEffectType(fieldType),
		boost: 4
	}));
}

/**
 * Suggest allowed string enum values inside `(= (:field binding) "` or `(not= (:field binding) "`.
 */
export function collectScopedEnumCompletions(
	lineBefore: string,
	scope: ScopeInfo | null | undefined
): Completion[] {
	if (!scope) return [];
	const eqMatch =
		/\(\s*(?:=|not=)\s+\(\s*:([a-zA-Z0-9_-]+)\s+([a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*)\s*\)\s+"([^"]*)$/.exec(
			lineBefore
		);
	if (!eqMatch) return [];
	const binding = scope.bindings.find((b) => b.name === eqMatch[2]);
	const fieldType = resolveEffectTypePath(binding?.type, [eqMatch[1]]);
	if (!fieldType || fieldType.type !== 'string' || !fieldType.enumValues?.length) return [];
	return fieldType.enumValues.map((val) => ({
		label: val,
		type: 'enum',
		detail: `allowed :${eqMatch[1]} value`,
		boost: 5
	}));
}

/** The alias each required namespace is called by in this workflow. */
function aliasesOf(flowGraph: FlowGraphView | null): Map<string, string> {
	const aliasByNamespace = new Map<string, string>();
	for (const req of flowGraph?.config.requires ?? []) {
		if (req.alias) aliasByNamespace.set(req.namespace, req.alias);
	}
	return aliasByNamespace;
}

function actionCompletion(
	alias: string,
	agent: CatalogAgentSummary,
	cap: CapabilitySummary
): Completion {
	return {
		label: `${alias}/${cap.id}`,
		type: 'function',
		detail: cap.displayName || cap.name || agent.name,
		info: cap.description ?? undefined
	};
}

/**
 * App actions for `token`: with `alias/…` that app's actions matching what follows the slash
 * (its list); otherwise the catalog's search, a few actions per app, and for an app with more,
 * an entry that completes `alias/` and lists that app's actions.
 */
export async function appCompletions(
	token: string,
	flowGraph: FlowGraphView | null,
	lookup: CapabilityLookup = catalogLookup
): Promise<Completion[]> {
	const aliases = aliasesOf(flowGraph);
	const slash = token.indexOf('/');
	if (slash > 0) {
		const ns = token.slice(0, slash);
		if (OWN_NAMESPACES.has(ns)) return [];
		const agentId = [...aliases.entries()].find(([, alias]) => alias === ns)?.[0] ?? ns;
		if (agentId.startsWith('runtara.') || agentId.startsWith('workflow.')) return [];
		const page = await lookup.agentCapabilities(agentId, token.slice(slash + 1));
		return page.capabilities.map((cap) => actionCompletion(ns, page.agent, cap));
	}
	if (token.length < 2 || token.startsWith(':')) return [];
	const found = await lookup.search(token);
	const options: Completion[] = [];
	for (const group of found.groups) {
		const alias = aliases.get(group.agent.id) ?? group.agent.id;
		for (const cap of group.capabilities) options.push(actionCompletion(alias, group.agent, cap));
		if (group.nextCursor) {
			options.push({
				label: `${alias}/`,
				displayLabel: `More from ${group.agent.name || group.agent.id}…`,
				type: 'namespace',
				detail: `${group.agent.capabilityCount} actions`,
				boost: -1,
				apply: (view: EditorView, _completion: Completion, from: number, to: number) => {
					view.dispatch({
						changes: { from, to, insert: `${alias}/` },
						selection: { anchor: from + alias.length + 1 }
					});
					startCompletion(view);
				}
			});
		}
	}
	return options;
}

/** Whether the end of `before` (a line up to the cursor) is inside a comment or a string. */
export function inCommentOrString(before: string): boolean {
	let inString = false;
	for (let i = 0; i < before.length; i++) {
		const ch = before[i];
		if (inString) {
			if (ch === '\\') i++;
			else if (ch === '"') inString = false;
		} else if (ch === '"') inString = true;
		else if (ch === ';') return true;
	}
	return inString;
}

/** Whether `token` may be an app action: `alias/…` of no namespace of the language's, or a word. */
function wantsApps(token: string): boolean {
	const slash = token.indexOf('/');
	if (slash > 0) return !OWN_NAMESPACES.has(token.slice(0, slash));
	return slash < 0 && token.length >= 2 && !token.startsWith(':');
}

function wait(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * The code pane's completions: the language's words and the workflow's names at once, app
 * actions from the catalog as the author types (debounced; a newer keystroke drops the answer).
 */
export function buildClojureCompletionSource(
	getContextData: () => ClojureCompletionContextData,
	lookup: CapabilityLookup = catalogLookup,
	debounceMs = COMPLETION_DEBOUNCE_MS
): (context: CompletionContext) => Promise<CompletionResult | null> {
	return async (context: CompletionContext): Promise<CompletionResult | null> => {
		const line = context.state.doc.lineAt(context.pos);
		const lineBefore = line.text.slice(0, context.pos - line.from);
		const lineAfter = line.text.slice(context.pos - line.from);
		const data = getContextData();

		// Inside a string literal: offer enum literal completions for `(= (:field binding) "...")`.
		if (inCommentOrString(lineBefore)) {
			const enumOpts = collectScopedEnumCompletions(lineBefore, data.scope);
			if (enumOpts.length === 0) return null;
			const strMatch = context.matchBefore(/[a-zA-Z0-9_.-]*/);
			return { from: strMatch ? strMatch.from : context.pos, options: enumOpts };
		}

		const match = context.matchBefore(/[:a-zA-Z_*+!?'<>=/-][a-zA-Z0-9_*+!?'<>=$/.-]*/);
		if (!match && !context.explicit) return null;
		const from = match ? match.from : context.pos;

		const scopedFields = collectScopedFieldCompletions(lineBefore, lineAfter, data.scope);
		const options = collectClojureCompletions(data);
		const token = match?.text ?? '';
		let apps: Completion[] = [];
		if (wantsApps(token) && !data.scope?.mustBePure) {
			if (debounceMs > 0) await wait(debounceMs);
			if (context.aborted) return null;
			apps = await appCompletions(token, data.flowGraph, lookup).catch(() => []);
			if (context.aborted) return null;
		}
		const merged: Completion[] = [...scopedFields];
		const seen = new Set(merged.map((c) => c.label));
		for (const item of [...options, ...apps]) {
			if (!seen.has(item.label)) {
				seen.add(item.label);
				merged.push(item);
			}
		}
		if (merged.length === 0) return null;
		return { from, options: merged };
	};
}
