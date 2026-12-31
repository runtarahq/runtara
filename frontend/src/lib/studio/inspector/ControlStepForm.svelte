<script lang="ts">
	// Panel sections for the steps that are not apps, AI or values: log, wait, remember, stop
	// with an error, another workflow, and the patterns (yes/no, paths, route by value, at the
	// same time, for each, repeat, if it fails). Edits apply as they are made.
	import { onDestroy, untrack, type Snippet } from 'svelte';
	import Button from '#lib/ui/Button.svelte';
	import { stepIdProblem } from '#lib/domain/step-id.js';
	import type {
		ConditionOp,
		ConditionSpec,
		ErrorCategory,
		ErrorSeverity,
		FlowGraphView,
		FlowNode,
		LispLogLevel,
		UiEdit,
		WaitForInstancesMode
	} from '../types';
	import DurationInput from './DurationInput.svelte';
	import IfItFails from './IfItFails.svelte';
	import KeyValueEditor from './KeyValueEditor.svelte';
	import PanelMore from './PanelMore.svelte';
	import PanelSection from './PanelSection.svelte';
	import {
		type KvEntry,
		buildExpressionSuggestions,
		formatCaseMatchLiteral,
		parseCaseMatchLiteral,
		toPatchNumber,
		toPatchString
	} from './inspector-helpers';
	import { branchWords } from '../words';
	import { slotReturnWords } from '../canvas/card-words';
	import {
		ADD_CLASS,
		AREA_CLASS,
		CODE_AREA_CLASS,
		CODE_FIELD_CLASS,
		DURABLE_CHOICES,
		FIELD_CLASS,
		HINT_CLASS,
		LABEL_CLASS,
		LOG_LEVEL_WORDS,
		SEVERITY_WORDS,
		createAutoApply,
		dataTypeWords,
		editHasChanges,
		literalText,
		sameList,
		sameRecord,
		textLiteral
	} from './panel-words';

	let {
		node,
		flowGraph,
		readonly = false,
		onApplyEdit,
		next,
		more
	}: {
		node: FlowNode;
		flowGraph: FlowGraphView;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		next?: Snippet;
		more?: Snippet;
	} = $props();

	const detail = $derived(node.detail);
	const suggestions = $derived(buildExpressionSuggestions(flowGraph, node));

	let idDraft = $state('');
	/** A changed reference that can't be a step id: said under the field, never applied. */
	const idProblem = $derived(
		idDraft.trim() && idDraft.trim() !== node.id ? stepIdProblem(idDraft.trim()) : null
	);
	let breakpointDraft = $state(false);
	let durableDraft = $state<'inherit' | 'true' | 'false'>('inherit');
	let timeoutMsDraft = $state('');
	let maxRetriesDraft = $state('');
	let retryDelayMsDraft = $state('');

	// Log / Error message: fixed text when it is one string, else code.
	let messageDraft = $state('');
	let messageIsText = $state(true);
	let logLevelDraft = $state<LispLogLevel>('info');
	let kvEntriesDraft = $state<KvEntry[]>([]);

	// Delay
	let durationMsDraft = $state('');

	// Error
	let errorCategoryDraft = $state<ErrorCategory>('permanent');
	let errorCodeDraft = $state('');
	let errorSeverityDraft = $state<string>('');

	// EmbedWorkflow
	let childWorkflowIdDraft = $state('');
	let childVersionDraft = $state('');

	// WaitForSignal
	let actionKeyDraft = $state('');
	let onWaitSignalVarDraft = $state('');
	let actionCorrelationDraft = $state<KvEntry[]>([]);
	let waitMessageDraft = $state('');
	let waitMessageIsText = $state(true);
	let waitAssigneeDraft = $state('');
	let waitAssigneeMode = $state<'anyone' | 'person' | 'team' | 'expr'>('anyone');
	let waitAssigneeTarget = $state('');
	let waitChoicesDraft = $state<string[]>([]);
	let waitChoiceFieldName = $state('decision');
	let newWaitChoice = $state('');
	let waitIncludeMetaDraft = $state(false);

	// WaitForInstances
	let instanceIdsDraft = $state('');
	let waitModeDraft = $state<WaitForInstancesMode>('all');
	let deadlineMsDraft = $state('');

	// If / Cond / Case / Parallel / Split / Loop / Try
	let condExprDraft = $state('');
	let ifCondMode = $state<'builder' | 'expr'>('expr');
	let ifCombinator = $state<'all' | 'any'>('all');
	type VisualRule = { fieldPath: string; op: ConditionOp; value: string };
	let ifRulesDraft = $state<VisualRule[]>([]);

	const CONDITION_OPS: Array<{ op: ConditionOp; label: string; unary?: boolean }> = [
		{ op: 'eq', label: 'equals' },
		{ op: 'neq', label: 'does not equal' },
		{ op: 'gt', label: 'is greater than' },
		{ op: 'gte', label: 'is at least' },
		{ op: 'lt', label: 'is less than' },
		{ op: 'lte', label: 'is at most' },
		{ op: 'contains', label: 'contains' },
		{ op: 'blank', label: 'is empty', unary: true },
		{ op: 'truthy', label: 'is true / set', unary: true },
		{ op: 'falsy', label: 'is false / not set', unary: true }
	];

	function parseConditionValue(raw: string): unknown {
		const trimmed = raw.trim();
		if (trimmed === 'true') return true;
		if (trimmed === 'false') return false;
		if (trimmed === 'null' || trimmed === 'nil') return null;
		if (trimmed !== '' && !Number.isNaN(Number(trimmed))) return Number(trimmed);
		return raw;
	}

	function formatConditionValue(val: unknown): string {
		if (val === null || val === undefined) return '';
		if (typeof val === 'string' || typeof val === 'number' || typeof val === 'boolean') {
			return String(val);
		}
		return JSON.stringify(val);
	}

	function extractVisualRules(spec?: ConditionSpec): {
		mode: 'builder' | 'expr';
		combinator: 'all' | 'any';
		rules: VisualRule[];
	} {
		if (!spec || spec.kind === 'raw') {
			return { mode: 'expr', combinator: 'all', rules: [] };
		}
		if (spec.kind === 'compare') {
			return {
				mode: 'builder',
				combinator: 'all',
				rules: [
					{
						fieldPath: spec.fieldPath.join('.'),
						op: spec.op,
						value: formatConditionValue(spec.value)
					}
				]
			};
		}
		const rules: VisualRule[] = [];
		for (const r of spec.rules) {
			if (r.kind !== 'compare') return { mode: 'expr', combinator: 'all', rules: [] };
			rules.push({
				fieldPath: r.fieldPath.join('.'),
				op: r.op,
				value: formatConditionValue(r.value)
			});
		}
		return { mode: 'builder', combinator: spec.kind, rules };
	}

	function buildConditionSpec(): ConditionSpec {
		const parsed: ConditionSpec[] = ifRulesDraft.map((r) => {
			const isUnary = CONDITION_OPS.find((o) => o.op === r.op)?.unary ?? false;
			const path = r.fieldPath
				.split('.')
				.map((s) => s.trim())
				.filter(Boolean);
			return {
				kind: 'compare',
				fieldPath: path.length > 0 ? path : ['data'],
				op: r.op,
				...(isUnary ? {} : { value: parseConditionValue(r.value) })
			};
		});
		if (parsed.length === 0) return { kind: 'raw', expr: 'true' };
		if (parsed.length === 1) return parsed[0];
		return { kind: ifCombinator, rules: parsed };
	}

	async function applyVisualIfCondition() {
		if (readonly || detail.kind !== 'if') return;
		await onApplyEdit({
			op: 'updateControlExpr',
			nodeId: node.id,
			conditionSpec: buildConditionSpec()
		});
	}
	let scrutineeExprDraft = $state('');
	let armStringsDraft = $state<string[]>([]);
	let itemVarDraft = $state('');
	let indexVarDraft = $state('');
	let collectionExprDraft = $state('');
	let parallelismDraft = $state('');
	let errorVarDraft = $state('');

	let errorMsg = $state<string | null>(null);
	/** Whether the step had no values in when it was selected: that section starts closed. */
	let kvEmpty = $state(true);
	let lastNodeId = '';
	let lastNodeKey = '';
	let dirty = false;
	let lastAppliedSig = '';

	function recordToEntries(rec?: Record<string, string>): KvEntry[] {
		return Object.entries(rec ?? {}).map(([key, value]) => ({ key, value }));
	}

	function entriesToRecord(entries: KvEntry[]): Record<string, string> {
		const out: Record<string, string> = {};
		for (const e of entries) {
			const k = e.key.trim();
			if (k) out[k] = e.value;
		}
		return out;
	}

	const num = (v: number | undefined) => (v !== undefined ? String(v) : '');
	const durableOf = (v: boolean | undefined) =>
		v === true ? 'true' : v === false ? 'false' : 'inherit';

	function setMessage(expr: string) {
		const text = literalText(expr);
		messageIsText = text !== null;
		messageDraft = text ?? expr;
	}

	function syncDrafts() {
		idDraft = node.id;
		errorMsg = null;
		switch (detail.kind) {
			case 'log':
				logLevelDraft = detail.level;
				setMessage(detail.message);
				kvEntriesDraft = recordToEntries(detail.context);
				breakpointDraft = detail.breakpoint;
				break;
			case 'delay':
				durationMsDraft = detail.durationMs;
				breakpointDraft = detail.breakpoint;
				break;
			case 'error':
				errorCategoryDraft = detail.category;
				errorCodeDraft = detail.code;
				setMessage(detail.message);
				errorSeverityDraft = detail.severity ?? '';
				kvEntriesDraft = recordToEntries(detail.context);
				breakpointDraft = detail.breakpoint;
				break;
			case 'setState':
				kvEntriesDraft = recordToEntries(detail.values);
				breakpointDraft = detail.breakpoint;
				break;
			case 'getState':
				breakpointDraft = detail.breakpoint;
				break;
			case 'embedWorkflow':
				childWorkflowIdDraft = detail.childWorkflowId;
				childVersionDraft = detail.childVersion;
				kvEntriesDraft = recordToEntries(detail.inputs);
				timeoutMsDraft = detail.timeoutMs ?? '';
				maxRetriesDraft = num(detail.maxRetries);
				retryDelayMsDraft = num(detail.retryDelayMs);
				durableDraft = durableOf(detail.durable);
				breakpointDraft = detail.breakpoint;
				break;
			case 'waitForSignal': {
				timeoutMsDraft = detail.timeoutMs ?? '';
				actionKeyDraft = detail.actionKey ?? '';
				onWaitSignalVarDraft = detail.onWaitSignalVar ?? '';
				actionCorrelationDraft = recordToEntries(detail.actionCorrelation);
				kvEntriesDraft = recordToEntries(detail.actionContext);
				const rawMsg = detail.message ?? '';
				const msgText = rawMsg ? literalText(rawMsg) : '';
				waitMessageIsText = !rawMsg || msgText !== null;
				waitMessageDraft = rawMsg ? (msgText ?? rawMsg) : '';
				waitAssigneeDraft = detail.assignee ?? '';
				const personMatch = /^\{\s*:person-id\s+"([^"]*)"\s*\}$/.exec(waitAssigneeDraft.trim());
				const teamMatch = /^\{\s*:team-id\s+"([^"]*)"\s*\}$/.exec(waitAssigneeDraft.trim());
				if (!waitAssigneeDraft.trim()) {
					waitAssigneeMode = 'anyone';
					waitAssigneeTarget = '';
				} else if (personMatch) {
					waitAssigneeMode = 'person';
					waitAssigneeTarget = personMatch[1];
				} else if (teamMatch) {
					waitAssigneeMode = 'team';
					waitAssigneeTarget = teamMatch[1];
				} else {
					waitAssigneeMode = 'expr';
					waitAssigneeTarget = waitAssigneeDraft;
				}
				waitIncludeMetaDraft = Boolean(detail.includeMeta);
				const schemaEntries = Object.entries(detail.responseSchema ?? {});
				const enumEntry = schemaEntries.find(([, raw]) => {
					const rec = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : null;
					return Array.isArray(rec?.enum) && rec.enum.length > 0;
				});
				if (enumEntry) {
					waitChoiceFieldName = enumEntry[0];
					const rec = enumEntry[1] as Record<string, unknown>;
					waitChoicesDraft = (rec.enum as unknown[]).map((v) => String(v));
				} else {
					waitChoiceFieldName = 'decision';
					waitChoicesDraft = [];
				}
				newWaitChoice = '';
				breakpointDraft = detail.breakpoint;
				break;
			}
			case 'waitForInstances':
				instanceIdsDraft = detail.instanceIds;
				waitModeDraft = detail.mode === 'any' ? 'any' : 'all';
				deadlineMsDraft = detail.deadlineMs ?? '';
				breakpointDraft = detail.breakpoint;
				break;
			case 'if': {
				condExprDraft = detail.condExpr;
				const parsed = extractVisualRules(detail.conditionSpec);
				ifCondMode = parsed.mode;
				ifCombinator = parsed.combinator;
				ifRulesDraft = parsed.rules;
				break;
			}
			case 'cond':
				armStringsDraft = (detail.arms ?? []).map((a) => a.testExpr);
				break;
			case 'case':
				scrutineeExprDraft = detail.scrutineeExpr;
				armStringsDraft = (detail.arms ?? []).map((a) => formatCaseMatchLiteral(a.matchValue));
				break;
			case 'parallel':
				armStringsDraft = (detail.branches ?? []).map((b) => b.name);
				break;
			case 'split':
				itemVarDraft = detail.itemVar;
				indexVarDraft = detail.indexVar ?? '';
				collectionExprDraft = detail.collectionExpr;
				parallelismDraft = detail.parallelism ?? '';
				timeoutMsDraft = detail.timeoutMs ?? '';
				maxRetriesDraft = num(detail.maxRetries);
				retryDelayMsDraft = num(detail.retryDelayMs);
				durableDraft = durableOf(detail.durable);
				breakpointDraft = detail.breakpoint;
				break;
			case 'loop':
				timeoutMsDraft = detail.timeoutMs ?? '';
				durableDraft = durableOf(detail.durable);
				breakpointDraft = detail.breakpoint;
				break;
			case 'try':
				errorVarDraft = detail.errorVar;
				armStringsDraft = (detail.catchArms ?? []).map((c) => c.condExpr);
				break;
		}
	}

	const auto = createAutoApply(commit);

	$effect.pre(() => {
		const key = `${node.id}::${JSON.stringify(detail)}`;
		if (key === lastNodeKey) return;
		const nodeChanged = node.id !== lastNodeId;
		lastNodeKey = key;
		lastNodeId = node.id;
		lastAppliedSig = '';
		if (nodeChanged) {
			auto.cancel();
			dirty = false;
		}
		if (nodeChanged || !untrack(() => dirty)) untrack(syncDrafts);
		if (nodeChanged) kvEmpty = untrack(() => kvEntriesDraft.length === 0);
	});

	onDestroy(() => auto.flushIfPending());

	/** Typing: apply after a pause. */
	function typed() {
		dirty = true;
		auto.schedule();
	}
	/** Blur: apply now. */
	function settle() {
		void auto.flush();
	}
	/** A choice or a toggle: apply now. */
	function chosen() {
		dirty = true;
		void auto.flush();
	}

	function messagePatch(current: string): string | undefined {
		const next = messageIsText ? textLiteral(messageDraft) : messageDraft;
		if (messageIsText && literalText(current) === messageDraft) return undefined;
		return next !== current ? next : undefined;
	}

	function durablePatch(current: boolean | undefined): { durable?: boolean | null } {
		const nextDurable =
			durableDraft === 'true' ? true : durableDraft === 'false' ? false : undefined;
		if (durableDraft === 'inherit') return current !== undefined ? { durable: null } : {};
		return nextDurable !== current ? { durable: nextDurable } : {};
	}

	function recordPatch<K extends string>(
		key: K,
		current: Record<string, string> | undefined,
		entries: KvEntry[]
	): Partial<Record<K, Record<string, string>>> {
		const next = entriesToRecord(entries);
		return sameRecord(current, next) ? {} : ({ [key]: next } as Record<K, Record<string, string>>);
	}

	function buildEdit(): UiEdit | null {
		const idPatch = idProblem ? undefined : toPatchString(node.id, idDraft.trim());
		const idPart = idPatch ? { id: idPatch } : {};
		const bp = (current: boolean) =>
			breakpointDraft !== current ? { breakpoint: breakpointDraft } : {};

		switch (detail.kind) {
			case 'log': {
				const msg = messagePatch(detail.message);
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...(logLevelDraft !== detail.level ? { logLevel: logLevelDraft } : {}),
					...(msg !== undefined ? { message: msg } : {}),
					...recordPatch('context', detail.context, kvEntriesDraft),
					...bp(detail.breakpoint)
				};
			}
			case 'delay':
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...(durationMsDraft.trim() !== '' && durationMsDraft !== detail.durationMs
						? { durationMs: durationMsDraft }
						: {}),
					...bp(detail.breakpoint)
				};
			case 'error': {
				const sevPatch = toPatchString(detail.severity, errorSeverityDraft);
				const msg = messagePatch(detail.message);
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...(errorCategoryDraft !== detail.category ? { errorCategory: errorCategoryDraft } : {}),
					...(errorCodeDraft !== detail.code ? { errorCode: errorCodeDraft } : {}),
					...(msg !== undefined ? { message: msg } : {}),
					...(sevPatch !== undefined ? { errorSeverity: sevPatch as ErrorSeverity | null } : {}),
					...recordPatch('context', detail.context, kvEntriesDraft),
					...bp(detail.breakpoint)
				};
			}
			case 'setState':
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...recordPatch('stateValues', detail.values, kvEntriesDraft),
					...bp(detail.breakpoint)
				};
			case 'getState':
				return { op: 'updateStepConfig', nodeId: node.id, ...idPart, ...bp(detail.breakpoint) };
			case 'embedWorkflow': {
				const timeoutPatch = toPatchString(detail.timeoutMs, timeoutMsDraft);
				const retriesPatch = toPatchNumber(detail.maxRetries, maxRetriesDraft);
				const retryDelayPatch = toPatchNumber(detail.retryDelayMs, retryDelayMsDraft);
				return {
					op: 'updateEmbedStep',
					nodeId: node.id,
					...idPart,
					...(childWorkflowIdDraft !== detail.childWorkflowId
						? { childWorkflowId: childWorkflowIdDraft }
						: {}),
					...(childVersionDraft !== detail.childVersion ? { childVersion: childVersionDraft } : {}),
					...recordPatch('inputs', detail.inputs, kvEntriesDraft),
					...(timeoutPatch !== undefined ? { timeoutMs: timeoutPatch } : {}),
					...(retriesPatch !== undefined ? { maxRetries: retriesPatch } : {}),
					...(retryDelayPatch !== undefined ? { retryDelayMs: retryDelayPatch } : {}),
					...durablePatch(detail.durable),
					...bp(detail.breakpoint)
				};
			}
			case 'waitForSignal': {
				const timeoutPatch = toPatchString(detail.timeoutMs, timeoutMsDraft);
				const actionKeyPatch = toPatchString(detail.actionKey, actionKeyDraft);
				const signalVarPatch = toPatchString(detail.onWaitSignalVar, onWaitSignalVarDraft);
				const nextWaitMsg = waitMessageDraft.trim()
					? waitMessageIsText
						? JSON.stringify(waitMessageDraft)
						: waitMessageDraft.trim()
					: '';
				const waitMessagePatch = toPatchString(detail.message, nextWaitMsg);
				const resolvedAssignee =
					waitAssigneeMode === 'anyone'
						? ''
						: waitAssigneeMode === 'person'
							? waitAssigneeTarget.trim()
								? `{:person-id ${JSON.stringify(waitAssigneeTarget.trim())}}`
								: ''
							: waitAssigneeMode === 'team'
								? waitAssigneeTarget.trim()
									? `{:team-id ${JSON.stringify(waitAssigneeTarget.trim())}}`
									: ''
								: waitAssigneeTarget.trim();
				const waitAssigneePatch = toPatchString(detail.assignee, resolvedAssignee);
				const includeMetaPatch =
					waitIncludeMetaDraft !== Boolean(detail.includeMeta)
						? waitIncludeMetaDraft
							? true
							: null
						: undefined;
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...(timeoutPatch !== undefined ? { timeoutMs: timeoutPatch } : {}),
					...(waitMessagePatch !== undefined ? { waitMessage: waitMessagePatch } : {}),
					...(waitAssigneePatch !== undefined ? { waitAssignee: waitAssigneePatch } : {}),
					...(includeMetaPatch !== undefined ? { includeMeta: includeMetaPatch } : {}),
					...(actionKeyPatch !== undefined ? { actionKey: actionKeyPatch } : {}),
					...(signalVarPatch !== undefined ? { onWaitSignalVar: signalVarPatch } : {}),
					...recordPatch('actionCorrelation', detail.actionCorrelation, actionCorrelationDraft),
					...recordPatch('actionContext', detail.actionContext, kvEntriesDraft),
					...bp(detail.breakpoint)
				};
			}
			case 'waitForInstances': {
				const deadlinePatch = toPatchString(detail.deadlineMs, deadlineMsDraft);
				return {
					op: 'updateStepConfig',
					nodeId: node.id,
					...idPart,
					...(instanceIdsDraft !== detail.instanceIds ? { instanceIds: instanceIdsDraft } : {}),
					...(waitModeDraft !== detail.mode ? { waitMode: waitModeDraft } : {}),
					...(deadlinePatch !== undefined ? { deadlineMs: deadlinePatch } : {}),
					...bp(detail.breakpoint)
				};
			}
			case 'if':
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...(condExprDraft !== detail.condExpr ? { condExpr: condExprDraft } : {})
				};
			case 'cond': {
				const current = (detail.arms ?? []).map((a) => a.testExpr);
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...(sameList(current, armStringsDraft) ? {} : { armTests: [...armStringsDraft] })
				};
			}
			case 'case': {
				const current = (detail.arms ?? []).map((a) => formatCaseMatchLiteral(a.matchValue));
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...(scrutineeExprDraft !== detail.scrutineeExpr
						? { scrutineeExpr: scrutineeExprDraft }
						: {}),
					...(sameList(current, armStringsDraft)
						? {}
						: { caseMatchValues: armStringsDraft.map(parseCaseMatchLiteral) })
				};
			}
			case 'parallel': {
				const current = (detail.branches ?? []).map((b) => b.name);
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...(sameList(current, armStringsDraft) ? {} : { branchNames: [...armStringsDraft] })
				};
			}
			case 'split': {
				const indexPatch = toPatchString(detail.indexVar, indexVarDraft);
				const parPatch = toPatchString(detail.parallelism, parallelismDraft);
				const timeoutPatch = toPatchString(detail.timeoutMs, timeoutMsDraft);
				const retriesPatch = toPatchNumber(detail.maxRetries, maxRetriesDraft);
				const retryDelayPatch = toPatchNumber(detail.retryDelayMs, retryDelayMsDraft);
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...idPart,
					...(itemVarDraft !== detail.itemVar ? { itemVar: itemVarDraft } : {}),
					...(indexPatch !== undefined ? { indexVar: indexPatch } : {}),
					...(collectionExprDraft !== detail.collectionExpr
						? { collectionExpr: collectionExprDraft }
						: {}),
					...(parPatch !== undefined ? { parallelism: parPatch } : {}),
					...(timeoutPatch !== undefined ? { timeoutMs: timeoutPatch } : {}),
					...(retriesPatch !== undefined ? { maxRetries: retriesPatch } : {}),
					...(retryDelayPatch !== undefined ? { retryDelayMs: retryDelayPatch } : {}),
					...durablePatch(detail.durable),
					...bp(detail.breakpoint)
				};
			}
			case 'loop': {
				// A loop's bindings, condition and recur are its source; only its settings edit here.
				const timeoutPatch = toPatchString(detail.timeoutMs, timeoutMsDraft);
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...idPart,
					...(timeoutPatch !== undefined ? { timeoutMs: timeoutPatch } : {}),
					...durablePatch(detail.durable),
					...bp(detail.breakpoint)
				};
			}
			case 'try': {
				const current = (detail.catchArms ?? []).map((c) => c.condExpr);
				return {
					op: 'updateControlExpr',
					nodeId: node.id,
					...(errorVarDraft !== detail.errorVar ? { errorVar: errorVarDraft } : {}),
					...(sameList(current, armStringsDraft) ? {} : { catchConds: [...armStringsDraft] })
				};
			}
		}
		return null;
	}

	async function commit() {
		dirty = false;
		// The drafts belong to the step they were made for; a step switch may arrive first.
		if (node.id !== lastNodeId) return;
		if (readonly) return;
		const edit = buildEdit();
		if (!editHasChanges(edit)) return;
		const sig = JSON.stringify(edit);
		if (sig === lastAppliedSig) return;
		lastAppliedSig = sig;
		errorMsg = null;
		const ok = await onApplyEdit(edit);
		if (!ok) errorMsg = 'That change could not be made. Check what was typed.';
	}

	function setArm(idx: number, value: string) {
		armStringsDraft = armStringsDraft.map((v, i) => (i === idx ? value : v));
		typed();
	}

	function collectExistingStepIds(): Record<string, true> {
		const ids: Record<string, true> = {};
		for (const name of armStringsDraft) {
			if (name) ids[name] = true;
		}
		for (const n of flowGraph.nodes) {
			ids[n.id] = true;
			if (n.runtimeStepId) ids[n.runtimeStepId] = true;
			for (const alt of n.altRuntimeStepIds ?? []) ids[alt] = true;
			if (n.detail.kind === 'parallel') {
				for (const br of n.detail.branches ?? []) {
					ids[br.name] = true;
				}
			}
		}
		return ids;
	}

	function nextParallelBranchName(): string {
		const used = collectExistingStepIds();
		let idx = armStringsDraft.length + 1;
		while (Object.prototype.hasOwnProperty.call(used, `branch-${idx}`)) {
			idx += 1;
		}
		return `branch-${idx}`;
	}

	const isPureVisualSplit = $derived(detail.kind === 'split' && !node.runtimeStepId);

	const showStepIdField = $derived(
		detail.kind !== 'if' &&
			detail.kind !== 'cond' &&
			detail.kind !== 'case' &&
			detail.kind !== 'parallel' &&
			detail.kind !== 'try' &&
			!isPureVisualSplit
	);

	const breakpointState = $derived(
		detail.kind === 'log' ||
			detail.kind === 'delay' ||
			detail.kind === 'error' ||
			detail.kind === 'setState' ||
			detail.kind === 'getState' ||
			detail.kind === 'embedWorkflow' ||
			detail.kind === 'waitForSignal' ||
			detail.kind === 'waitForInstances' ||
			(detail.kind === 'split' && !isPureVisualSplit) ||
			detail.kind === 'loop'
			? breakpointDraft
			: null
	);

	const slotReturnEntries = $derived(
		Object.entries(node.slotReturns ?? {}).map(([slot, ret]) => ({
			slot,
			label:
				slot === 'body'
					? detail.kind === 'try'
						? 'Steps'
						: 'Each item'
					: slot === 'catch:else'
						? 'If it fails'
						: slot.startsWith('catch:')
							? `Error path ${Number(slot.slice(6)) + 1}`
							: slot.startsWith('branch:')
								? slot.slice(7)
								: slot.startsWith('arm:')
									? `Path ${Number(slot.slice(4)) + 1}`
									: branchWords(slot),
			summary: slotReturnWords(ret.exprSource),
			exprSource: ret.exprSource
		}))
	);

	const responseFields = $derived(
		detail.kind === 'waitForSignal'
			? Object.entries(detail.responseSchema ?? {}).map(([name, raw]) => ({
					name,
					type:
						raw && typeof raw === 'object' && 'type' in (raw as Record<string, unknown>)
							? String((raw as Record<string, unknown>).type)
							: ''
				}))
			: []
	);

	function convertRawResponseSchema(
		rawSchema?: Record<string, unknown>
	): Record<string, import('../types').SchemaFieldInput> {
		const out: Record<string, import('../types').SchemaFieldInput> = {};
		for (const [k, raw] of Object.entries(rawSchema ?? {})) {
			if (!raw || typeof raw !== 'object' || Array.isArray(raw)) continue;
			const r = raw as Record<string, unknown>;
			out[k] = {
				type: (typeof r.type === 'string' ? r.type : 'string') as import('../types').DataType,
				required: Boolean(r.required),
				description: typeof r.description === 'string' ? r.description : null,
				enum: Array.isArray(r.enum) ? r.enum : null
			};
		}
		return out;
	}

	async function applyWaitChoices(choices: string[]) {
		if (readonly || detail.kind !== 'waitForSignal') return;
		const cleaned = choices.map((c) => c.trim()).filter(Boolean);
		waitChoicesDraft = cleaned;
		const schema = convertRawResponseSchema(detail.responseSchema);
		if (cleaned.length > 0) {
			schema[waitChoiceFieldName] = {
				...(schema[waitChoiceFieldName] ?? { type: 'string' }),
				type: 'string',
				required: true,
				enum: cleaned
			};
		} else {
			delete schema[waitChoiceFieldName];
		}
		await onApplyEdit({
			op: 'updateStepConfig',
			nodeId: node.id,
			responseSchema: schema
		});
	}

	function addWaitChoice() {
		const val = newWaitChoice.trim();
		if (!val || waitChoicesDraft.includes(val)) return;
		newWaitChoice = '';
		void applyWaitChoices([...waitChoicesDraft, val]);
	}
</script>

{#snippet messageField(id: string, label: string)}
	<div>
		<label for={id} class={LABEL_CLASS}>{label}</label>
		<textarea
			{id}
			rows={2}
			disabled={readonly}
			bind:value={messageDraft}
			oninput={typed}
			onblur={settle}
			class={messageIsText ? AREA_CLASS : CODE_AREA_CLASS}></textarea>
		{#if !messageIsText}
			<p class={HINT_CLASS}>Put together from values when the step runs.</p>
		{/if}
	</div>
{/snippet}

{#snippet armList(
	label: string,
	addLabel: string,
	onAdd: () => void,
	armLabel: (i: number) => string,
	removeLabel: (i: number, v: string) => string,
	minArms: number,
	mono: boolean
)}
	<div class="space-y-1.5">
		<div class="flex items-center justify-between">
			<span class="text-meta text-secondary">{label}</span>
			{#if !readonly}
				<button type="button" class={ADD_CLASS} onclick={onAdd}>{addLabel}</button>
			{/if}
		</div>
		{#each armStringsDraft as armValue, idx (idx)}
			<div class="flex items-center gap-1.5">
				<input
					type="text"
					aria-label={armLabel(idx)}
					disabled={readonly}
					value={armValue}
					oninput={(e) => setArm(idx, e.currentTarget.value)}
					onblur={settle}
					class={mono ? CODE_FIELD_CLASS : FIELD_CLASS}
				/>
				{#if !readonly && armStringsDraft.length > minArms}
					<button
						type="button"
						aria-label={removeLabel(idx, armValue)}
						class="flex size-8 shrink-0 items-center justify-center text-support text-muted hover:text-failed-text"
						onclick={() =>
							void onApplyEdit(
								detail.kind === 'parallel'
									? { op: 'removeParallelBranch', nodeId: node.id, branchName: armValue }
									: { op: 'updateControlExpr', nodeId: node.id, removeArmIndex: idx }
							)}
					>
						×
					</button>
				{/if}
			</div>
		{/each}
	</div>
{/snippet}

<div data-testid="inspector-control-form">
	<!-- What it does -->
	{#if detail.kind === 'log'}
		<PanelSection title="What it does">
			<div>
				<label for="log-level" class={LABEL_CLASS}>Kind of entry</label>
				<select
					id="log-level"
					disabled={readonly}
					bind:value={logLevelDraft}
					onchange={chosen}
					class={FIELD_CLASS}
				>
					{#each Object.entries(LOG_LEVEL_WORDS) as [value, words] (value)}
						<option {value}>{words}</option>
					{/each}
				</select>
			</div>
			{@render messageField('log-message', 'Message')}
		</PanelSection>
		<PanelSection title="Values in" collapsible={kvEmpty} open={!kvEmpty} summary="none">
			<KeyValueEditor
				label="Extra details"
				bind:entries={kvEntriesDraft}
				{readonly}
				keyPlaceholder="name"
				valuePlaceholder="value"
				{suggestions}
				onchange={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'delay'}
		<PanelSection title="What it does">
			<DurationInput
				id="delay-duration"
				label="Waits for"
				bind:value={durationMsDraft}
				{readonly}
				oninput={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'error'}
		<PanelSection title="What it does">
			<div>
				<label for="err-code" class={LABEL_CLASS}>Error code</label>
				<input
					id="err-code"
					type="text"
					disabled={readonly}
					bind:value={errorCodeDraft}
					oninput={typed}
					onblur={settle}
					class={FIELD_CLASS}
				/>
			</div>
			{@render messageField('err-message', 'Message')}
			<div class="grid grid-cols-2 gap-2">
				<div>
					<label for="err-cat" class={LABEL_CLASS}>Kind</label>
					<select
						id="err-cat"
						disabled={readonly}
						bind:value={errorCategoryDraft}
						onchange={chosen}
						class={FIELD_CLASS}
					>
						<option value="transient">Temporary</option>
						<option value="permanent">Permanent</option>
					</select>
				</div>
				<div>
					<label for="err-sev" class={LABEL_CLASS}>Severity</label>
					<select
						id="err-sev"
						disabled={readonly}
						bind:value={errorSeverityDraft}
						onchange={chosen}
						class={FIELD_CLASS}
					>
						<option value="">Default</option>
						{#each Object.entries(SEVERITY_WORDS) as [value, words] (value)}
							<option {value}>{words}</option>
						{/each}
					</select>
				</div>
			</div>
		</PanelSection>
		<PanelSection title="Values in" collapsible={kvEmpty} open={!kvEmpty} summary="none">
			<KeyValueEditor
				label="Details"
				bind:entries={kvEntriesDraft}
				{readonly}
				keyPlaceholder="name"
				valuePlaceholder="value"
				{suggestions}
				onchange={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'setState'}
		<PanelSection title="What it does">
			<p class="text-support text-secondary">Remembers these values for later in this run.</p>
		</PanelSection>
		<PanelSection title="Values in" collapsible={kvEmpty} open={!kvEmpty} summary="none">
			<KeyValueEditor
				label="Values to remember"
				bind:entries={kvEntriesDraft}
				{readonly}
				keyPlaceholder="name"
				valuePlaceholder="value"
				{suggestions}
				onchange={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'getState'}
		<PanelSection title="What it does">
			<p class="text-support text-secondary">Reads the values remembered earlier in this run.</p>
		</PanelSection>
	{:else if detail.kind === 'embedWorkflow'}
		<PanelSection title="What it uses">
			<div>
				<label for="embed-wf-id" class={LABEL_CLASS}>Workflow</label>
				<input
					id="embed-wf-id"
					type="text"
					disabled={readonly}
					bind:value={childWorkflowIdDraft}
					oninput={typed}
					onblur={settle}
					class={FIELD_CLASS}
				/>
			</div>
			<div>
				<label for="embed-wf-ver" class={LABEL_CLASS}>Version</label>
				<input
					id="embed-wf-ver"
					type="text"
					disabled={readonly}
					placeholder="Latest published"
					bind:value={childVersionDraft}
					oninput={typed}
					onblur={settle}
					class={FIELD_CLASS}
				/>
			</div>
		</PanelSection>
		<PanelSection title="Values in" collapsible={kvEmpty} open={!kvEmpty} summary="none">
			<KeyValueEditor
				label="Its inputs"
				bind:entries={kvEntriesDraft}
				{readonly}
				keyPlaceholder="input"
				valuePlaceholder="value"
				{suggestions}
				onchange={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'waitForSignal'}
		<PanelSection title="What it does">
			<p class="text-support text-secondary">Waits until a person or system answers.</p>
			<div>
				<label for="sig-message" class={LABEL_CLASS}>Question or instructions</label>
				<textarea
					id="sig-message"
					rows={2}
					disabled={readonly}
					placeholder="e.g. Approve payment before sending?"
					bind:value={waitMessageDraft}
					oninput={typed}
					onblur={settle}
					data-testid="wait-message-input"
					class={waitMessageIsText ? AREA_CLASS : CODE_AREA_CLASS}></textarea>
			</div>
			<div>
				<span class={LABEL_CLASS}>Answer choices</span>
				{#if waitChoicesDraft.length > 0}
					<div class="mt-1 flex flex-wrap gap-1.5" data-testid="wait-choices-list">
						{#each waitChoicesDraft as choice (choice)}
							<span
								class="inline-flex items-center gap-1 rounded-full border border-hairline bg-tint px-2.5 py-0.5 text-meta text-ink"
							>
								{choice}
								{#if !readonly}
									<button
										type="button"
										aria-label={`Remove choice ${choice}`}
										class="text-muted hover:text-failed-text"
										onclick={() =>
											void applyWaitChoices(waitChoicesDraft.filter((c) => c !== choice))}
									>
										×
									</button>
								{/if}
							</span>
						{/each}
					</div>
				{:else}
					<p class="mt-1 text-meta text-muted">
						No buttons yet — add choices like Approve and Reject.
					</p>
				{/if}
				{#if !readonly}
					<div class="mt-2 flex flex-wrap items-center gap-1.5">
						{#if waitChoicesDraft.length === 0}
							<Button
								type="button"
								variant="secondary"
								onclick={() => void applyWaitChoices(['approve', 'reject'])}
								testid="wait-preset-approve-reject"
							>
								Approve / Reject
							</Button>
						{/if}
						<input
							type="text"
							placeholder="Add a choice…"
							bind:value={newWaitChoice}
							onkeydown={(e) => {
								if (e.key === 'Enter') {
									e.preventDefault();
									addWaitChoice();
								}
							}}
							data-testid="wait-choice-input"
							class="{FIELD_CLASS} flex-1"
						/>
						<Button
							type="button"
							variant="secondary"
							disabled={!newWaitChoice.trim()}
							onclick={addWaitChoice}
							testid="wait-choice-add"
						>
							Add
						</Button>
					</div>
				{/if}
			</div>
			<div>
				<label for="sig-assignee-mode" class={LABEL_CLASS}>Assign to</label>
				<div class="flex gap-1.5">
					<select
						id="sig-assignee-mode"
						disabled={readonly}
						bind:value={waitAssigneeMode}
						onchange={() => {
							if (waitAssigneeMode === 'anyone') waitAssigneeTarget = '';
							chosen();
						}}
						data-testid="wait-assignee-mode"
						class="h-8 rounded-control border border-line bg-white px-2 text-support"
					>
						<option value="anyone">Anyone</option>
						<option value="person">A person</option>
						<option value="team">A team</option>
						{#if waitAssigneeMode === 'expr'}
							<option value="expr">Custom expression</option>
						{/if}
					</select>
					{#if waitAssigneeMode !== 'anyone'}
						<input
							id="sig-assignee"
							type="text"
							disabled={readonly}
							placeholder={waitAssigneeMode === 'team' ? 'Team name or ID' : 'Person name or ID'}
							bind:value={waitAssigneeTarget}
							oninput={typed}
							onblur={settle}
							data-testid="wait-assignee-input"
							class="{waitAssigneeMode === 'expr' ? CODE_FIELD_CLASS : FIELD_CLASS} flex-1"
						/>
					{/if}
				</div>
				<p class={HINT_CLASS}>Choose who sees this request first in Waiting on you.</p>
			</div>
			<DurationInput
				id="sig-timeout"
				label="Time limit"
				placeholder="none"
				bind:value={timeoutMsDraft}
				{readonly}
				oninput={typed}
				oncommit={settle}
			/>
		</PanelSection>
		{#if kvEntriesDraft.length > 0 || !readonly}
			<PanelSection title="Values in" collapsible={kvEmpty} open={!kvEmpty} summary="none">
				<KeyValueEditor
					label="Details sent with the request"
					bind:entries={kvEntriesDraft}
					{readonly}
					keyPlaceholder="name"
					valuePlaceholder="value"
					{suggestions}
					onchange={typed}
					oncommit={settle}
				/>
			</PanelSection>
		{/if}
		{#if responseFields.length > 0}
			<PanelSection title="What it returns">
				<ul class="space-y-1">
					{#each responseFields as f (f.name)}
						<li class="flex justify-between gap-3 text-support">
							<span class="text-ink">{f.name}</span>
							<span class="text-secondary">{dataTypeWords(f.type)}</span>
						</li>
					{/each}
				</ul>
			</PanelSection>
		{/if}
	{:else if detail.kind === 'waitForInstances'}
		<PanelSection title="What it does">
			<div>
				<label for="wfi-ids" class={LABEL_CLASS}>Runs to wait for</label>
				<input
					id="wfi-ids"
					type="text"
					disabled={readonly}
					bind:value={instanceIdsDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
			</div>
			<div>
				<label for="wfi-mode" class={LABEL_CLASS}>Carries on when</label>
				<select
					id="wfi-mode"
					disabled={readonly}
					bind:value={waitModeDraft}
					onchange={chosen}
					class={FIELD_CLASS}
				>
					<option value="all">All of them have finished</option>
					<option value="any">The first one has finished</option>
				</select>
			</div>
			<DurationInput
				id="wfi-deadline"
				label="Time limit"
				placeholder="none"
				bind:value={deadlineMsDraft}
				{readonly}
				oninput={typed}
				oncommit={settle}
			/>
		</PanelSection>
	{:else if detail.kind === 'if'}
		<PanelSection title="What it does">
			<div class="flex items-center justify-between gap-2">
				<span class={LABEL_CLASS}>Goes Yes when</span>
				{#if !readonly}
					<button
						type="button"
						class="text-meta text-link hover:text-link-hover"
						data-testid="if-toggle-mode"
						onclick={() => {
							if (ifCondMode === 'builder') {
								ifCondMode = 'expr';
							} else {
								if (ifRulesDraft.length === 0) {
									ifRulesDraft = [{ fieldPath: 'data.status', op: 'eq', value: 'approved' }];
								}
								ifCondMode = 'builder';
							}
						}}
					>
						{ifCondMode === 'builder' ? 'Edit as expression' : 'Use rule builder'}
					</button>
				{/if}
			</div>
			{#if ifCondMode === 'builder'}
				<div class="space-y-2" data-testid="if-condition-builder">
					{#if ifRulesDraft.length > 1}
						<div class="flex items-center gap-2 text-meta text-secondary">
							<span>Match</span>
							<select
								aria-label="Rule combinator"
								disabled={readonly}
								bind:value={ifCombinator}
								onchange={() => void applyVisualIfCondition()}
								class="h-7 rounded-control border border-line bg-white px-2 text-meta"
							>
								<option value="all">all rules (AND)</option>
								<option value="any">any rule (OR)</option>
							</select>
						</div>
					{/if}
					{#each ifRulesDraft as rule, idx (idx)}
						{@const isUnary = CONDITION_OPS.find((o) => o.op === rule.op)?.unary ?? false}
						<div
							class="space-y-1.5 rounded-control border border-hairline bg-tint p-2"
							data-testid="if-rule-row"
						>
							<div class="flex items-center gap-1.5">
								<input
									type="text"
									aria-label="Field path"
									placeholder="e.g. data.amount"
									disabled={readonly}
									bind:value={rule.fieldPath}
									onblur={() => void applyVisualIfCondition()}
									data-testid="if-rule-field"
									class="{FIELD_CLASS} flex-1"
								/>
								{#if !readonly && ifRulesDraft.length > 1}
									<button
										type="button"
										aria-label="Remove rule"
										class="text-muted hover:text-failed-text"
										onclick={() => {
											ifRulesDraft = ifRulesDraft.filter((_, i) => i !== idx);
											void applyVisualIfCondition();
										}}
									>
										×
									</button>
								{/if}
							</div>
							<div class="flex gap-1.5">
								<select
									aria-label="Comparison operator"
									disabled={readonly}
									bind:value={rule.op}
									onchange={() => void applyVisualIfCondition()}
									data-testid="if-rule-op"
									class="h-8 rounded-control border border-line bg-white px-2 text-support"
								>
									{#each CONDITION_OPS as opt (opt.op)}
										<option value={opt.op}>{opt.label}</option>
									{/each}
								</select>
								{#if !isUnary}
									<input
										type="text"
										aria-label="Comparison value"
										placeholder="Value"
										disabled={readonly}
										bind:value={rule.value}
										onblur={() => void applyVisualIfCondition()}
										data-testid="if-rule-value"
										class="{FIELD_CLASS} flex-1"
									/>
								{/if}
							</div>
						</div>
					{/each}
					{#if !readonly}
						<button
							type="button"
							class={ADD_CLASS}
							data-testid="if-rule-add"
							onclick={() => {
								ifRulesDraft = [...ifRulesDraft, { fieldPath: 'data.', op: 'eq', value: '' }];
							}}
						>
							+ Add rule
						</button>
					{/if}
					<p class={HINT_CLASS}>Otherwise it goes No.</p>
				</div>
			{:else}
				<div>
					<textarea
						id="if-cond"
						aria-label="Goes Yes when"
						rows={2}
						disabled={readonly}
						bind:value={condExprDraft}
						oninput={typed}
						onblur={settle}
						class={CODE_AREA_CLASS}></textarea>
					<p class={HINT_CLASS}>Otherwise it goes No.</p>
				</div>
			{/if}
		</PanelSection>
	{:else if detail.kind === 'cond'}
		<PanelSection title="What it does">
			{@render armList(
				'Paths, checked in order; the first that holds is taken',
				'+ Add a condition',
				() => void onApplyEdit({ op: 'addCondArm', nodeId: node.id }),
				(i) => `Path ${i + 1} is taken when`,
				(i) => `Remove path ${i + 1}`,
				1,
				true
			)}
		</PanelSection>
	{:else if detail.kind === 'case'}
		<PanelSection title="What it does">
			<div>
				<label for="case-scrutinee" class={LABEL_CLASS}>Value to route by</label>
				<input
					id="case-scrutinee"
					type="text"
					disabled={readonly}
					bind:value={scrutineeExprDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
			</div>
			{@render armList(
				'Cases, checked top to bottom',
				'+ Add a case',
				() => void onApplyEdit({ op: 'addCaseArm', nodeId: node.id }),
				(i) => `Case ${i + 1} matches`,
				(i) => `Remove case ${i + 1}`,
				1,
				false
			)}
		</PanelSection>
	{:else if detail.kind === 'parallel'}
		<PanelSection title="What it does">
			{@render armList(
				'Branches that run at the same time',
				'+ Add branch',
				() =>
					void onApplyEdit({
						op: 'addParallelBranch',
						nodeId: node.id,
						branchName: nextParallelBranchName()
					}),
				(i) => `Branch ${i + 1} name`,
				(_i, v) => `Remove branch ${v}`,
				1,
				false
			)}
		</PanelSection>
	{:else if detail.kind === 'split'}
		<PanelSection title="What it does">
			<div>
				<label for="split-collection" class={LABEL_CLASS}>For each item in</label>
				<input
					id="split-collection"
					type="text"
					disabled={readonly || isPureVisualSplit}
					bind:value={collectionExprDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
				{#if isPureVisualSplit}
					<p class={HINT_CLASS}>
						Pure map over items — edit this collection expression in the code.
					</p>
				{/if}
			</div>
			{#if !isPureVisualSplit}
				<div>
					<label for="split-par" class={LABEL_CLASS}>At most at once</label>
					<input
						id="split-par"
						type="text"
						disabled={readonly}
						placeholder="one by one"
						bind:value={parallelismDraft}
						oninput={typed}
						onblur={settle}
						class={FIELD_CLASS}
					/>
				</div>
			{/if}
		</PanelSection>
	{:else if detail.kind === 'loop'}
		<PanelSection title="What it does">
			<p class="text-support text-secondary">
				Repeats its steps, starting each round from what the last one passed on, until it stops. How
				it repeats is written in the code.
			</p>
			{#if detail.bindings.length > 0}
				<dl class="space-y-1" data-testid="loop-bindings">
					{#each detail.bindings as b (b.pattern)}
						<div class="flex items-baseline gap-2">
							<dt class="shrink-0 font-mono text-meta text-ink">{b.pattern}</dt>
							<dd class="min-w-0 truncate font-mono text-meta text-muted">
								starts as {b.initExpr}
							</dd>
						</div>
					{/each}
				</dl>
			{/if}
		</PanelSection>
	{:else if detail.kind === 'try'}
		<PanelSection title="What it does">
			<p class="text-support text-secondary">
				Runs its steps. If one fails, it takes the first error path that matches.
			</p>
			{@render armList(
				'Paths for specific errors',
				'+ Add a path for a specific error',
				() => void onApplyEdit({ op: 'addTryCatchArm', nodeId: node.id }),
				(i) => `Error path ${i + 1} is taken when`,
				(i) => `Remove error path ${i + 1}`,
				0,
				true
			)}
		</PanelSection>
	{/if}

	{#if slotReturnEntries.length > 0}
		<PanelSection title="Path return values">
			<dl class="space-y-2" data-testid="inspector-slot-returns">
				{#each slotReturnEntries as item (item.slot)}
					<div class="rounded-control border border-hairline bg-tint/70 px-2.5 py-1.5">
						<dt class="flex items-center justify-between gap-2 text-2xs font-medium text-secondary">
							<span>{item.label}</span>
							<span class="text-muted">{item.summary}</span>
						</dt>
						<dd class="mt-1 overflow-x-auto font-mono text-2xs text-ink">
							{item.exprSource}
						</dd>
					</div>
				{/each}
			</dl>
		</PanelSection>
	{/if}

	{@render next?.()}

	{#if detail.kind === 'if' && detail.hasElse && !readonly}
		<div class="border-b border-hairline px-4 py-2">
			<button
				type="button"
				class="text-meta text-secondary hover:text-failed-text"
				onclick={() =>
					void onApplyEdit({ op: 'updateControlExpr', nodeId: node.id, removeElse: true })}
			>
				Remove the No path
			</button>
		</div>
	{/if}

	<!-- If it fails -->
	{#if detail.kind === 'embedWorkflow'}
		<IfItFails
			idPrefix="embed"
			bind:retries={maxRetriesDraft}
			bind:retryDelay={retryDelayMsDraft}
			bind:timeLimit={timeoutMsDraft}
			{readonly}
			oninput={typed}
			oncommit={settle}
		/>
	{:else if detail.kind === 'split' && !isPureVisualSplit}
		<IfItFails
			idPrefix="split"
			bind:retries={maxRetriesDraft}
			bind:retryDelay={retryDelayMsDraft}
			bind:timeLimit={timeoutMsDraft}
			{readonly}
			oninput={typed}
			oncommit={settle}
		/>
	{:else if detail.kind === 'loop'}
		<IfItFails
			idPrefix="loop"
			showRetries={false}
			bind:timeLimit={timeoutMsDraft}
			{readonly}
			oninput={typed}
			oncommit={settle}
		/>
	{/if}

	{#if errorMsg}
		<p
			role="alert"
			class="mx-4 my-2 rounded-control bg-failed-surface px-2.5 py-1.5 text-meta text-failed-text"
		>
			{errorMsg}
		</p>
	{/if}

	<PanelMore
		breakpoint={breakpointState}
		{readonly}
		onBreakpoint={(v: boolean) => {
			breakpointDraft = v;
			chosen();
		}}
		{more}
	>
		{#if detail.kind === 'waitForSignal'}
			<div>
				<label for="sig-action-key" class={LABEL_CLASS}>Answer key</label>
				<input
					id="sig-action-key"
					type="text"
					disabled={readonly}
					bind:value={actionKeyDraft}
					oninput={typed}
					onblur={settle}
					class={FIELD_CLASS}
				/>
				<p class={HINT_CLASS}>Who answers uses this to find the request.</p>
			</div>
			<KeyValueEditor
				label="Match answers by"
				bind:entries={actionCorrelationDraft}
				{readonly}
				keyPlaceholder="name"
				valuePlaceholder="value"
				{suggestions}
				onchange={typed}
				oncommit={settle}
			/>
			<div>
				<label for="sig-onwait-var" class={LABEL_CLASS}>
					Name for the request in “Before waiting” steps
				</label>
				<input
					id="sig-onwait-var"
					type="text"
					disabled={readonly}
					bind:value={onWaitSignalVarDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
			</div>
		{:else if detail.kind === 'split'}
			<div class="grid grid-cols-2 gap-2">
				<div>
					<label for="split-item" class={LABEL_CLASS}>Name for each item</label>
					<input
						id="split-item"
						type="text"
						disabled={readonly || isPureVisualSplit}
						bind:value={itemVarDraft}
						oninput={typed}
						onblur={settle}
						class={CODE_FIELD_CLASS}
					/>
				</div>
				<div>
					<label for="split-index" class={LABEL_CLASS}>Name for its position</label>
					<input
						id="split-index"
						type="text"
						disabled={readonly || isPureVisualSplit}
						bind:value={indexVarDraft}
						oninput={typed}
						onblur={settle}
						class={CODE_FIELD_CLASS}
					/>
				</div>
			</div>
		{:else if detail.kind === 'try'}
			<div>
				<label for="try-err-var" class={LABEL_CLASS}>Name for the error</label>
				<input
					id="try-err-var"
					type="text"
					disabled={readonly}
					bind:value={errorVarDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
			</div>
		{/if}
		{#if detail.kind === 'embedWorkflow' || (detail.kind === 'split' && !isPureVisualSplit) || detail.kind === 'loop'}
			<div>
				<label for="ctrl-durable" class={LABEL_CLASS}>Keep progress if the server restarts</label>
				<select
					id="ctrl-durable"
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
		{/if}
		{#if showStepIdField}
			<div>
				<label for="ctrl-step-id" class={LABEL_CLASS}>Reference</label>
				<input
					id="ctrl-step-id"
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
		{/if}
	</PanelMore>
</div>
