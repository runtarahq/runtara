<script module lang="ts">
	export type PickerKind =
		| 'log'
		| 'delay'
		| 'binding'
		| 'if'
		| 'case'
		| 'parallel'
		| 'split'
		| 'loop'
		| 'try'
		| 'setState'
		| 'getState'
		| 'waitForSignal'
		| 'waitForInstances'
		| 'error'
		| 'embedWorkflow'
		| 'agentCap'
		/** More of one app's actions (its list, with the same search). */
		| 'moreFromApp'
		/** The next page of apps. */
		| 'moreApps';

	export type PickerGroup = 'Apps' | 'Paths' | 'Waiting' | 'Other';

	export interface PickerOption {
		id: string;
		group: PickerGroup;
		/** What the step does, in words. */
		label: string;
		/** Right-aligned meta (the app's name for app actions). */
		meta?: string;
		/** Extra words the search matches but that are never shown. */
		keywords: string;
		kind: PickerKind;
		agentId?: string;
		capabilityId?: string;
	}

	// The workflow's own steps first; the many app actions after them, by app.
	export const PICKER_GROUPS: PickerGroup[] = ['Paths', 'Waiting', 'Other', 'Apps'];

	/** Kinds that need something typed before they can be added; the rest are added at once. */
	export const KINDS_WITH_SETTINGS: ReadonlySet<PickerKind> = new Set<PickerKind>([
		'log',
		'error',
		'delay',
		'binding',
		'if',
		'case',
		'loop',
		'split',
		'setState',
		'embedWorkflow'
	]);
</script>

<script lang="ts">
	import { tick } from 'svelte';
	import { core } from '#lib/api/client.js';
	import type { CapabilitySummary, CatalogAgentSummary } from '#lib/api/types.js';
	import { bindingStepIdProblem } from '#lib/domain/step-id.js';
	import Button from '#lib/ui/Button.svelte';
	import { loadCapabilities } from '../catalog';
	import {
		PICKER_ACTIONS_PER_APP,
		PICKER_APPS_PAGE,
		PICKER_MORE_ACTIONS,
		PICKER_SEARCH_DEBOUNCE_MS
	} from './picker-catalog';
	import type { FlowGraphView, InsertAnchor, RequireSpecInput, UiEdit } from '../types';
	import { kindWords, sentenceCase } from '../words';
	import DurationInput from './DurationInput.svelte';
	import { placePopover } from './popover-placement';

	const STATIC_OPTIONS: PickerOption[] = [
		{
			id: 'path-if',
			group: 'Paths',
			label: kindWords('If'),
			keywords: 'if condition branch two ways true false',
			kind: 'if'
		},
		{
			id: 'path-case',
			group: 'Paths',
			label: kindWords('Case'),
			keywords: 'case switch match route value',
			kind: 'case'
		},
		{
			id: 'path-parallel',
			group: 'Paths',
			label: kindWords('Parallel'),
			keywords: 'parallel concurrent both branches',
			kind: 'parallel'
		},
		{
			id: 'path-split',
			group: 'Paths',
			label: kindWords('Split'),
			keywords: 'split loop each item list iterate',
			kind: 'split'
		},
		{
			id: 'path-loop',
			group: 'Paths',
			label: kindWords('Loop'),
			keywords: 'loop repeat while until recur again',
			kind: 'loop'
		},
		{
			id: 'path-try',
			group: 'Paths',
			label: kindWords('Try'),
			keywords: 'try catch error fails handle',
			kind: 'try'
		},
		{
			id: 'wait-delay',
			group: 'Waiting',
			label: kindWords('Delay'),
			keywords: 'delay sleep pause timer',
			kind: 'delay'
		},
		{
			id: 'wait-signal',
			group: 'Waiting',
			label: kindWords('WaitForSignal'),
			keywords: 'signal event approval pause',
			kind: 'waitForSignal'
		},
		{
			id: 'wait-instances',
			group: 'Waiting',
			label: kindWords('WaitForInstances'),
			keywords: 'instances children join started',
			kind: 'waitForInstances'
		},
		{
			id: 'other-binding',
			group: 'Other',
			label: kindWords('Binding'),
			keywords: 'value let compute calculate binding',
			kind: 'binding'
		},
		{
			id: 'other-set-state',
			group: 'Other',
			label: kindWords('SetState'),
			keywords: 'state remember save store',
			kind: 'setState'
		},
		{
			id: 'other-get-state',
			group: 'Other',
			label: kindWords('GetState'),
			keywords: 'state read remembered load',
			kind: 'getState'
		},
		{
			id: 'other-log',
			group: 'Other',
			label: kindWords('Log'),
			keywords: 'log write message print',
			kind: 'log'
		},
		{
			id: 'other-embed',
			group: 'Other',
			label: kindWords('EmbedWorkflow'),
			keywords: 'embed child workflow sub call',
			kind: 'embedWorkflow'
		},
		{
			id: 'other-error',
			group: 'Other',
			label: kindWords('Error'),
			keywords: 'error fail stop abort',
			kind: 'error'
		}
	];

	let {
		open = $bindable(false),
		anchor = null,
		at = null,
		flowGraph = null,
		readonly = false,
		onApplyEdit
	}: {
		open: boolean;
		anchor: InsertAnchor | null;
		/** Viewport point of the clicked "+": the picker opens next to it. Null centres it. */
		at?: { x: number; y: number } | null;
		flowGraph?: FlowGraphView | null;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
	} = $props();

	/** One app's actions as the catalog's search answered them, and the cursor for more. */
	interface AppGroup {
		agent: CatalogAgentSummary;
		capabilities: CapabilitySummary[];
		nextCursor: string | null;
	}

	// App actions come from the catalog's search (summaries only), a page at a time.
	let appGroups = $state.raw<AppGroup[]>([]);
	let appsCursor = $state<string | null>(null);
	let appsLoading = $state(false);
	let appsFailed = $state(false);
	/** The search the shown app actions answer. */
	let appsQuery = '';
	let appsAnswer = $state<string | null>(null);
	let appsSeq = 0;

	let searchQuery = $state('');
	let activeIndex = $state(0);
	/** The option whose settings are being filled in; null while the list is shown. */
	let settingsFor = $state<PickerOption | null>(null);

	// Settings drafts: every required field starts empty and shows an example as placeholder.
	let nameDraft = $state('');
	let exprDraft = $state('');
	let messageDraft = $state('');
	let durationDraft = $state('');
	let conditionDraft = $state('');
	let collectionDraft = $state('');
	let stateKeyDraft = $state('');
	let stateValDraft = $state('');
	let childWorkflowDraft = $state('');

	let submitting = $state(false);
	let errorMsg = $state<string | null>(null);

	let popoverEl = $state<HTMLDivElement | undefined>(undefined);
	let searchEl = $state<HTMLInputElement | undefined>(undefined);
	let popoverWidth = $state(384);
	let popoverHeight = $state(0);
	let viewportWidth = $state(1280);
	let viewportHeight = $state(800);
	let returnFocusTo: HTMLElement | null = null;

	const listboxId = 'studio-step-picker-results';

	function groupOf(g: {
		agent: CatalogAgentSummary;
		capabilities: CapabilitySummary[];
		nextCursor?: string | null;
	}): AppGroup {
		return { agent: g.agent, capabilities: g.capabilities, nextCursor: g.nextCursor ?? null };
	}

	/** Searches the catalog for `q`: the first page of apps, a few actions each. */
	async function searchApps(q: string) {
		const seq = ++appsSeq;
		appsLoading = true;
		appsFailed = false;
		try {
			const res = await core.searchCapabilities({
				q: q || undefined,
				limit: PICKER_APPS_PAGE,
				perAgent: PICKER_ACTIONS_PER_APP
			});
			if (seq !== appsSeq) return;
			appsQuery = q;
			appsAnswer = q;
			appGroups = res.groups.map(groupOf);
			appsCursor = res.nextCursor ?? null;
		} catch {
			if (seq !== appsSeq) return;
			appGroups = [];
			appsCursor = null;
			appsAnswer = q;
			appsFailed = true;
		} finally {
			if (seq === appsSeq) appsLoading = false;
		}
	}

	/** The next page of apps for the same search. */
	async function moreApps() {
		const cursor = appsCursor;
		if (!cursor || appsLoading) return;
		const seq = appsSeq;
		appsLoading = true;
		try {
			const res = await core.searchCapabilities({
				q: appsQuery || undefined,
				limit: PICKER_APPS_PAGE,
				perAgent: PICKER_ACTIONS_PER_APP,
				cursor
			});
			if (seq !== appsSeq) return;
			const shown = new Set(appGroups.map((g) => g.agent.id));
			appGroups = [...appGroups, ...res.groups.filter((g) => !shown.has(g.agent.id)).map(groupOf)];
			appsCursor = res.nextCursor ?? null;
		} catch {
			if (seq === appsSeq) appsFailed = true;
		} finally {
			if (seq === appsSeq) appsLoading = false;
		}
	}

	/** More of one app's actions matching the same search (its list, from the group's cursor). */
	async function moreFromApp(agentId: string) {
		const group = appGroups.find((g) => g.agent.id === agentId);
		if (!group?.nextCursor) return;
		const seq = appsSeq;
		try {
			const res = await core.agentCapabilities(agentId, {
				q: appsQuery || undefined,
				limit: PICKER_MORE_ACTIONS,
				cursor: group.nextCursor
			});
			if (seq !== appsSeq) return;
			appGroups = appGroups.map((g) => {
				if (g.agent.id !== agentId) return g;
				const have = new Set(g.capabilities.map((c) => c.id));
				return {
					...g,
					capabilities: [...g.capabilities, ...res.capabilities.filter((c) => !have.has(c.id))],
					nextCursor: res.nextCursor ?? null
				};
			});
		} catch {
			if (seq === appsSeq) appsFailed = true;
		}
	}

	// The catalog is searched as the author types: at once on opening, after a pause while typing.
	$effect(() => {
		if (!open) return;
		const q = searchQuery.trim();
		const timer = setTimeout(() => void searchApps(q), q ? PICKER_SEARCH_DEBOUNCE_MS : 0);
		return () => clearTimeout(timer);
	});

	/** Near the bottom of the list (where the apps are), the next page of apps is loaded. */
	function handleResultsScroll(e: Event) {
		const el = e.currentTarget as HTMLElement;
		if (appsCursor && el.scrollTop + el.clientHeight >= el.scrollHeight - 48) void moreApps();
	}

	let wasOpen = false;
	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			const active = typeof document !== 'undefined' ? document.activeElement : null;
			returnFocusTo = active instanceof HTMLElement ? active : null;
			searchQuery = '';
			activeIndex = 0;
			settingsFor = null;
			errorMsg = null;
			submitting = false;
			void tick().then(() => searchEl?.focus());
		} else if (!open && wasOpen) {
			wasOpen = false;
			const target = returnFocusTo;
			returnFocusTo = null;
			if (target && target.isConnected) target.focus();
		}
	});

	function capabilityWords(cap: CapabilitySummary): string {
		const display = cap.displayName?.trim();
		if (display) return display;
		const name = cap.name?.trim();
		// A name with spaces is already words; an identifier is turned into words.
		if (name && /\s/.test(name)) return name;
		if (name) return sentenceCase(name);
		const desc = cap.description?.trim();
		if (desc && desc.length <= 48) return desc.replace(/\.$/, '');
		return sentenceCase(cap.id);
	}

	function appWords(agent: CatalogAgentSummary): string {
		const name = agent.name?.trim();
		if (name && name !== agent.id) return name;
		return sentenceCase(agent.id);
	}

	/** App actions in the search's order: by app, best match first, each app's "More from" last. */
	const appOptions = $derived.by<PickerOption[]>(() => {
		const appOpts: PickerOption[] = [];
		for (const { agent, capabilities, nextCursor } of appGroups) {
			const app = appWords(agent);
			for (const cap of capabilities) {
				appOpts.push({
					id: `agent:${agent.id}/${cap.id}`,
					group: 'Apps',
					label: capabilityWords(cap),
					meta: app,
					keywords: [
						cap.id,
						cap.name,
						cap.description ?? '',
						agent.description,
						...(cap.tags ?? [])
					]
						.join(' ')
						.trim(),
					kind: 'agentCap',
					agentId: agent.id,
					capabilityId: cap.id
				});
			}
			if (nextCursor) {
				appOpts.push({
					id: `more:${agent.id}`,
					group: 'Apps',
					label: `More from ${app}`,
					keywords: '',
					kind: 'moreFromApp',
					agentId: agent.id
				});
			}
		}
		if (appsCursor) {
			appOpts.push({
				id: 'more-apps',
				group: 'Apps',
				label: appsLoading ? 'Loading more apps…' : 'More apps',
				keywords: '',
				kind: 'moreApps'
			});
		}
		return appOpts;
	});

	function matches(opt: PickerOption, tokens: string[]): boolean {
		const hay = `${opt.label} ${opt.meta ?? ''} ${opt.group} ${opt.keywords}`.toLowerCase();
		return tokens.every((t) => hay.includes(t));
	}

	const groups = $derived.by(() => {
		const q = searchQuery.trim();
		const tokens = q.toLowerCase().split(/\s+/).filter(Boolean);
		// The workflow's own steps are matched here; app actions by the catalog. Until the
		// catalog answers what was typed, the actions shown are narrowed to it here.
		const own = tokens.length ? STATIC_OPTIONS.filter((o) => matches(o, tokens)) : STATIC_OPTIONS;
		const apps =
			appsAnswer === q
				? appOptions
				: appOptions.filter((o) => o.kind === 'agentCap' && matches(o, tokens));
		const visible = [...own, ...apps];
		return PICKER_GROUPS.map((group) => ({
			group,
			items: visible.filter((o) => o.group === group)
		})).filter((g) => g.items.length > 0);
	});

	const flatResults = $derived(groups.flatMap((g) => g.items));
	const activeOption = $derived(flatResults[activeIndex] ?? null);

	$effect(() => {
		// A new search starts again at the first result.
		void searchQuery;
		activeIndex = 0;
	});

	$effect(() => {
		if (!open || settingsFor || !activeOption) return;
		const el = document.getElementById(optionDomId(activeOption));
		el?.scrollIntoView?.({ block: 'nearest' });
	});

	const placement = $derived(
		placePopover(
			at,
			{ width: popoverWidth, height: popoverHeight },
			{ width: viewportWidth, height: viewportHeight }
		)
	);

	function optionDomId(opt: PickerOption): string {
		return `studio-step-picker-opt-${opt.id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;
	}

	function nextUniqueStepId(prefix: string, extraTaken?: string[]): string {
		const used: Record<string, true> = {};
		for (const n of flowGraph?.nodes ?? []) {
			used[n.id] = true;
		}
		if (extraTaken) {
			for (const id of extraTaken) {
				used[id] = true;
			}
		}
		let idx = 1;
		while (used[`${prefix}-${idx}`]) {
			idx += 1;
		}
		return `${prefix}-${idx}`;
	}

	function nextUniqueBindingName(prefix: string): string {
		const used: Record<string, true> = {};
		for (const n of flowGraph?.nodes ?? []) {
			used[n.id] = true;
			for (const w of n.writes ?? []) {
				if (w && w !== '_') used[w] = true;
			}
		}
		if (!used[prefix]) return prefix;
		let idx = 2;
		while (used[`${prefix}-${idx}`]) {
			idx += 1;
		}
		return `${prefix}-${idx}`;
	}

	function deriveWorkflowAlias(childId: string): string {
		const existingRequires = flowGraph?.config.requires ?? [];
		const ns = `workflow.${childId}`;
		const existing = existingRequires.find((r) => r.namespace === ns);
		if (existing) {
			return existing.alias || existing.namespace;
		}
		let base = childId.replace(/[^a-zA-Z0-9_-]+/g, '-').replace(/^-+|-+$/g, '');
		if (!base || !/^[a-zA-Z_]/.test(base)) {
			base = base ? `wf-${base}` : 'child-workflow';
		}
		const taken = new Set(existingRequires.map((r) => r.alias || r.namespace));
		if (!taken.has(base)) return base;
		let idx = 2;
		while (taken.has(`${base}-${idx}`)) {
			idx += 1;
		}
		return `${base}-${idx}`;
	}

	/** The name a new step's result gets when the author leaves it empty. */
	function defaultBindingName(kind: PickerKind): string {
		switch (kind) {
			case 'binding':
				return nextUniqueBindingName('step-val');
			case 'loop':
				return nextUniqueBindingName('loop-res');
			case 'split':
				return nextUniqueBindingName('split-res');
			case 'parallel':
				return nextUniqueBindingName('par-res');
			case 'try':
				return nextUniqueBindingName('try-res');
			case 'getState':
				return nextUniqueBindingName('state-val');
			case 'waitForSignal':
				return nextUniqueBindingName('sig');
			case 'embedWorkflow':
				return nextUniqueBindingName('child-res');
			default:
				return nextUniqueBindingName('res');
		}
	}

	const namePlaceholder = $derived(settingsFor ? defaultBindingName(settingsFor.kind) : '');

	function resetDrafts() {
		nameDraft = '';
		exprDraft = '';
		messageDraft = '';
		durationDraft = '';
		conditionDraft = '';
		collectionDraft = '';
		stateKeyDraft = '';
		stateValDraft = '';
		childWorkflowDraft = '';
	}

	/** Whether everything the chosen step needs has been typed. */
	const settingsComplete = $derived.by(() => {
		if (!settingsFor) return true;
		switch (settingsFor.kind) {
			case 'log':
			case 'error':
				return messageDraft.trim() !== '';
			case 'delay':
				return /^\d+$/.test(durationDraft.trim());
			case 'binding':
				return exprDraft.trim() !== '';
			case 'if':
			case 'case':
			case 'loop':
				return conditionDraft.trim() !== '';
			case 'split':
				return collectionDraft.trim() !== '';
			case 'setState':
				return stateKeyDraft.trim() !== '' && stateValDraft.trim() !== '';
			case 'embedWorkflow':
				return childWorkflowDraft.trim() !== '';
			default:
				return true;
		}
	});

	function buildInsertPayload(opt: PickerOption): {
		bindingName?: string | null;
		exprSource: string;
		ensureRequires?: RequireSpecInput[];
	} {
		const bindingName = nameDraft.trim() || defaultBindingName(opt.kind);
		const wfReq: RequireSpecInput[] = [{ namespace: 'runtara.core', alias: 'wf' }];

		switch (opt.kind) {
			case 'log': {
				const stepId = nextUniqueStepId('log');
				return {
					exprSource: `^{:id ${JSON.stringify(stepId)}} (wf/log :info ${JSON.stringify(messageDraft.trim())})`,
					ensureRequires: wfReq
				};
			}
			case 'delay': {
				const stepId = nextUniqueStepId('delay');
				return {
					exprSource: `^{:id ${JSON.stringify(stepId)}} (wf/delay ${durationDraft.trim()})`,
					ensureRequires: wfReq
				};
			}
			case 'binding':
				return { bindingName, exprSource: exprDraft.trim() };
			case 'setState': {
				const stepId = nextUniqueStepId('set-state');
				const key = stateKeyDraft.trim().replace(/^:/, '');
				return {
					exprSource: `^{:id ${JSON.stringify(stepId)}} (wf/set-state {:${key} ${stateValDraft.trim()}})`,
					ensureRequires: wfReq
				};
			}
			case 'getState':
				return { bindingName, exprSource: `(wf/get-state)`, ensureRequires: wfReq };
			case 'waitForSignal':
				return {
					bindingName,
					exprSource: `(wf/wait-for-signal {:timeout-ms 60000})`,
					ensureRequires: wfReq
				};
			case 'waitForInstances': {
				const stepId = nextUniqueStepId('wait-instances');
				return {
					exprSource: `^{:mode :all :id ${JSON.stringify(stepId)}} (wf/wait-for-instances [])`,
					ensureRequires: wfReq
				};
			}
			case 'error':
				return {
					exprSource: `(fail {:category :permanent :code "ERR" :message ${JSON.stringify(messageDraft.trim())}})`,
					ensureRequires: wfReq
				};
			case 'embedWorkflow': {
				const childId = childWorkflowDraft.trim();
				const alias = deriveWorkflowAlias(childId);
				return {
					bindingName,
					exprSource: `(${alias}/run {})`,
					ensureRequires: [{ namespace: `workflow.${childId}`, alias }]
				};
			}
			case 'if': {
				const thenId = nextUniqueStepId('then-log');
				const elseId = nextUniqueStepId('else-log', [thenId]);
				return {
					exprSource: `(if ${conditionDraft.trim()} ^{:id ${JSON.stringify(thenId)}} (wf/log :info "then") ^{:id ${JSON.stringify(elseId)}} (wf/log :info "else"))`,
					ensureRequires: wfReq
				};
			}
			case 'case': {
				const okId = nextUniqueStepId('ok-log');
				const defaultId = nextUniqueStepId('default-log', [okId]);
				return {
					exprSource: `(case ${conditionDraft.trim()} :ok ^{:id ${JSON.stringify(okId)}} (wf/log :info "ok") ^{:id ${JSON.stringify(defaultId)}} (wf/log :info "default"))`,
					ensureRequires: wfReq
				};
			}
			case 'parallel': {
				const branchAId = nextUniqueStepId('branch-a-log');
				const branchBId = nextUniqueStepId('branch-b-log', [branchAId]);
				return {
					bindingName,
					// Each branch is a future; the step's value reads both with @.
					exprSource: `(let [branch-a (future ^{:id ${JSON.stringify(branchAId)}} (wf/log :info "A")) branch-b (future ^{:id ${JSON.stringify(branchBId)}} (wf/log :info "B"))] {:branch-a @branch-a :branch-b @branch-b})`,
					ensureRequires: wfReq
				};
			}
			case 'split': {
				const splitLogId = nextUniqueStepId('split-log');
				return {
					bindingName,
					exprSource: `(mapv (fn [item] ^{:id ${JSON.stringify(splitLogId)}} (wf/log :info (str item))) ${collectionDraft.trim()})`,
					ensureRequires: wfReq
				};
			}
			case 'loop': {
				// A loop runs its step again (recur) while the condition holds, at most five rounds;
				// `prev` is the last round's result and `idx` the round.
				const loopDelayId = nextUniqueStepId('loop-delay');
				return {
					bindingName,
					exprSource: `(loop [prev nil idx 0] (if (and (< idx 5) ${conditionDraft.trim()}) (recur ^{:id ${JSON.stringify(loopDelayId)}} (wf/delay 50) (inc idx)) prev))`,
					ensureRequires: wfReq
				};
			}
			case 'try': {
				const tryId = nextUniqueStepId('try-log');
				const catchId = nextUniqueStepId('catch-log', [tryId]);
				return {
					bindingName,
					exprSource: `(try (fn [] ^{:id ${JSON.stringify(tryId)}} (wf/log :info "try")) (fn [err] ^{:id ${JSON.stringify(catchId)}} (wf/log :warning (str err))))`,
					ensureRequires: wfReq
				};
			}
			case 'moreFromApp':
			case 'moreApps':
				throw new Error('More results is not a step.');
			case 'agentCap': {
				const agentId = opt.agentId ?? 'http';
				const capId = opt.capabilityId ?? 'request';
				const existingAgent = (flowGraph?.config.requires ?? []).find(
					(r) => r.namespace === agentId
				);
				const callAlias = existingAgent?.alias || agentId;
				return {
					bindingName,
					exprSource: `(${callAlias}/${capId} {})`,
					ensureRequires: [{ namespace: agentId, alias: callAlias }]
				};
			}
		}
	}

	async function insert(opt: PickerOption) {
		if (readonly || !anchor || submitting) return;

		if (opt.kind === 'binding' && nameDraft.trim()) {
			const trimmedName = nameDraft.trim();
			if (!/^[a-zA-Z_*+!?'<>-][a-zA-Z0-9_*+!?'<>.-]*$/.test(trimmedName)) {
				errorMsg = `“${trimmedName}” can’t be used as a name. Start with a letter and use letters, digits and dashes.`;
				return;
			}
			const problem = bindingStepIdProblem(trimmedName);
			if (problem) {
				errorMsg = problem;
				return;
			}
		}

		submitting = true;
		errorMsg = null;
		if (opt.kind === 'agentCap' && opt.agentId && opt.capabilityId) {
			// The picked action's schema, so the new step is checked and its form shows its values.
			await loadCapabilities([{ agentId: opt.agentId, capabilityId: opt.capabilityId }]).catch(
				() => false
			);
		}
		const ok = await onApplyEdit({ op: 'insertAt', anchor, ...buildInsertPayload(opt) });
		submitting = false;
		if (ok) {
			open = false;
		} else {
			errorMsg = 'This step could not be added here. Check what you typed and try again.';
		}
	}

	function choose(opt: PickerOption) {
		if (opt.kind === 'moreFromApp') {
			if (opt.agentId) void moreFromApp(opt.agentId);
			return;
		}
		if (opt.kind === 'moreApps') {
			void moreApps();
			return;
		}
		if (readonly) return;
		if (KINDS_WITH_SETTINGS.has(opt.kind)) {
			resetDrafts();
			errorMsg = null;
			settingsFor = opt;
			void tick().then(() => {
				popoverEl?.querySelector<HTMLElement>('[data-first-setting]')?.focus();
			});
			return;
		}
		resetDrafts();
		void insert(opt);
	}

	function backToList() {
		settingsFor = null;
		errorMsg = null;
		void tick().then(() => searchEl?.focus());
	}

	function handleSearchKeydown(e: KeyboardEvent) {
		const count = flatResults.length;
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			if (count) activeIndex = (activeIndex + 1) % count;
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			if (count) activeIndex = (activeIndex - 1 + count) % count;
		} else if (e.key === 'Home' && count) {
			e.preventDefault();
			activeIndex = 0;
		} else if (e.key === 'End' && count) {
			e.preventDefault();
			activeIndex = count - 1;
		} else if (e.key === 'Enter') {
			e.preventDefault();
			if (activeOption) choose(activeOption);
		}
	}

	function handleSettingsSubmit(e: SubmitEvent) {
		e.preventDefault();
		if (settingsFor && settingsComplete) void insert(settingsFor);
	}

	function handleWindowKeydown(e: KeyboardEvent) {
		if (!open || e.key !== 'Escape') return;
		e.preventDefault();
		if (settingsFor) backToList();
		else open = false;
	}

	function handleWindowPointerDown(e: PointerEvent) {
		if (!open) return;
		const target = e.target as globalThis.Node | null;
		if (popoverEl && target && popoverEl.contains(target)) return;
		open = false;
	}

	const inputClass =
		'h-8 w-full rounded-control border border-line bg-white px-2.5 text-meta text-ink placeholder:text-muted';
	const codeInputClass =
		'h-8 w-full rounded-control border border-line bg-white px-2.5 mono text-meta text-ink placeholder:text-muted';
	const labelClass = 'mb-1 block text-micro font-medium text-secondary';
</script>

<svelte:window
	bind:innerWidth={viewportWidth}
	bind:innerHeight={viewportHeight}
	onkeydown={handleWindowKeydown}
	onpointerdown={handleWindowPointerDown}
/>

{#if open}
	<div
		bind:this={popoverEl}
		bind:offsetWidth={popoverWidth}
		bind:offsetHeight={popoverHeight}
		role="dialog"
		aria-label="Add step"
		data-testid="studio-step-picker"
		data-side={placement.side}
		data-vertical={placement.vertical}
		style:--menu-x="{placement.left}px"
		style:--menu-y="{placement.top}px"
		class="studio-context-menu fixed z-50 flex w-96 max-w-viewport flex-col overflow-hidden rounded-panel border border-line bg-white shadow-popover"
	>
		{#if !settingsFor}
			<div class="flex items-center gap-2 border-b border-hairline px-3">
				<span aria-hidden="true" class="text-meta text-muted">⌕</span>
				<input
					bind:this={searchEl}
					bind:value={searchQuery}
					type="search"
					role="combobox"
					aria-label="Search steps and app actions"
					aria-expanded="true"
					aria-controls={listboxId}
					aria-autocomplete="list"
					aria-activedescendant={activeOption ? optionDomId(activeOption) : undefined}
					placeholder="Search steps and app actions"
					autocomplete="off"
					spellcheck="false"
					class="h-11 min-w-0 flex-1 bg-transparent text-support text-ink outline-none placeholder:text-muted"
					onkeydown={handleSearchKeydown}
				/>
			</div>

			<div
				id={listboxId}
				role="listbox"
				aria-label="Steps"
				data-testid="studio-step-picker-results"
				aria-busy={appsLoading}
				class="max-h-80 overflow-y-auto py-1"
				onscroll={handleResultsScroll}
			>
				{#each groups as g (g.group)}
					<div role="group" aria-label={g.group} class="py-1">
						<div class="px-3 pt-1 pb-1 text-micro font-medium text-muted" aria-hidden="true">
							{g.group}
						</div>
						{#each g.items as opt (opt.id)}
							{@const isActive = activeOption?.id === opt.id}
							<div
								id={optionDomId(opt)}
								role="option"
								tabindex="-1"
								aria-selected={isActive}
								aria-disabled={readonly}
								data-active={isActive ? 'true' : undefined}
								class="mx-1 flex cursor-pointer items-center gap-2.5 rounded-control px-2 py-1.5 {isActive
									? 'bg-tint'
									: ''}"
								onmousemove={() => {
									const idx = flatResults.findIndex((o) => o.id === opt.id);
									if (idx >= 0 && idx !== activeIndex) activeIndex = idx;
								}}
								onmousedown={(e) => e.preventDefault()}
								onclick={() => choose(opt)}
								onkeydown={(e) => {
									if (e.key === 'Enter') choose(opt);
								}}
							>
								{#if opt.kind === 'agentCap'}
									<span
										aria-hidden="true"
										class="flex size-5 shrink-0 items-center justify-center rounded-control border border-hairline bg-tint text-2xs font-semibold text-secondary"
									>
										{(opt.meta ?? opt.label).charAt(0).toUpperCase()}
									</span>
								{/if}
								<span class="min-w-0 flex-1 truncate text-support text-ink">{opt.label}</span>
								{#if opt.meta}
									<span class="shrink-0 truncate text-micro text-muted">{opt.meta}</span>
								{/if}
							</div>
						{/each}
					</div>
				{:else}
					<p class="px-3 py-3 text-meta text-muted">
						{appsLoading ? 'Searching…' : `Nothing matches “${searchQuery.trim()}”.`}
					</p>
				{/each}
				{#if appsFailed}
					<p class="px-3 py-2 text-micro text-muted" data-testid="studio-step-picker-apps-failed">
						App actions could not be loaded.
					</p>
				{/if}
			</div>

			{#if errorMsg}
				<div
					role="alert"
					class="border-t border-hairline bg-failed-surface px-3 py-2 text-micro text-failed-text"
				>
					{errorMsg}
				</div>
			{/if}
		{:else}
			<form class="flex flex-col" onsubmit={handleSettingsSubmit}>
				<div class="flex items-center gap-2 border-b border-hairline px-3 py-2">
					<button
						type="button"
						aria-label="Back to all steps"
						class="flex size-7 items-center justify-center rounded-control text-lead text-muted hover:bg-tint hover:text-ink"
						onclick={backToList}
					>
						‹
					</button>
					<h2 class="min-w-0 flex-1 truncate text-support font-semibold text-ink">
						{settingsFor.label}
					</h2>
				</div>

				<div class="space-y-2.5 p-3">
					{#if settingsFor.kind === 'log' || settingsFor.kind === 'error'}
						<div>
							<label for="picker-message" class={labelClass}>Message</label>
							<input
								id="picker-message"
								data-first-setting
								type="text"
								placeholder={settingsFor.kind === 'log'
									? 'e.g. Order received'
									: 'e.g. The order has no items'}
								bind:value={messageDraft}
								class={inputClass}
							/>
						</div>
					{:else if settingsFor.kind === 'delay'}
						<DurationInput
							id="picker-duration"
							label="How long"
							placeholder="e.g. 5"
							bind:value={durationDraft}
							firstSetting
						/>
					{:else if settingsFor.kind === 'binding'}
						<div>
							<label for="picker-value" class={labelClass}>Value</label>
							<input
								id="picker-value"
								data-first-setting
								type="text"
								placeholder="e.g. (* (:qty data) 2)"
								bind:value={exprDraft}
								class={codeInputClass}
							/>
						</div>
						<div>
							<label for="picker-name" class={labelClass}>Name (optional)</label>
							<input
								id="picker-name"
								type="text"
								aria-invalid={Boolean(errorMsg)}
								placeholder={namePlaceholder}
								bind:value={nameDraft}
								class={codeInputClass}
							/>
						</div>
					{:else if settingsFor.kind === 'if' || settingsFor.kind === 'case' || settingsFor.kind === 'loop'}
						<div>
							<label for="picker-cond" class={labelClass}>
								{settingsFor.kind === 'if'
									? 'Yes when'
									: settingsFor.kind === 'case'
										? 'Route by'
										: 'Keep repeating while'}
							</label>
							<input
								id="picker-cond"
								data-first-setting
								type="text"
								placeholder={settingsFor.kind === 'if'
									? 'e.g. (:ok data)'
									: settingsFor.kind === 'case'
										? 'e.g. (:status data)'
										: 'e.g. (< idx 3)'}
								bind:value={conditionDraft}
								class={codeInputClass}
							/>
						</div>
					{:else if settingsFor.kind === 'split'}
						<div>
							<label for="picker-collection" class={labelClass}>Items to go through</label>
							<input
								id="picker-collection"
								data-first-setting
								type="text"
								placeholder="e.g. (:items data)"
								bind:value={collectionDraft}
								class={codeInputClass}
							/>
						</div>
					{:else if settingsFor.kind === 'setState'}
						<div class="grid grid-cols-2 gap-2">
							<div>
								<label for="picker-state-k" class={labelClass}>Name</label>
								<input
									id="picker-state-k"
									data-first-setting
									type="text"
									placeholder="e.g. stage"
									bind:value={stateKeyDraft}
									class={codeInputClass}
								/>
							</div>
							<div>
								<label for="picker-state-v" class={labelClass}>Value</label>
								<input
									id="picker-state-v"
									type="text"
									placeholder="e.g. ready"
									bind:value={stateValDraft}
									class={codeInputClass}
								/>
							</div>
						</div>
					{:else if settingsFor.kind === 'embedWorkflow'}
						<div>
							<label for="picker-child-wf" class={labelClass}>Workflow to run</label>
							<input
								id="picker-child-wf"
								data-first-setting
								type="text"
								placeholder="e.g. send-invoice"
								bind:value={childWorkflowDraft}
								class={codeInputClass}
							/>
						</div>
					{/if}

					{#if errorMsg}
						<div
							role="alert"
							class="rounded-control bg-failed-surface px-3 py-2 text-micro text-failed-text"
						>
							{errorMsg}
						</div>
					{/if}
				</div>

				<div class="flex items-center justify-end gap-2 border-t border-hairline px-3 py-2">
					<Button type="button" variant="secondary" onclick={backToList}>Back</Button>
					<Button
						type="submit"
						variant="brand"
						disabled={readonly || submitting || !settingsComplete}
					>
						{submitting ? 'Adding…' : 'Add step'}
					</Button>
				</div>
			</form>
		{/if}
	</div>
{/if}
