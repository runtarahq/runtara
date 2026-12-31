<script module lang="ts">
	import type { RunPermissionScopePart, RunPermissionScopeRule } from '#lib/api/types.js';
	import type { SpaceTree } from '#lib/domain/tree.js';

	function extractStringArray(block: string, key: string): string[] {
		const re = new RegExp(`:${key}\\s+\\[([^\\]]*)\\]`);
		const m = re.exec(block);
		if (!m) return [];
		const out: string[] = [];
		const strRe = /"((?:[^"\\]|\\.)*)"/g;
		let sm: RegExpExecArray | null;
		while ((sm = strRe.exec(m[1])) !== null) {
			out.push(sm[1].replace(/\\"/g, '"').replace(/\\\\/g, '\\'));
		}
		return out;
	}

	function extractBalancedMap(src: string, key: string): string | null {
		const idx = src.search(new RegExp(`:${key}\\s*\\{`));
		if (idx < 0) return null;
		const start = src.indexOf('{', idx);
		if (start < 0) return null;
		let depth = 0;
		let inStr = false;
		for (let i = start; i < src.length; i++) {
			const ch = src[i];
			if (inStr) {
				if (ch === '\\') i++;
				else if (ch === '"') inStr = false;
				continue;
			}
			if (ch === '"') inStr = true;
			else if (ch === '{') depth++;
			else if (ch === '}') {
				depth--;
				if (depth === 0) return src.slice(start, i + 1);
			}
		}
		return null;
	}

	function resolveSpaceRefs(tokens: string[], tree: SpaceTree | null | undefined): string[] {
		if (!tree || tokens.length === 0) return tokens;
		return tokens.map((tok) => {
			if (tree.get(tok)) return tok;
			const match = tree.spaces.find((s) => s.slug === tok || s.name === tok);
			return match ? match.id : tok;
		});
	}

	function encodeSpaceRefs(ids: string[], tree: SpaceTree | null | undefined): string[] {
		if (!tree || ids.length === 0) return ids;
		return ids.map((id) => {
			const sp = tree.get(id);
			return sp?.slug || id;
		});
	}

	/** Parses a Clojure scope map literal (`{:allow {:tags ["ai-tool"]}}`), or returns null if it's an expression. */
	export function parseScopeRuleLiteral(
		raw: string,
		tree?: SpaceTree | null
	): RunPermissionScopeRule | null {
		const trimmed = raw.trim();
		if (!trimmed) return {};
		if (!trimmed.startsWith('{') || !trimmed.endsWith('}')) return null;

		const rule: RunPermissionScopeRule = {};
		const allowBlock = extractBalancedMap(trimmed, 'allow');
		const denyBlock = extractBalancedMap(trimmed, 'deny');
		if (!allowBlock && !denyBlock) {
			return trimmed === '{}' ? {} : null;
		}
		if (allowBlock) {
			const part: RunPermissionScopePart = {};
			const spaces = resolveSpaceRefs(extractStringArray(allowBlock, 'spaces'), tree);
			const tags = resolveSpaceRefs(extractStringArray(allowBlock, 'tags'), tree);
			const ids = extractStringArray(allowBlock, 'ids');
			if (spaces.length) part.spaces = spaces;
			if (tags.length) part.tags = tags;
			if (ids.length) part.ids = ids;
			if (Object.keys(part).length) rule.allow = part;
		}
		if (denyBlock) {
			const part: RunPermissionScopePart = {};
			const spaces = resolveSpaceRefs(extractStringArray(denyBlock, 'spaces'), tree);
			const tags = resolveSpaceRefs(extractStringArray(denyBlock, 'tags'), tree);
			const ids = extractStringArray(denyBlock, 'ids');
			if (spaces.length) part.spaces = spaces;
			if (tags.length) part.tags = tags;
			if (ids.length) part.ids = ids;
			if (Object.keys(part).length) rule.deny = part;
		}
		return rule;
	}

	function serializeScopePart(
		part: RunPermissionScopePart | undefined,
		tree?: SpaceTree | null
	): string {
		if (!part) return '';
		const parts: string[] = [];
		if (part.spaces?.length) {
			const spaces = encodeSpaceRefs(part.spaces, tree);
			parts.push(`:spaces [${spaces.map((s) => JSON.stringify(s)).join(' ')}]`);
		}
		if (part.tags?.length) {
			const tags = encodeSpaceRefs(part.tags, tree);
			parts.push(`:tags [${tags.map((s) => JSON.stringify(s)).join(' ')}]`);
		}
		if (part.ids?.length) {
			parts.push(`:ids [${part.ids.map((s) => JSON.stringify(s)).join(' ')}]`);
		}
		return parts.length ? `{${parts.join(' ')}}` : '';
	}

	export function serializeScopeRuleLiteral(
		rule: RunPermissionScopeRule,
		tree?: SpaceTree | null
	): string {
		const parts: string[] = [];
		const allow = serializeScopePart(rule.allow, tree);
		const deny = serializeScopePart(rule.deny, tree);
		if (allow) parts.push(`:allow ${allow}`);
		if (deny) parts.push(`:deny ${deny}`);
		return parts.length ? `{${parts.join(' ')}}` : '';
	}

	export function structuredExprWarning(raw: string): string | null {
		const t = raw.trim();
		if (!t) return null;
		// Check strict JSON when it looks like JSON (`{"...` or `[{"...` or `["...`)
		if (/^(?:\{\s*"|\[\s*(?:\{\s*"|"))/.test(t) && !/:[a-zA-Z_]/.test(t)) {
			try {
				JSON.parse(t);
				return null;
			} catch {
				return 'Invalid JSON syntax.';
			}
		}
		// Balanced delimiters & quotes for Clojure expressions / maps / vectors
		const stack: string[] = [];
		let inStr = false;
		for (let i = 0; i < t.length; i++) {
			const ch = t[i];
			if (inStr) {
				if (ch === '\\') i++;
				else if (ch === '"') inStr = false;
				continue;
			}
			if (ch === ';') {
				while (i < t.length && t[i] !== '\n') i++;
				continue;
			}
			if (ch === '"') inStr = true;
			else if (ch === '(' || ch === '[' || ch === '{') stack.push(ch);
			else if (ch === ')' || ch === ']' || ch === '}') {
				const expected = ch === ')' ? '(' : ch === ']' ? '[' : '{';
				if (stack.pop() !== expected) {
					return 'Check brackets and quotes — expression has mismatched delimiters.';
				}
			}
		}
		if (inStr) return 'Unclosed quote in expression.';
		if (stack.length > 0) return 'Unclosed bracket or parenthesis in expression.';
		return null;
	}
</script>

<script lang="ts">
	// Panel sections for an app step: which app and action, the connection it uses, its values
	// in, and what to do if it fails. Edits apply as they are made.
	import { onDestroy, untrack, type Snippet } from 'svelte';
	import { core } from '#lib/api/client.js';
	import { hasTree, spaceTree } from '#lib/app/app.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { providerForConnectionType } from '#lib/domain/llm-models.js';
	import { stepIdProblem } from '#lib/domain/step-id.js';
	import type {
		CapabilitySummary,
		CatalogAgentSummary,
		ConnectionSummary,
		ConnectionType
	} from '#lib/api/types.js';
	import ScopeRuleEditor from '#lib/run/ScopeRuleEditor.svelte';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import { capabilityInfo, loadCapabilities } from '../catalog';
	import { diagnosticFieldName, diagnosticHeadline, quickFixFor } from '../diagnostic-words';
	import type {
		DiagnosticView,
		FlowGraphView,
		FlowNode,
		ScopeInfo,
		UiEdit,
		WasmCapabilityField,
		WasmCapabilityInfo
	} from '../types';
	import { getCapabilitySchemaFromWasm } from '../wasm';
	import ConnectionPicker from './ConnectionPicker.svelte';
	import { stepConnectionChoice } from './connection-match';
	import IfItFails from './IfItFails.svelte';
	import KeyValueEditor from './KeyValueEditor.svelte';
	import ModelPicker from './ModelPicker.svelte';
	import PanelMore from './PanelMore.svelte';
	import PanelSection from './PanelSection.svelte';
	import PanelSwitch from './PanelSwitch.svelte';
	import TestCapabilityDialog from './TestCapabilityDialog.svelte';
	import {
		type KvEntry,
		buildExpressionSuggestions,
		normalizeStringInputExpr,
		toPatchNumber,
		toPatchString
	} from './inspector-helpers';
	import {
		AREA_CLASS,
		CODE_AREA_CLASS,
		CODE_FIELD_CLASS,
		DURABLE_CHOICES,
		FIELD_CLASS,
		HINT_CLASS,
		LABEL_CLASS,
		actionWords,
		connectionTypesWords,
		createAutoApply,
		dataTypeWords,
		editHasChanges,
		fieldWords,
		literalText,
		sameRecord,
		textLiteral
	} from './panel-words';

	let {
		node,
		flowGraph,
		diagnostics = [],
		scope = null,
		readonly = false,
		onApplyEdit,
		onApplyQuickFix,
		onTestStep,
		scopeEditor,
		next,
		more
	}: {
		node: FlowNode;
		flowGraph: FlowGraphView;
		diagnostics?: DiagnosticView[];
		scope?: ScopeInfo | null;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		onApplyQuickFix?: (diag: DiagnosticView) => void;
		onTestStep?: (ctx: {
			agentId: string;
			capabilityId: string;
			connection: string;
			inputs: Record<string, string>;
		}) => void;
		scopeEditor?: Snippet<
			[
				{
					value: string;
					readonly: boolean;
					onchange: (next: string) => void;
					oncommit: () => void;
				}
			]
		>;
		next?: Snippet;
		more?: Snippet;
	} = $props();

	const detail = $derived(node.detail.kind === 'agent' ? node.detail : null);

	/** Apps and the chosen app's actions: the catalog's summaries, a page at a time. */
	let apps = $state.raw<CatalogAgentSummary[]>([]);
	let appsCursor = $state<string | null>(null);
	let actions = $state.raw<CapabilitySummary[]>([]);
	let actionsFor = $state('');
	let actionsCursor = $state<string | null>(null);
	/** The chosen action's schema, loaded into the validator when first needed. */
	let selectedCapability = $state.raw<WasmCapabilityInfo | null>(null);
	/** `agent/capability` the loaded schema is of. */
	let selectedKey = $state('');
	let connections = $state<ConnectionSummary[]>([]);
	let knownConnectionTypes = $state.raw<ConnectionType[]>([]);

	let idDraft = $state('');
	/** A changed reference that can't be a step id: said under the field, never applied. */
	const idProblem = $derived(
		idDraft.trim() && idDraft.trim() !== node.id ? stepIdProblem(idDraft.trim()) : null
	);
	let agentIdDraft = $state('');
	let capabilityIdDraft = $state('');
	let connectionDraft = $state('');
	let schemaInputsDraft = $state<Record<string, string>>({});
	let extraInputsDraft = $state<KvEntry[]>([]);
	let timeoutMsDraft = $state('');
	let maxRetriesDraft = $state('');
	let retryDelayMsDraft = $state('');
	let durableDraft = $state<'inherit' | 'true' | 'false'>('inherit');
	let breakpointDraft = $state(false);
	let errorMsg = $state<string | null>(null);
	let lastNodeId = '';
	let lastNodeKey = '';
	let lastCatalogLoaded = false;
	let dirty = false;
	let lastAppliedSig = '';

	/** Per-field code mode override (lets users drop back to raw Clojure expressions). */
	let codeModeFields = $state<Record<string, boolean>>({});
	/** Expanded multiline editor modal for long prompts / schemas. */
	let expandedField = $state<{
		name: string;
		title: string;
		isCode: boolean;
		placeholder?: string;
	} | null>(null);
	let testDialogOpen = $state(false);
	const canTestStep = $derived(Boolean(onTestStep) || can('workflow:execute'));

	function parseDraftTestValue(raw: string): unknown {
		const t = raw.trim();
		if (!t) return undefined;
		const lit = literalText(t);
		if (lit !== null) return lit;
		if (t === 'true') return true;
		if (t === 'false') return false;
		if (/^-?\d+(?:\.\d+)?$/.test(t)) {
			const num = Number(t);
			if (Number.isFinite(num)) return num;
		}
		if ((t.startsWith('{') && t.endsWith('}')) || (t.startsWith('[') && t.endsWith(']'))) {
			try {
				return JSON.parse(t);
			} catch {
				return undefined;
			}
		}
		return undefined;
	}

	function buildInitialTestInputs(): Record<string, unknown> {
		const out: Record<string, unknown> = {};
		for (const [k, v] of Object.entries(schemaInputsDraft)) {
			const parsed = parseDraftTestValue(v);
			if (parsed !== undefined) out[k] = parsed;
		}
		for (const entry of extraInputsDraft) {
			const k = entry.key.trim();
			if (!k || k in out) continue;
			const parsed = parseDraftTestValue(entry.value);
			if (parsed !== undefined) out[k] = parsed;
		}
		return out;
	}

	function handleTestStepClick() {
		if (onTestStep) {
			onTestStep({
				agentId: agentIdDraft,
				capabilityId: capabilityIdDraft,
				connection: connectionDraft,
				inputs: { ...schemaInputsDraft }
			});
			return;
		}
		testDialogOpen = true;
	}

	const suggestions = $derived(buildExpressionSuggestions(flowGraph, node, scope));

	const fieldDiagnosticsByName = $derived.by(() => {
		const map: Record<string, DiagnosticView[]> = {};
		for (const d of diagnostics) {
			const fieldName = diagnosticFieldName(d);
			if (!fieldName) continue;
			(map[fieldName] ??= []).push(d);
		}
		return map;
	});

	function fieldDiagnosticsFor(fieldName: string): DiagnosticView[] {
		return fieldDiagnosticsByName[fieldName] ?? [];
	}

	/** The loaded schema when it is the chosen action's. */
	const currentCapability = $derived(
		selectedKey === `${agentIdDraft}/${capabilityIdDraft}` ? selectedCapability : null
	);
	/** The chosen action as the catalog lists it: its summary and the connections it takes. */
	const chosenAction = $derived(
		actionsFor === agentIdDraft ? (actions.find((c) => c.id === capabilityIdDraft) ?? null) : null
	);
	/** The chosen action as the server described it: its words for people (`summary`). */
	const answered = $derived(capabilityInfo(agentIdDraft, capabilityIdDraft));
	/** What the action does, for a person: its summary, else what AI agents read. */
	const actionHelp = $derived(
		chosenAction?.summary?.trim() ||
			answered?.summary?.trim() ||
			chosenAction?.description?.trim() ||
			currentCapability?.description?.trim() ||
			''
	);
	/** A field's help, for a person: its summary, else what AI agents read. */
	function fieldHelp(field: { name: string; summary?: string | null; description?: string }) {
		const summary = answered?.inputs.find((f) => f.name === field.name)?.summary;
		return summary?.trim() || field.summary?.trim() || field.description?.trim() || '';
	}
	/** The kinds of connection the action takes, by runtara's own names for them. */
	const connectionTypes = $derived(connectionTypesWords(chosenAction?.connectionTypes));
	/** The chosen app, when the loaded catalog pages have it. */
	const chosenApp = $derived(apps.find((a) => a.id === agentIdDraft) ?? null);
	/** Only the chosen app's connections: by its integrations, or its action's `connection:` tags. */
	const connectionChoice = $derived(
		stepConnectionChoice(connections, {
			integrationIds: chosenApp?.integrationIds,
			connectionTypes: chosenAction?.connectionTypes,
			types: knownConnectionTypes,
			appName: chosenApp?.name
		})
	);
	/** Resolved AI provider for the selected connection (if literal connection id). */
	const selectedAiProvider = $derived.by(() => {
		const connId = literalText(connectionDraft);
		if (!connId) return null;
		const conn = connections.find((c) => c.id === connId);
		if (!conn) return null;
		return providerForConnectionType(conn.app, knownConnectionTypes);
	});
	const isAiModelCapableStep = $derived(agentIdDraft === 'ai-tools' || selectedAiProvider !== null);
	const schemaFieldTypes = $derived(
		new Map((currentCapability?.inputs ?? []).map((f) => [f.name, f.type]))
	);
	const schemaFieldNames = $derived(new Set(schemaFieldTypes.keys()));
	/** The apps to choose from, the step's own first when the loaded pages do not have it. */
	const appChoices = $derived.by(() => {
		if (!agentIdDraft || apps.some((a) => a.id === agentIdDraft)) return apps;
		return [{ id: agentIdDraft, name: agentIdDraft } as CatalogAgentSummary, ...apps];
	});
	const actionChoices = $derived.by(() => {
		const list = actionsFor === agentIdDraft ? actions : [];
		if (!capabilityIdDraft || list.some((c) => c.id === capabilityIdDraft)) return list;
		return [{ id: capabilityIdDraft, name: capabilityIdDraft } as CapabilitySummary, ...list];
	});

	// Space & workflow options for ScopeRuleEditor when editing a `scope` input
	const tree = $derived(hasTree() ? spaceTree() : null);
	let scopeWorkflowItems = $state.raw<
		Array<{ id: string; name: string; spaceId: string; tags: string[] }>
	>([]);
	let loadedScopeWorkflows = false;
	const hasScopeInput = $derived(
		Boolean(currentCapability?.inputs.some((f) => f.name === 'scope'))
	);
	$effect(() => {
		if (!hasScopeInput || loadedScopeWorkflows) return;
		loadedScopeWorkflows = true;
		void core
			.workflows({ size: 100 })
			.then((res) => {
				scopeWorkflowItems = (res.data.content ?? []).map((w) => ({
					id: w.id,
					name: w.name,
					spaceId: w.spaceId,
					tags: w.tags
				}));
			})
			.catch(() => {
				scopeWorkflowItems = [];
			});
	});

	const PAGE = 100;
	const MORE = '\u0000more';

	async function loadApps(cursor: string | null = null) {
		const res = await core.agentsPage({ limit: PAGE, cursor }).catch(() => null);
		if (!res) return;
		apps = cursor ? [...apps, ...res.agents] : res.agents;
		appsCursor = res.nextCursor ?? null;
	}

	async function loadActions(agentId: string, cursor: string | null = null) {
		if (!agentId) return null;
		const res = await core.agentCapabilities(agentId, { limit: PAGE, cursor }).catch(() => null);
		if (!res || agentId !== agentIdDraft) return null;
		actions =
			cursor && actionsFor === agentId ? [...actions, ...res.capabilities] : res.capabilities;
		actionsFor = agentId;
		actionsCursor = res.nextCursor ?? null;
		return res;
	}

	/** A capability's schema: loaded into the validator if it is not there yet. */
	async function schemaOf(agentId: string, capabilityId: string) {
		if (!agentId || !capabilityId) return null;
		await loadCapabilities([{ agentId, capabilityId }]).catch(() => false);
		return getCapabilitySchemaFromWasm(agentId, capabilityId).catch(() => null);
	}

	$effect(() => {
		void loadApps();
	});

	$effect(() => {
		const agentId = agentIdDraft;
		if (agentId && agentId !== untrack(() => actionsFor)) void loadActions(agentId);
	});

	$effect(() => {
		const agentId = agentIdDraft;
		const capabilityId = capabilityIdDraft;
		void schemaOf(agentId, capabilityId).then((cap) => {
			if (agentId === agentIdDraft && capabilityId === capabilityIdDraft) {
				selectedCapability = cap;
				selectedKey = `${agentId}/${capabilityId}`;
			}
		});
	});

	function loadConnections() {
		core
			.connections({})
			.then((res) => {
				connections = res.data.content ?? [];
			})
			.catch(() => undefined);
	}

	$effect(() => {
		loadConnections();
		core
			.connectionTypes()
			.then((res) => {
				knownConnectionTypes = res.connectionTypes ?? [];
			})
			.catch(() => undefined);
		// A connection made in another tab (from "Connect …" below) shows up on coming back.
		const onVisible = () => {
			if (document.visibilityState === 'visible') loadConnections();
		};
		document.addEventListener('visibilitychange', onVisible);
		return () => document.removeEventListener('visibilitychange', onVisible);
	});

	const auto = createAutoApply(commit);
	onDestroy(() => auto.flushIfPending());

	function splitInputs(
		rawInputs: Record<string, string>,
		capInputs: Array<{ name: string }> | undefined
	) {
		const nextSchema: Record<string, string> = {};
		const nextExtra: KvEntry[] = [];
		const capKeys = new Set((capInputs ?? []).map((f) => f.name));
		for (const f of capInputs ?? []) nextSchema[f.name] = rawInputs[f.name] ?? '';
		for (const [k, v] of Object.entries(rawInputs)) {
			if (capKeys.has(k)) nextSchema[k] = v;
			else nextExtra.push({ key: k, value: v });
		}
		return { nextSchema, nextExtra };
	}

	$effect.pre(() => {
		if (!detail) return;
		const key = `${node.id}::${JSON.stringify(detail)}`;
		const loaded = selectedCapability;
		const loadedKey = selectedKey;
		const catalogReady =
			loaded !== null && loadedKey === `${detail.agentId}/${detail.capabilityId}`;
		if (key !== lastNodeKey) {
			const nodeChanged = node.id !== lastNodeId;
			lastNodeKey = key;
			lastNodeId = node.id;
			lastAppliedSig = '';
			if (nodeChanged) {
				auto.cancel();
				dirty = false;
				codeModeFields = {};
				expandedField = null;
			}
			if (!nodeChanged && untrack(() => dirty)) return;
			lastCatalogLoaded = catalogReady;
			idDraft = node.id;
			agentIdDraft = detail.agentId;
			capabilityIdDraft = detail.capabilityId;
			connectionDraft = detail.connection ?? '';
			timeoutMsDraft = detail.timeoutMs ?? '';
			maxRetriesDraft = detail.maxRetries !== undefined ? String(detail.maxRetries) : '';
			retryDelayMsDraft = detail.retryDelayMs !== undefined ? String(detail.retryDelayMs) : '';
			durableDraft =
				detail.durable === true ? 'true' : detail.durable === false ? 'false' : 'inherit';
			breakpointDraft = detail.breakpoint;
			errorMsg = null;
			const cap = catalogReady ? loaded : null;
			const { nextSchema, nextExtra } = splitInputs(detail.inputs ?? {}, cap?.inputs);
			schemaInputsDraft = nextSchema;
			extraInputsDraft = nextExtra;
		} else if (!lastCatalogLoaded && catalogReady) {
			lastCatalogLoaded = true;
			const curAgentId = untrack(() => agentIdDraft);
			const curCapId = untrack(() => capabilityIdDraft);
			const curSchema = untrack(() => schemaInputsDraft);
			const curExtra = untrack(() => extraInputsDraft);
			const cap = loaded && loadedKey === `${curAgentId}/${curCapId}` ? loaded : null;
			if (cap) {
				const capKeys = new Set((cap.inputs ?? []).map((f) => f.name));
				const nextSchema: Record<string, string> = {};
				for (const f of cap.inputs ?? []) nextSchema[f.name] = curSchema[f.name] ?? '';
				const nextExtra: KvEntry[] = [];
				for (const entry of curExtra) {
					const k = entry.key.trim();
					if (k && capKeys.has(k)) {
						if (!nextSchema[k]) nextSchema[k] = entry.value;
					} else {
						nextExtra.push(entry);
					}
				}
				schemaInputsDraft = nextSchema;
				extraInputsDraft = nextExtra;
			}
		}
	});

	function typed() {
		dirty = true;
		auto.schedule();
	}
	function settle() {
		void auto.flush();
	}
	function chosen() {
		dirty = true;
		void auto.flush();
	}

	function setSchemaField(name: string, val: string, commitNow = false) {
		schemaInputsDraft = { ...schemaInputsDraft, [name]: val };
		if (commitNow) chosen();
		else typed();
	}

	async function handleAgentChange(nextAgentId: string) {
		if (nextAgentId === MORE) {
			await loadApps(appsCursor);
			return;
		}
		agentIdDraft = nextAgentId;
		capabilityIdDraft = '';
		dirty = true;
		const page = await loadActions(nextAgentId);
		if (agentIdDraft !== nextAgentId) return;
		await handleCapabilityChange(page?.capabilities[0]?.id ?? '');
	}

	async function handleCapabilityChange(nextCapId: string) {
		if (nextCapId === MORE) {
			await loadActions(agentIdDraft, actionsCursor);
			return;
		}
		capabilityIdDraft = nextCapId;
		dirty = true;
		const agentId = agentIdDraft;
		const nextCap = await schemaOf(agentId, nextCapId);
		if (agentId !== agentIdDraft || nextCapId !== capabilityIdDraft) return;
		selectedCapability = nextCap;
		selectedKey = `${agentId}/${nextCapId}`;
		const nextSchema: Record<string, string> = {};
		for (const f of nextCap?.inputs ?? []) nextSchema[f.name] = schemaInputsDraft[f.name] ?? '';
		schemaInputsDraft = nextSchema;
		chosen();
	}

	function buildEdit(): UiEdit | null {
		if (!detail) return null;
		const mergedInputs: Record<string, string> = {};
		for (const [k, v] of Object.entries(schemaInputsDraft)) {
			if (v.trim() !== '') {
				mergedInputs[k] = schemaFieldTypes.get(k) === 'string' ? normalizeStringInputExpr(v) : v;
			}
		}
		for (const entry of extraInputsDraft) {
			const k = entry.key.trim();
			if (k && entry.value.trim() !== '' && !schemaFieldNames.has(k)) mergedInputs[k] = entry.value;
		}

		const idPatch = idProblem ? undefined : toPatchString(node.id, idDraft.trim());
		const connPatch = toPatchString(detail.connection, connectionDraft);
		const timeoutPatch = toPatchString(detail.timeoutMs, timeoutMsDraft);
		const retriesPatch = toPatchNumber(detail.maxRetries, maxRetriesDraft);
		const retryDelayPatch = toPatchNumber(detail.retryDelayMs, retryDelayMsDraft);
		const nextDurable =
			durableDraft === 'true' ? true : durableDraft === 'false' ? false : undefined;

		return {
			op: 'updateAgentStep',
			nodeId: node.id,
			...(idPatch ? { id: idPatch } : {}),
			...(agentIdDraft !== detail.agentId ? { agentId: agentIdDraft } : {}),
			...(capabilityIdDraft !== detail.capabilityId ? { capabilityId: capabilityIdDraft } : {}),
			...(connPatch !== undefined ? { connection: connPatch } : {}),
			...(sameRecord(detail.inputs, mergedInputs) ? {} : { inputs: mergedInputs }),
			...(timeoutPatch !== undefined ? { timeoutMs: timeoutPatch } : {}),
			...(retriesPatch !== undefined ? { maxRetries: retriesPatch } : {}),
			...(retryDelayPatch !== undefined ? { retryDelayMs: retryDelayPatch } : {}),
			...(durableDraft === 'inherit'
				? detail.durable !== undefined
					? { durable: null }
					: {}
				: nextDurable !== detail.durable
					? { durable: nextDurable }
					: {}),
			...(breakpointDraft !== detail.breakpoint ? { breakpoint: breakpointDraft } : {})
		};
	}

	async function commit() {
		dirty = false;
		// The drafts belong to the step they were made for; a step switch may arrive first.
		if (node.id !== lastNodeId) return;
		if (readonly || !detail) return;
		const edit = buildEdit();
		if (!editHasChanges(edit)) return;
		const sig = JSON.stringify(edit);
		if (sig === lastAppliedSig) return;
		lastAppliedSig = sig;
		errorMsg = null;
		const ok = await onApplyEdit(edit);
		if (!ok) errorMsg = 'That change could not be made. Check what was typed.';
	}

	// --- Field classification for structured AI & scope editors (F8 / F9) ---
	const AI_CHOICE_OPTIONS: Record<string, Array<{ value: string; label: string }>> = {
		reasoning: [
			{ value: 'low', label: 'Low' },
			{ value: 'medium', label: 'Medium' },
			{ value: 'high', label: 'High' }
		],
		on_invalid: [
			{ value: 'fail', label: 'Fail' },
			{ value: 'return', label: 'Return invalid' }
		],
		tool_choice: [
			{ value: 'auto', label: 'Auto' },
			{ value: 'required', label: 'Required' },
			{ value: 'none', label: 'None' }
		]
	};

	const MULTILINE_TEXT_FIELDS = new Set([
		'prompt',
		'system_prompt',
		'user_prompt',
		'follow_up',
		'system_prompt_suffix'
	]);

	const STRUCTURED_CODE_FIELDS = new Set(['output_schema', 'tools', 'mcp', 'memory']);

	const BOOLEAN_FRIENDLY_HINTS: Record<string, string> = {
		cache: 'Reuse system prompt and tool schemas across turns.',
		stream: 'Show tokens live while the step is running.'
	};

	type EditorKind = 'model' | 'select' | 'switch' | 'multiline' | 'structured' | 'scope' | 'text';

	function editorKind(field: WasmCapabilityField): EditorKind {
		if (field.name === 'model' && isAiModelCapableStep) return 'model';
		if (field.name === 'scope') return 'scope';
		if (field.type === 'boolean' || field.name === 'cache' || field.name === 'stream') {
			return 'switch';
		}
		if ((field.enum && field.enum.length > 0) || AI_CHOICE_OPTIONS[field.name]) {
			return 'select';
		}
		if (STRUCTURED_CODE_FIELDS.has(field.name)) return 'structured';
		if (
			MULTILINE_TEXT_FIELDS.has(field.name) ||
			field.format === 'textarea' ||
			field.format === 'markdown'
		) {
			return 'multiline';
		}
		return 'text';
	}

	function choiceOptions(field: WasmCapabilityField): Array<{ value: string; label: string }> {
		if (field.enum && field.enum.length > 0) {
			return field.enum.map((v) => ({ value: v, label: v }));
		}
		return AI_CHOICE_OPTIONS[field.name] ?? [];
	}
</script>

{#if detail}
	<div data-testid="inspector-agent-form">
		<PanelSection title="What it does">
			<div>
				<label for="agent-select" class={LABEL_CLASS}>App</label>
				{#if apps.length > 0}
					<select
						id="agent-select"
						disabled={readonly}
						value={agentIdDraft}
						onchange={(e) => {
							const picked = e.currentTarget.value;
							if (picked === MORE) e.currentTarget.value = agentIdDraft;
							void handleAgentChange(picked);
						}}
						class={FIELD_CLASS}
					>
						{#each appChoices as a (a.id)}
							<option value={a.id}>{a.name}</option>
						{/each}
						{#if appsCursor}
							<option value={MORE}>More apps…</option>
						{/if}
					</select>
				{:else}
					<input
						id="agent-select"
						type="text"
						disabled={readonly}
						bind:value={agentIdDraft}
						oninput={typed}
						onblur={settle}
						class={FIELD_CLASS}
					/>
				{/if}
			</div>
			<div>
				<label for="capability-select" class={LABEL_CLASS}>Action</label>
				{#if actionsFor === agentIdDraft && actions.length > 0}
					<select
						id="capability-select"
						disabled={readonly}
						value={capabilityIdDraft}
						onchange={(e) => {
							const picked = e.currentTarget.value;
							if (picked === MORE) e.currentTarget.value = capabilityIdDraft;
							void handleCapabilityChange(picked);
						}}
						class={FIELD_CLASS}
					>
						{#each actionChoices as cap (cap.id)}
							<option value={cap.id}>{actionWords(cap)}</option>
						{/each}
						{#if actionsCursor}
							<option value={MORE}>More actions…</option>
						{/if}
					</select>
				{:else}
					<input
						id="capability-select"
						type="text"
						disabled={readonly}
						bind:value={capabilityIdDraft}
						oninput={typed}
						onblur={settle}
						class={FIELD_CLASS}
					/>
				{/if}
				{#if actionHelp}
					<p class={HINT_CLASS} data-testid="agent-action-help">{actionHelp}</p>
				{/if}
			</div>
		</PanelSection>

		<PanelSection title="What it uses">
			<ConnectionPicker
				id="agent-connection"
				bind:value={connectionDraft}
				connections={connectionChoice.connections}
				all={connections}
				connect={connectionChoice.connect}
				{readonly}
				oninput={typed}
				oncommit={chosen}
			/>
			{#if connectionTypes}
				<p class={HINT_CLASS}>{connectionTypes}</p>
			{/if}
		</PanelSection>

		<section
			class="border-b border-hairline px-4 py-3"
			aria-labelledby="panel-values-in-title"
			data-panel-section="Values in"
		>
			<div class="flex items-center justify-between gap-2">
				<h3 id="panel-values-in-title" class="text-meta font-medium text-muted">Values in</h3>
				{#if canTestStep}
					<button
						type="button"
						class="text-meta font-medium text-link hover:text-link-hover"
						onclick={handleTestStepClick}
						data-testid="agent-test-step-btn"
					>
						Test this step…
					</button>
				{/if}
			</div>
			<div class="mt-2 space-y-3">
				{#if currentCapability && currentCapability.inputs.length > 0}
					{#each currentCapability.inputs as field (field.name)}
						{@const rawVal = schemaInputsDraft[field.name] ?? ''}
						{@const missingRequired = !readonly && field.required && !rawVal.trim()}
						{@const fieldDiags = fieldDiagnosticsFor(field.name)}
						{@const hasFieldError =
							missingRequired || fieldDiags.some((d) => d.severity === 'error')}
						{@const help = fieldHelp(field)}
						{@const kind = editorKind(field)}
						{@const forcedCode = Boolean(codeModeFields[field.name])}

						{#if kind === 'model'}
							<div data-testid="cap-field-{field.name}">
								<ModelPicker
									id={`cap-input-${field.name}`}
									label={fieldWords(field)}
									value={rawVal}
									provider={selectedAiProvider}
									lispExpr={true}
									{suggestions}
									disabled={readonly}
									required={field.required}
									invalid={missingRequired}
									describedBy={help ? `cap-input-hint-${field.name}` : undefined}
									onchange={(nextVal: string) => setSchemaField(field.name, nextVal, false)}
									oncommit={settle}
								/>
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
								{#if missingRequired}
									<p
										class="mt-1 text-meta text-failed-text"
										data-testid={`cap-input-required-${field.name}`}
									>
										Required
									</p>
								{/if}
							</div>
						{:else if kind === 'switch'}
							{@const trimmedBool = rawVal.trim()}
							{@const isBoolLiteral =
								trimmedBool === '' || trimmedBool === 'true' || trimmedBool === 'false'}
							<div data-testid="cap-field-{field.name}">
								{#if isBoolLiteral && !forcedCode}
									<PanelSwitch
										checked={trimmedBool === 'true'}
										label={fieldWords(field)}
										hint={help || BOOLEAN_FRIENDLY_HINTS[field.name] || ''}
										disabled={readonly}
										onchange={(nextBool) => {
											setSchemaField(field.name, nextBool ? 'true' : 'false', true);
										}}
									/>
									{#if !readonly}
										<button
											type="button"
											class="mt-1 text-2xs text-muted hover:text-ink"
											onclick={() => (codeModeFields = { ...codeModeFields, [field.name]: true })}
										>
											Use expression
										</button>
									{/if}
								{:else}
									<div class="mb-1 flex items-center justify-between text-meta text-secondary">
										<label for={`cap-input-${field.name}`}>{fieldWords(field)}</label>
										{#if isBoolLiteral && !readonly}
											<button
												type="button"
												class="text-2xs text-link hover:text-link-hover"
												onclick={() =>
													(codeModeFields = { ...codeModeFields, [field.name]: false })}
											>
												Use toggle
											</button>
										{/if}
									</div>
									<input
										id={`cap-input-${field.name}`}
										type="text"
										list="agent-expr-suggestions"
										disabled={readonly}
										value={rawVal}
										oninput={(e) => setSchemaField(field.name, e.currentTarget.value)}
										onblur={settle}
										class={CODE_FIELD_CLASS}
									/>
									{#if help}
										<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
									{/if}
								{/if}
							</div>
						{:else if kind === 'select'}
							{@const opts = choiceOptions(field)}
							{@const lit = literalText(rawVal)}
							{@const isChoiceMatch =
								lit !== null && (lit === '' || opts.some((o) => o.value === lit))}
							<div data-testid="cap-field-{field.name}">
								<div class="mb-1 flex items-center justify-between text-meta text-secondary">
									<label for={`cap-input-${field.name}`}>
										{fieldWords(field)}
										{#if field.required}
											<span class="text-failed-text" aria-label="required">*</span>
										{/if}
									</label>
									{#if !readonly}
										<button
											type="button"
											class="text-2xs text-link hover:text-link-hover"
											onclick={() =>
												(codeModeFields = { ...codeModeFields, [field.name]: !forcedCode })}
										>
											{forcedCode || !isChoiceMatch ? 'Choices' : 'Code'}
										</button>
									{/if}
								</div>
								{#if isChoiceMatch && !forcedCode}
									<select
										id={`cap-input-${field.name}`}
										disabled={readonly}
										value={lit ?? ''}
										aria-describedby={help ? `cap-input-hint-${field.name}` : undefined}
										aria-invalid={missingRequired ? true : undefined}
										onchange={(e) => {
											const nextChoice = e.currentTarget.value;
											setSchemaField(field.name, nextChoice ? textLiteral(nextChoice) : '', true);
										}}
										class={missingRequired
											? `${FIELD_CLASS} border-failed focus:border-failed`
											: FIELD_CLASS}
									>
										<option value="">Default</option>
										{#each opts as opt (opt.value)}
											<option value={opt.value}>{opt.label}</option>
										{/each}
									</select>
								{:else}
									<input
										id={`cap-input-${field.name}`}
										type="text"
										list="agent-expr-suggestions"
										disabled={readonly}
										value={rawVal}
										aria-describedby={help ? `cap-input-hint-${field.name}` : undefined}
										aria-invalid={missingRequired ? true : undefined}
										oninput={(e) => setSchemaField(field.name, e.currentTarget.value)}
										onblur={settle}
										class={missingRequired
											? `${CODE_FIELD_CLASS} border-failed focus:border-failed`
											: CODE_FIELD_CLASS}
									/>
								{/if}
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
								{#if missingRequired}
									<p
										class="mt-1 text-meta text-failed-text"
										data-testid={`cap-input-required-${field.name}`}
									>
										Required
									</p>
								{/if}
							</div>
						{:else if kind === 'multiline'}
							{@const lit = literalText(rawVal)}
							{@const textMode = !forcedCode && lit !== null}
							<div data-testid="cap-field-{field.name}">
								<div class="mb-1 flex items-center justify-between gap-2 text-meta text-secondary">
									<label for={`cap-input-${field.name}`}>
										{fieldWords(field)}
										{#if field.required}
											<span class="text-failed-text" aria-label="required">*</span>
										{/if}
									</label>
									<div class="flex items-center gap-2.5">
										{#if !readonly && lit !== null}
											<button
												type="button"
												class="text-2xs text-muted hover:text-ink"
												onclick={() =>
													(codeModeFields = { ...codeModeFields, [field.name]: !forcedCode })}
											>
												{forcedCode ? 'Text' : 'Code'}
											</button>
										{/if}
										<button
											type="button"
											class="text-meta font-medium text-link hover:text-link-hover"
											onclick={() =>
												(expandedField = {
													name: field.name,
													title: fieldWords(field),
													isCode: !textMode,
													placeholder: help || undefined
												})}
											data-testid={`cap-expand-${field.name}`}
										>
											Expand
										</button>
									</div>
								</div>
								<textarea
									id={`cap-input-${field.name}`}
									rows={3}
									disabled={readonly}
									aria-describedby={help ? `cap-input-hint-${field.name}` : undefined}
									aria-invalid={missingRequired ? true : undefined}
									value={textMode ? (lit ?? '') : rawVal}
									oninput={(e) => {
										const nextText = e.currentTarget.value;
										setSchemaField(
											field.name,
											textMode ? (nextText === '' ? '' : textLiteral(nextText)) : nextText
										);
									}}
									onblur={settle}
									class="{textMode ? AREA_CLASS : CODE_AREA_CLASS} resize-y {missingRequired
										? 'border-failed focus:border-failed'
										: ''}"></textarea>
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
								{#if missingRequired}
									<p
										class="mt-1 text-meta text-failed-text"
										data-testid={`cap-input-required-${field.name}`}
									>
										Required
									</p>
								{/if}
							</div>
						{:else if kind === 'structured'}
							{@const syntaxWarn = structuredExprWarning(rawVal)}
							<div data-testid="cap-field-{field.name}">
								<div class="mb-1 flex items-center justify-between gap-2 text-meta text-secondary">
									<label for={`cap-input-${field.name}`}>
										{fieldWords(field)}
										{#if field.required}
											<span class="text-failed-text" aria-label="required">*</span>
										{/if}
									</label>
									<button
										type="button"
										class="text-meta font-medium text-link hover:text-link-hover"
										onclick={() =>
											(expandedField = {
												name: field.name,
												title: fieldWords(field),
												isCode: true
											})}
										data-testid={`cap-expand-${field.name}`}
									>
										Expand
									</button>
								</div>
								<textarea
									id={`cap-input-${field.name}`}
									rows={4}
									spellcheck="false"
									disabled={readonly}
									aria-describedby={help ? `cap-input-hint-${field.name}` : undefined}
									aria-invalid={missingRequired || syntaxWarn ? true : undefined}
									value={rawVal}
									oninput={(e) => setSchemaField(field.name, e.currentTarget.value)}
									onblur={settle}
									class="{CODE_AREA_CLASS} resize-y {missingRequired || syntaxWarn
										? 'border-failed focus:border-failed'
										: ''}"></textarea>
								{#if syntaxWarn}
									<p class="mt-1 text-meta text-failed-text" data-testid={`cap-warn-${field.name}`}>
										{syntaxWarn}
									</p>
								{/if}
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
								{#if missingRequired}
									<p
										class="mt-1 text-meta text-failed-text"
										data-testid={`cap-input-required-${field.name}`}
									>
										Required
									</p>
								{/if}
							</div>
						{:else if kind === 'scope'}
							{@const parsedScope = parseScopeRuleLiteral(rawVal, tree)}
							<div data-testid="cap-field-{field.name}">
								<div class="mb-1 flex items-center justify-between text-meta text-secondary">
									<label for={`cap-input-${field.name}`}>{fieldWords(field)}</label>
									{#if !readonly && !scopeEditor}
										<button
											type="button"
											class="text-2xs text-link hover:text-link-hover"
											onclick={() =>
												(codeModeFields = { ...codeModeFields, [field.name]: !forcedCode })}
										>
											{forcedCode || parsedScope === null ? 'Visual' : 'Code'}
										</button>
									{/if}
								</div>
								{#if scopeEditor}
									{@render scopeEditor({
										value: rawVal,
										readonly,
										onchange: (next) => setSchemaField(field.name, next, false),
										oncommit: settle
									})}
								{:else if parsedScope !== null && !forcedCode}
									<div id={`cap-input-${field.name}`} data-testid="agent-scope-visual">
										<ScopeRuleEditor
											kind="workflow"
											tree={tree ?? undefined}
											items={scopeWorkflowItems}
											disabled={readonly}
											allowAllByDefault={true}
											bind:value={
												() => parsedScope,
												(nextRule: RunPermissionScopeRule) =>
													setSchemaField(
														field.name,
														serializeScopeRuleLiteral(nextRule, tree),
														true
													)
											}
										/>
										{#if rawVal.trim()}
											<div class="mt-1 mono text-2xs text-muted">{rawVal}</div>
										{/if}
									</div>
								{:else}
									<input
										id={`cap-input-${field.name}`}
										type="text"
										list="agent-expr-suggestions"
										disabled={readonly}
										value={rawVal}
										placeholder={'{:allow {:tags ["ai-tool"]}}'}
										oninput={(e) => setSchemaField(field.name, e.currentTarget.value)}
										onblur={settle}
										class={CODE_FIELD_CLASS}
									/>
								{/if}
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
							</div>
						{:else}
							<div>
								<label
									for={`cap-input-${field.name}`}
									class="mb-1 flex items-center justify-between text-meta text-secondary"
								>
									<span>
										{fieldWords(field)}
										{#if field.required}
											<span class="text-failed-text" aria-label="required">*</span>
										{/if}
									</span>
									<span class="text-muted">{dataTypeWords(field.type)}</span>
								</label>
								<input
									id={`cap-input-${field.name}`}
									type="text"
									inputmode={field.type === 'integer' || field.type === 'number'
										? 'decimal'
										: undefined}
									list="agent-expr-suggestions"
									disabled={readonly}
									aria-describedby={help ? `cap-input-hint-${field.name}` : undefined}
									aria-invalid={hasFieldError ? true : undefined}
									value={rawVal}
									oninput={(e) => setSchemaField(field.name, e.currentTarget.value)}
									onblur={settle}
									class={hasFieldError
										? `${CODE_FIELD_CLASS} border-failed focus:border-failed`
										: CODE_FIELD_CLASS}
								/>
								<!-- What the field is for, in full: a placeholder would be cut off at the field's width. -->
								{#if help}
									<p id={`cap-input-hint-${field.name}`} class={HINT_CLASS}>{help}</p>
								{/if}
								{#if missingRequired}
									<p
										class="mt-1 text-meta text-failed-text"
										data-testid={`cap-input-required-${field.name}`}
									>
										Required
									</p>
								{/if}
							</div>
						{/if}
						{#if fieldDiags.length > 0}
							<div class="mt-1 space-y-1" data-testid={`cap-input-diagnostics-${field.name}`}>
								{#each fieldDiags as diag, di (`${diag.code}-${di}`)}
									{@const fix = !readonly ? quickFixFor(diag, flowGraph) : null}
									<div
										role={diag.severity === 'error' ? 'alert' : 'status'}
										class="flex flex-wrap items-center justify-between gap-1.5 rounded-control px-2 py-1 text-micro {diag.severity ===
										'error'
											? 'bg-failed-surface text-failed-text'
											: 'bg-waiting-surface text-waiting-strong'}"
									>
										<span class="min-w-0 break-words">{diagnosticHeadline(diag)}</span>
										{#if fix && onApplyQuickFix && (fix.sourceEdit || fix.edit)}
											<button
												type="button"
												class="shrink-0 rounded-control border border-hairline bg-white px-1.5 py-0.5 text-2xs font-medium text-ink hover:border-border-strong"
												onclick={() => onApplyQuickFix?.(diag)}
											>
												{fix.label}
											</button>
										{/if}
									</div>
								{/each}
							</div>
						{/if}
					{/each}
					<datalist id="agent-expr-suggestions">
						{#each suggestions as sym (sym)}
							<option value={sym}></option>
						{/each}
					</datalist>
				{/if}
				<KeyValueEditor
					label={currentCapability && currentCapability.inputs.length > 0
						? 'Other values'
						: 'Values'}
					bind:entries={extraInputsDraft}
					{readonly}
					keyPlaceholder="name"
					valuePlaceholder="value"
					{suggestions}
					onchange={typed}
					oncommit={settle}
				/>
			</div>
		</section>

		{@render next?.()}

		<IfItFails
			idPrefix="agent"
			bind:retries={maxRetriesDraft}
			bind:retryDelay={retryDelayMsDraft}
			bind:timeLimit={timeoutMsDraft}
			defaultRetries="3"
			{readonly}
			oninput={typed}
			oncommit={settle}
		/>

		{#if errorMsg}
			<p
				role="alert"
				class="mx-4 my-2 rounded-control bg-failed-surface px-2.5 py-1.5 text-meta text-failed-text"
			>
				{errorMsg}
			</p>
		{/if}

		<PanelMore
			breakpoint={breakpointDraft}
			{readonly}
			onBreakpoint={(v: boolean) => {
				breakpointDraft = v;
				chosen();
			}}
			{more}
		>
			<div>
				<label for="agent-durable" class={LABEL_CLASS}>Keep progress if the server restarts</label>
				<select
					id="agent-durable"
					disabled={readonly}
					bind:value={durableDraft}
					onchange={chosen}
					class={FIELD_CLASS}
				>
					{#each DURABLE_CHOICES as c (c.value)}
						<option value={c.value}>{c.label}</option>
					{/each}
				</select>
			</div>
			<div>
				<label for="agent-step-id" class={LABEL_CLASS}>Reference</label>
				<input
					id="agent-step-id"
					type="text"
					disabled={readonly}
					bind:value={idDraft}
					onblur={settle}
					class={CODE_FIELD_CLASS}
					aria-invalid={idProblem ? true : undefined}
				/>
				{#if idProblem}
					<p role="alert" class="mt-1 text-meta text-failed-text">{idProblem}</p>
				{:else}
					<p class={HINT_CLASS}>How the code and other steps refer to this step.</p>
				{/if}
			</div>
		</PanelMore>
	</div>
{/if}

{#if expandedField}
	{@const ef = expandedField}
	{@const rawVal = schemaInputsDraft[ef.name] ?? ''}
	{@const lit = literalText(rawVal)}
	{@const textMode = !ef.isCode && lit !== null}
	<Dialog
		open={true}
		title={ef.title}
		width={640}
		onclose={() => {
			settle();
			expandedField = null;
		}}
	>
		<div class="mt-4 space-y-3" data-testid="agent-expanded-editor">
			<textarea
				rows={14}
				spellcheck={textMode}
				disabled={readonly}
				placeholder={ef.placeholder}
				value={textMode ? (lit ?? '') : rawVal}
				oninput={(e) => {
					const nextText = e.currentTarget.value;
					setSchemaField(
						ef.name,
						textMode ? (nextText === '' ? '' : textLiteral(nextText)) : nextText
					);
				}}
				onblur={settle}
				class="w-full rounded-control border border-hairline bg-white p-3 text-support text-ink focus:border-border-focus {textMode
					? ''
					: 'mono'}"></textarea>
			<div class="flex justify-end">
				<Button
					variant="primary"
					onclick={() => {
						settle();
						expandedField = null;
					}}
				>
					Done
				</Button>
			</div>
		</div>
	</Dialog>
{/if}

{#if testDialogOpen && detail}
	<TestCapabilityDialog
		bind:open={testDialogOpen}
		agentId={agentIdDraft}
		capabilityId={capabilityIdDraft}
		connectionId={literalText(connectionDraft)}
		initialInputs={buildInitialTestInputs()}
	/>
{/if}
