import type {
	AskAPersonStep,
	AskWarningOp,
	Assignee,
	Decision,
	ExecutionPlan,
	ExecutionStep,
	Id,
	MappingValue,
	PreviewQuestionRequest,
	RunDetail,
	RunStep,
	SchemaField,
	ValidationProblem
} from '#lib/api/types.js';
import { humanise, maskQuestionTemplate } from '#lib/domain/decisions.js';
import { clock, duration } from '#lib/domain/format.js';
import { normalizeStepId, STEP_ID_MAX } from '#lib/domain/step-id.js';
import {
	availableValuesAt,
	type AvailableValueEntry,
	type AvailableValueScope,
	type EdgeInsertTarget
} from './graph.js';
import { clonePlain, normalizeBuiltinStepId } from './values.js';

function strVal(v: unknown): string {
	if (v === null || v === undefined) return '';
	if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') return String(v);
	return JSON.stringify(v);
}

export type AskPersonMode = 'choice' | 'yesno' | 'form';

export interface AskPersonFact {
	id: string;
	key: string;
	label: string;
	value: string;
}

export interface AskPersonAnswer {
	id: string;
	value: string;
	label: string;
	effect: string;
	next: Id | null;
}

export type AskFormFieldType = 'string' | 'textarea' | 'number' | 'boolean' | 'select';

export interface AskPersonFormField {
	id: string;
	key: string;
	label: string;
	fieldType: AskFormFieldType;
	required: boolean;
	optionsText: string;
}

export interface AskPersonWarning {
	fact: string;
	op: AskWarningOp;
	value: string;
	text: string;
}

export interface AskPersonModel {
	stepId: Id;
	actionKey: string;
	started: boolean;
	mode: AskPersonMode;
	question: string;
	why: string;
	facts: AskPersonFact[];
	answers: AskPersonAnswer[];
	defaultAnswer: string | null;
	formFields: AskPersonFormField[];
	assignee: Assignee | null;
	within: number | null;
	onTimeout: 'remind' | 'fail';
	warning: AskPersonWarning | null;
	onWait: Id | null;
	switchStepId: Id | null;
	fallbackNext: Id | null;
}

export interface RunValueToken {
	key: string;
	label: string;
	previewValue: string | null;
	entry?: AvailableValueEntry;
}

export interface AskPersonBranchInfo {
	caseIndex: number;
	value: string;
	label: string;
	targetStepId: Id | null;
	targetStep: ExecutionStep | null;
	insertTarget: EdgeInsertTarget | null;
}

export interface AskPersonBranchesResult {
	switchStepId: Id | null;
	branches: AskPersonBranchInfo[];
	defaultCaseStepId: Id | null;
}

export const WITHIN_PRESETS: readonly { label: string; ms: number | null }[] = [
	{ label: '4 hours', ms: 4 * 3_600_000 },
	{ label: '1 day', ms: 24 * 3_600_000 },
	{ label: '2 days', ms: 48 * 3_600_000 },
	{ label: 'No limit', ms: null }
];

export const ASK_WARNING_OPERATORS: readonly {
	op: AskWarningOp;
	label: string;
	needsValue: boolean;
}[] = [
	{ op: 'eq', label: 'equals', needsValue: true },
	{ op: 'neq', label: 'does not equal', needsValue: true },
	{ op: 'gt', label: 'is greater than', needsValue: true },
	{ op: 'gte', label: 'is at least', needsValue: true },
	{ op: 'lt', label: 'is less than', needsValue: true },
	{ op: 'lte', label: 'is at most', needsValue: true },
	{ op: 'contains', label: 'contains', needsValue: true },
	{ op: 'exists', label: 'exists', needsValue: false }
];

export const ASK_FORM_FIELD_TYPES: readonly { value: AskFormFieldType; label: string }[] = [
	{ value: 'string', label: 'Short text' },
	{ value: 'textarea', label: 'Long text' },
	{ value: 'number', label: 'Number' },
	{ value: 'boolean', label: 'Yes / No' },
	{ value: 'select', label: 'Choice list' }
];

let uidSeq = 0;
function nextLocalId(prefix: string): string {
	uidSeq += 1;
	return `${prefix}_${uidSeq}`;
}

export function deriveActionKey(question: string, stepId: Id = 'step'): string {
	const stripped = question.replace(/\[[^\]]+\]/g, ' ');
	const slug = stripped
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '_')
		.replace(/^_+|_+$/g, '')
		.slice(0, 42)
		.replace(/_+$/g, '');
	if (slug) return `ask_${slug}`;
	const fallbackSlug = question
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '_')
		.replace(/^_+|_+$/g, '')
		.slice(0, 42)
		.replace(/_+$/g, '');
	if (fallbackSlug) return `ask_${fallbackSlug}`;
	return stepId.startsWith('ask_') ? stepId : `ask_${stepId}`;
}

export function slugifyAnswerValue(label: string, existingValues: string[] = []): string {
	const base =
		label
			.toLowerCase()
			.replace(/[^a-z0-9]+/g, '_')
			.replace(/^_+|_+$/g, '')
			.slice(0, 32)
			.replace(/_+$/g, '') || 'answer';
	const used = new Set(existingValues);
	if (!used.has(base)) return base;
	let i = 2;
	while (used.has(`${base}_${i}`)) i += 1;
	return `${base}_${i}`;
}

export function maskPublishQuestion(question: string): string {
	return maskQuestionTemplate(question);
}

export function formatWithinLabel(ms: number | null): string {
	if (ms === null || !Number.isFinite(ms) || ms <= 0) return 'No limit';
	const preset = WITHIN_PRESETS.find((p) => p.ms === ms);
	if (preset) return preset.label;
	return duration(ms);
}

export function formatAssigneeSummary(assignee: Assignee | null): string {
	if (!assignee) return 'anyone';
	if (assignee.kind === 'team') {
		const name = assignee.teamName.trim();
		if (!name) return 'the team';
		return /\bteam$/i.test(name) ? `the ${name}` : `the ${name} team`;
	}
	return assignee.name.trim() || 'a person';
}

export function bracketLabelForEntry(
	entry: AvailableValueEntry,
	scope: AvailableValueScope
): string {
	const lower = entry.label.toLowerCase();
	let count = 0;
	for (const e of scope.entries) {
		if (e.label.toLowerCase() === lower) count += 1;
	}
	if (count <= 1) return entry.label;
	return `${entry.sourceLabel} › ${entry.label}`;
}

export function findScopeEntryForRef(
	stepId: string | undefined,
	path: string,
	scope: AvailableValueScope
): AvailableValueEntry | null {
	const norm = normalizeBuiltinStepId(stepId);
	const exact =
		scope.entries.find((e) => normalizeBuiltinStepId(e.stepId) === norm && e.path === path) ?? null;
	if (exact) return exact;
	if (!stepId) {
		return scope.entries.find((e) => e.path === path) ?? null;
	}
	return null;
}

export function findScopeEntryForBracketToken(
	token: string,
	scope: AvailableValueScope
): AvailableValueEntry | null {
	const trimmed = token.trim();
	if (!trimmed) return null;
	const lower = trimmed.toLowerCase();

	if (trimmed.includes('›')) {
		const [src, ...rest] = trimmed.split('›');
		const srcLower = src.trim().toLowerCase();
		const targetLower = rest.join('›').trim().toLowerCase();
		const matched = scope.entries.find(
			(e) =>
				e.sourceLabel.toLowerCase() === srcLower &&
				(e.label.toLowerCase() === targetLower || e.path.toLowerCase() === targetLower)
		);
		if (matched) return matched;
	}

	return (
		scope.entries.find((e) => e.label.toLowerCase() === lower) ??
		scope.entries.find((e) => e.path.toLowerCase() === lower) ??
		scope.entries.find((e) => humanise(e.path).toLowerCase() === lower) ??
		null
	);
}

export function mustacheToBracketText(text: string, scope: AvailableValueScope): string {
	if (!text) return '';
	return text.replace(/\{\{([^}]+)\}\}/g, (_, rawExpr: string) => {
		const expr = rawExpr.trim();
		const dotIdx = expr.indexOf('.');
		const rawStepId = dotIdx === -1 ? '__input' : expr.slice(0, dotIdx).trim();
		const path = dotIdx === -1 ? expr : expr.slice(dotIdx + 1).trim();
		const entry = findScopeEntryForRef(rawStepId, path, scope);
		if (entry) return `[${bracketLabelForEntry(entry, scope)}]`;
		const leaf = path.split('.').pop() || path;
		return `[${humanise(leaf)}]`;
	});
}

function allTokensResolveInScope(text: string, scope: AvailableValueScope): boolean {
	const re = /\[([^\]]+)\]|\{\{([^}]+)\}\}/g;
	let foundAny = false;
	let match: RegExpExecArray | null;
	while ((match = re.exec(text)) !== null) {
		foundAny = true;
		if (match[1] !== undefined) {
			if (!findScopeEntryForBracketToken(match[1], scope)) return false;
		} else if (match[2] !== undefined) {
			const expr = match[2].trim();
			const dotIdx = expr.indexOf('.');
			const rawStepId = dotIdx === -1 ? '__input' : expr.slice(0, dotIdx).trim();
			const path = dotIdx === -1 ? expr : expr.slice(dotIdx + 1).trim();
			if (!findScopeEntryForRef(rawStepId, path, scope)) return false;
		}
	}
	return foundAny;
}

export function bracketToMustacheText(text: string, scope: AvailableValueScope): string {
	if (!text) return '';
	return text.replace(/\[([^\]]+)\]/g, (full, token: string) => {
		const entry = findScopeEntryForBracketToken(token, scope);
		if (!entry) return full;
		return `{{${normalizeBuiltinStepId(entry.stepId)}.${entry.path}}}`;
	});
}

export function mappingValueToBracketText(
	value: MappingValue | string | undefined | null,
	scope: AvailableValueScope
): string {
	if (value === null || value === undefined) return '';
	if (typeof value === 'string') return mustacheToBracketText(value, scope);
	switch (value.type) {
		case 'reference': {
			const entry = findScopeEntryForRef(value.stepId, value.path, scope);
			if (entry) return `[${bracketLabelForEntry(entry, scope)}]`;
			const leaf = value.path.split('.').pop() || value.path;
			return `[${humanise(leaf)}]`;
		}
		case 'template':
			return mustacheToBracketText(value.template, scope);
		case 'immediate': {
			return strVal(value.value);
		}
		case 'composite':
			return JSON.stringify(value.fields ?? value.items ?? {});
	}
}

export function bracketTextToMappingValue(text: string, scope: AvailableValueScope): MappingValue {
	const trimmed = text.trim();
	const singleBracket = /^\[([^\]]+)\]$/.exec(trimmed);
	if (singleBracket) {
		const entry = findScopeEntryForBracketToken(singleBracket[1], scope);
		if (entry) {
			return {
				type: 'reference',
				stepId: normalizeBuiltinStepId(entry.stepId),
				path: entry.path
			};
		}
		return { type: 'immediate', value: text };
	}

	const singleMustache = /^\{\{([^}]+)\}\}$/.exec(trimmed);
	if (singleMustache) {
		const expr = singleMustache[1].trim();
		const dotIdx = expr.indexOf('.');
		const rawStepId = dotIdx === -1 ? '__input' : expr.slice(0, dotIdx).trim();
		const path = dotIdx === -1 ? expr : expr.slice(dotIdx + 1).trim();
		const entry = findScopeEntryForRef(rawStepId, path, scope);
		if (entry) {
			return {
				type: 'reference',
				stepId: normalizeBuiltinStepId(entry.stepId),
				path: entry.path
			};
		}
		return { type: 'immediate', value: text };
	}

	if (allTokensResolveInScope(text, scope)) {
		return {
			type: 'template',
			template: bracketToMustacheText(text, scope)
		};
	}

	return { type: 'immediate', value: text };
}

function isDefaultSeededAnswers(answers: AskPersonAnswer[]): boolean {
	if (answers.length === 0) return true;
	if (answers.length !== 2) return false;
	const [a0, a1] = answers;
	return (
		a0.value === 'approve' &&
		a0.label === 'Approve' &&
		!a0.effect.trim() &&
		!a0.next &&
		a1.value === 'reject' &&
		a1.label === 'Reject' &&
		!a1.effect.trim() &&
		!a1.next
	);
}

function schemaFieldToFormField(key: string, field: SchemaField, idx: number): AskPersonFormField {
	let fieldType: AskFormFieldType = 'string';
	let optionsText = '';
	if (field.type === 'boolean') {
		fieldType = 'boolean';
	} else if (field.type === 'number' || field.type === 'integer') {
		fieldType = 'number';
	} else if (field.enum && field.enum.length > 0) {
		fieldType = 'select';
		optionsText = field.enum.map(String).join(', ');
	} else if (field.format === 'textarea') {
		fieldType = 'textarea';
	}
	return {
		id: `field_${idx}_${key}`,
		key,
		label: field.label || humanise(key),
		fieldType,
		required: Boolean(field.required),
		optionsText
	};
}

function formFieldsToSchema(fields: AskPersonFormField[]): Record<string, SchemaField> {
	const schema: Record<string, SchemaField> = {};
	const usedKeys = new Set<string>();
	fields.forEach((f, idx) => {
		const rawBase =
			f.key.trim() ||
			f.label
				.toLowerCase()
				.replace(/[^a-z0-9]+/g, '_')
				.replace(/^_+|_+$/g, '') ||
			`field_${idx + 1}`;
		let key = rawBase;
		let suffix = 2;
		while (usedKeys.has(key)) {
			key = `${rawBase}_${suffix}`;
			suffix += 1;
		}
		usedKeys.add(key);

		const label = f.label.trim() || humanise(key);
		const entry: SchemaField = {
			type: f.fieldType === 'number' ? 'number' : f.fieldType === 'boolean' ? 'boolean' : 'string',
			label,
			required: f.required,
			order: idx + 1
		};
		if (f.fieldType === 'textarea') {
			entry.format = 'textarea';
		} else if (f.fieldType === 'select') {
			const opts = f.optionsText
				.split(',')
				.map((s) => s.trim())
				.filter(Boolean);
			entry.enum = opts.length > 0 ? opts : ['Option 1', 'Option 2'];
		}
		schema[key] = entry;
	});
	return schema;
}

export function createDefaultManualDraft(
	stepId: Id = 'ask_1',
	existingActionKey = ''
): AskPersonModel {
	return {
		stepId,
		actionKey: existingActionKey,
		started: true,
		mode: 'choice',
		question: '',
		why: '',
		facts: [],
		answers: [
			{ id: nextLocalId('ans'), value: 'approve', label: 'Approve', effect: '', next: null },
			{ id: nextLocalId('ans'), value: 'reject', label: 'Reject', effect: '', next: null }
		],
		defaultAnswer: null,
		formFields: [],
		assignee: null,
		within: null,
		onTimeout: 'remind',
		warning: null,
		onWait: null,
		switchStepId: null,
		fallbackNext: null
	};
}

export function decompileAskPerson(
	plan: ExecutionPlan,
	stepId: Id,
	scope?: AvailableValueScope
): AskPersonModel {
	const step = plan.steps?.[stepId];
	if (!step) {
		return {
			...createDefaultManualDraft(stepId),
			started: false,
			answers: []
		};
	}

	const resolvedScope = scope ?? availableValuesAt(plan, stepId);
	const nextStep = step.next ? plan.steps?.[step.next] : undefined;
	const switchStep = nextStep?.stepType === 'Switch' ? nextStep : null;

	const actionKey = step.actionKey ?? '';
	const question = mustacheToBracketText(step.label ?? '', resolvedScope);
	const why = mappingValueToBracketText(step.message, resolvedScope);

	const facts: AskPersonFact[] = Object.entries(step.context ?? {}).map(([key, mv], idx) => ({
		id: `fact_${idx}_${key}`,
		key,
		label: /^[a-z0-9_]+$/.test(key) ? humanise(key) : key,
		value: mappingValueToBracketText(mv, resolvedScope)
	}));

	const schema = step.responseSchema ?? {};
	const keys = Object.keys(schema);
	const primaryKey = schema.decision ? 'decision' : keys[0];
	const primary = primaryKey ? schema[primaryKey] : undefined;

	let mode: AskPersonMode = 'choice';
	if (
		step.mode === 'form' ||
		keys.length > 1 ||
		(keys.length === 1 && primary && !primary.enum?.length && primary.type !== 'boolean')
	) {
		mode = 'form';
	} else if (
		step.mode === 'yesno' ||
		(keys.length === 1 && primary?.type === 'boolean' && !primary.enum?.length)
	) {
		mode = 'yesno';
	}

	let answers: AskPersonAnswer[] = [];
	let defaultAnswer: string | null = null;
	let formFields: AskPersonFormField[] = [];

	if (mode === 'form') {
		formFields = Object.entries(schema)
			.sort((a, b) => (a[1].order ?? 999) - (b[1].order ?? 999))
			.map(([k, f], idx) => schemaFieldToFormField(k, f, idx));
	} else if (mode === 'yesno') {
		const yesOpt = primary?.enumOptions?.find((o) => o.value === true || o.value === 'true');
		const noOpt = primary?.enumOptions?.find((o) => o.value === false || o.value === 'false');
		const yesCase = switchStep?.cases?.find((c) => c.value === true || c.value === 'true');
		const noCase = switchStep?.cases?.find((c) => c.value === false || c.value === 'false');
		answers = [
			{
				id: 'ans_yesno_true',
				value: 'true',
				label: yesOpt?.label ?? 'Yes',
				effect: yesOpt?.description ? mustacheToBracketText(yesOpt.description, resolvedScope) : '',
				next: yesCase?.next ?? null
			},
			{
				id: 'ans_yesno_false',
				value: 'false',
				label: noOpt?.label ?? 'No',
				effect: noOpt?.description ? mustacheToBracketText(noOpt.description, resolvedScope) : '',
				next: noCase?.next ?? null
			}
		];
		defaultAnswer =
			primary?.default === true || primary?.default === 'true'
				? 'true'
				: primary?.default === false || primary?.default === 'false'
					? 'false'
					: null;
	} else {
		const switchCases = switchStep?.cases ?? [];
		const usedCaseIdx = new Set<number>();
		const findCaseNext = (val: string, label: string): Id | null => {
			let idx = switchCases.findIndex((c, i) => !usedCaseIdx.has(i) && String(c.value) === val);
			if (idx === -1 && label) {
				idx = switchCases.findIndex((c, i) => !usedCaseIdx.has(i) && c.label === label);
			}
			if (idx !== -1) {
				usedCaseIdx.add(idx);
				return switchCases[idx].next ?? null;
			}
			return null;
		};

		if (primary?.enumOptions?.length) {
			const seenVals = new Set<string>();
			answers = primary.enumOptions.map((o, idx) => {
				const val = String(o.value);
				seenVals.add(val);
				const label = o.label ?? humanise(o.value);
				return {
					id: `ans_${idx}_${val}`,
					value: val,
					label,
					effect: o.description ? mustacheToBracketText(o.description, resolvedScope) : '',
					next: findCaseNext(val, label)
				};
			});
			for (const v of primary.enum ?? []) {
				const val = String(v);
				if (seenVals.has(val)) continue;
				seenVals.add(val);
				const label = humanise(v);
				answers.push({
					id: `ans_${answers.length}_${val}`,
					value: val,
					label,
					effect: '',
					next: findCaseNext(val, label)
				});
			}
		} else if (primary?.enum?.length) {
			answers = primary.enum.map((v, idx) => {
				const val = String(v);
				const label = humanise(v);
				return {
					id: `ans_${idx}_${val}`,
					value: val,
					label,
					effect: '',
					next: findCaseNext(val, label)
				};
			});
		} else if (switchCases.length > 0) {
			answers = switchCases.map((c, idx) => ({
				id: `ans_${idx}_${String(c.value)}`,
				value: String(c.value),
				label: c.label ?? humanise(c.value),
				effect: '',
				next: c.next ?? null
			}));
		}

		defaultAnswer =
			primary?.default !== undefined && primary?.default !== null ? strVal(primary.default) : null;
	}

	const assignee = step.assignee ? clonePlain(step.assignee) : null;
	const within =
		typeof step.timeoutMs === 'number' && Number.isFinite(step.timeoutMs) && step.timeoutMs > 0
			? step.timeoutMs
			: null;
	const onTimeout: 'remind' | 'fail' = step.onTimeout === 'fail' ? 'fail' : 'remind';

	let warning: AskPersonWarning | null = null;
	if (
		step.warning &&
		typeof step.warning === 'object' &&
		'op' in step.warning &&
		'fact' in step.warning
	) {
		const rawVal = step.warning.value;
		warning = {
			fact: String(step.warning.fact ?? ''),
			op: step.warning.op || 'eq',
			value: strVal(rawVal),
			text: mustacheToBracketText(String(step.warning.text ?? ''), resolvedScope)
		};
	} else if (step.warning && typeof step.warning === 'object' && 'type' in step.warning) {
		warning = {
			fact: '',
			op: 'exists',
			value: '',
			text: mappingValueToBracketText(step.warning, resolvedScope)
		};
	}

	const onWait = step.onWait ?? null;
	const switchStepId = switchStep?.id ?? null;
	const fallbackNext = switchStep
		? (switchStep.defaultCase ?? switchStep.next ?? null)
		: (step.next ?? null);

	const started =
		Boolean(question.trim()) ||
		Boolean(why.trim()) ||
		facts.length > 0 ||
		mode !== 'choice' ||
		Boolean(warning) ||
		Boolean(onWait) ||
		Boolean(assignee) ||
		Boolean(switchStep) ||
		defaultAnswer !== null ||
		!isDefaultSeededAnswers(answers);

	return {
		stepId,
		actionKey,
		started,
		mode,
		question,
		why,
		facts,
		answers,
		defaultAnswer,
		formFields,
		assignee,
		within,
		onTimeout,
		warning,
		onWait,
		switchStepId,
		fallbackNext
	};
}

function parseWarningValue(raw: string): unknown {
	const trimmed = raw.trim();
	if (trimmed !== '' && /^-?\d+(\.\d+)?$/.test(trimmed)) {
		const num = Number(trimmed);
		if (Number.isFinite(num)) return num;
	}
	return raw;
}

/** A new route step's id: `switch-<wait step>`, then `-2`, `-3`…; a valid step id (D1). */
function uniqueSwitchId(steps: Record<Id, ExecutionStep>, waitStepId: Id): Id {
	const base = `switch-${normalizeStepId(waitStepId) || 'ask'}`
		.slice(0, STEP_ID_MAX - 4)
		.replace(/-+$/, '');
	if (!steps[base]) return base;
	let i = 2;
	while (steps[`${base}-${i}`]) i += 1;
	return `${base}-${i}`;
}

export function isAskActionKeyPlaceholder(
	step: ExecutionStep | null | undefined,
	stepId: Id
): boolean {
	if (!step) return true;
	const existingActionKey = typeof step.actionKey === 'string' ? step.actionKey.trim() : '';
	const existingLabel = typeof step.label === 'string' ? step.label.trim() : '';
	return !existingActionKey || (existingActionKey === `ask_${stepId}` && !existingLabel);
}

export function compileAskPersonToPlan(
	plan: ExecutionPlan,
	model: AskPersonModel,
	scope?: AvailableValueScope,
	opts?: { allowRederiveActionKey?: boolean }
): ExecutionPlan {
	const nextPlan = clonePlain(plan);
	const cleanModel = clonePlain(model);
	const waitStep = nextPlan.steps?.[cleanModel.stepId];
	if (!waitStep) return nextPlan;

	const resolvedScope = scope ?? availableValuesAt(nextPlan, cleanModel.stepId);

	// 1. Immutable actionKey rule:
	// Derive ONLY when existing actionKey is empty OR equals placeholder ('ask_' + stepId) with empty label,
	// or while still inside the initial unblurred drafting session (allowRederiveActionKey).
	const existingActionKey = typeof waitStep.actionKey === 'string' ? waitStep.actionKey.trim() : '';
	const existingLabel = typeof waitStep.label === 'string' ? waitStep.label.trim() : '';
	const isPlaceholderKey =
		!existingActionKey ||
		(existingActionKey === `ask_${waitStep.id}` && !existingLabel) ||
		Boolean(opts?.allowRederiveActionKey);

	if (!isPlaceholderKey) {
		waitStep.actionKey = existingActionKey;
	} else if (opts?.allowRederiveActionKey) {
		waitStep.actionKey = cleanModel.question.trim()
			? deriveActionKey(cleanModel.question, waitStep.id)
			: `ask_${waitStep.id}`;
	} else if (cleanModel.actionKey.trim() && cleanModel.actionKey.trim() !== `ask_${waitStep.id}`) {
		waitStep.actionKey = cleanModel.actionKey.trim();
	} else if (cleanModel.question.trim()) {
		waitStep.actionKey = deriveActionKey(cleanModel.question, waitStep.id);
	} else {
		waitStep.actionKey = existingActionKey || `ask_${waitStep.id}`;
	}

	// 2. Core WaitForSignal fields
	waitStep.stepType = 'WaitForSignal';
	if (!waitStep.name?.trim()) waitStep.name = 'Ask a person';
	waitStep.mode = cleanModel.mode;
	waitStep.label = cleanModel.question;

	if (!cleanModel.why.trim()) {
		delete waitStep.message;
	} else if (allTokensResolveInScope(cleanModel.why, resolvedScope)) {
		waitStep.message = {
			type: 'template',
			template: bracketToMustacheText(cleanModel.why, resolvedScope)
		};
	} else {
		waitStep.message = cleanModel.why;
	}

	// 3. Facts -> step.context
	const context: Record<string, MappingValue> = {};
	const usedCtxKeys = new Set<string>();
	for (const fact of cleanModel.facts) {
		const expectedHuman = fact.key
			? /^[a-z0-9_]+$/.test(fact.key)
				? humanise(fact.key)
				: fact.key
			: '';
		const baseKey =
			fact.key && fact.label.trim() === expectedHuman
				? fact.key
				: fact.label.trim() || fact.key || 'fact';
		let ctxKey = baseKey;
		let suffix = 2;
		while (usedCtxKeys.has(ctxKey)) {
			ctxKey = `${baseKey}_${suffix}`;
			suffix += 1;
		}
		usedCtxKeys.add(ctxKey);
		context[ctxKey] = bracketTextToMappingValue(fact.value, resolvedScope);
	}
	if (Object.keys(context).length > 0) {
		waitStep.context = context;
	} else {
		delete waitStep.context;
	}

	// 4. Assignee, deadline, warning, onWait
	if (cleanModel.assignee) {
		waitStep.assignee = clonePlain(cleanModel.assignee);
	} else {
		delete waitStep.assignee;
	}

	if (cleanModel.within !== null && Number.isFinite(cleanModel.within) && cleanModel.within > 0) {
		waitStep.timeoutMs = Math.round(cleanModel.within);
		waitStep.onTimeout = cleanModel.onTimeout === 'fail' ? 'fail' : 'remind';
	} else {
		delete waitStep.timeoutMs;
		delete waitStep.onTimeout;
	}

	if (cleanModel.warning) {
		waitStep.warning = {
			fact: cleanModel.warning.fact,
			op: cleanModel.warning.op || 'eq',
			value:
				cleanModel.warning.op === 'exists'
					? ''
					: cleanModel.warning.op === 'contains'
						? cleanModel.warning.value
						: parseWarningValue(cleanModel.warning.value),
			text: cleanModel.warning.text
		};
	} else {
		delete waitStep.warning;
	}

	if (cleanModel.onWait) {
		waitStep.onWait = cleanModel.onWait;
	} else {
		delete waitStep.onWait;
	}

	// 5. responseSchema + paired Switch synchronization (retaining removed branch steps as orphans)
	const nextStep = waitStep.next ? nextPlan.steps[waitStep.next] : undefined;
	const existingSwitch =
		nextStep?.stepType === 'Switch'
			? nextStep
			: cleanModel.switchStepId && nextPlan.steps[cleanModel.switchStepId]?.stepType === 'Switch'
				? nextPlan.steps[cleanModel.switchStepId]
				: undefined;

	if (cleanModel.mode === 'form') {
		waitStep.responseSchema = formFieldsToSchema(cleanModel.formFields);
		if (existingSwitch) {
			waitStep.next =
				cleanModel.fallbackNext ?? existingSwitch.defaultCase ?? existingSwitch.next ?? null;
			delete nextPlan.steps[existingSwitch.id];
		} else {
			waitStep.next = cleanModel.fallbackNext ?? waitStep.next ?? null;
		}
		return nextPlan;
	}

	if (cleanModel.mode === 'yesno') {
		const yesAns = cleanModel.answers[0] ?? {
			id: 'yes',
			value: 'true',
			label: 'Yes',
			effect: '',
			next: null
		};
		const noAns = cleanModel.answers[1] ?? {
			id: 'no',
			value: 'false',
			label: 'No',
			effect: '',
			next: null
		};
		const defBool =
			cleanModel.defaultAnswer === 'true'
				? true
				: cleanModel.defaultAnswer === 'false'
					? false
					: undefined;

		waitStep.responseSchema = {
			decision: {
				type: 'boolean',
				required: true,
				enumOptions: [
					{
						value: true,
						label: yesAns.label ?? 'Yes',
						...(yesAns.effect.trim() ? { description: yesAns.effect } : {})
					},
					{
						value: false,
						label: noAns.label ?? 'No',
						...(noAns.effect.trim() ? { description: noAns.effect } : {})
					}
				],
				...(defBool !== undefined ? { default: defBool } : {})
			}
		};

		const yesPrev = existingSwitch?.cases?.find((c) => c.value === true || c.value === 'true');
		const noPrev = existingSwitch?.cases?.find((c) => c.value === false || c.value === 'false');
		const newCases = [
			{
				value: true,
				label: yesAns.label ?? 'Yes',
				next: yesAns.next ?? null,
				...(yesPrev?.outputs ? { outputs: clonePlain(yesPrev.outputs) } : {})
			},
			{
				value: false,
				label: noAns.label ?? 'No',
				next: noAns.next ?? null,
				...(noPrev?.outputs ? { outputs: clonePlain(noPrev.outputs) } : {})
			}
		];

		if (existingSwitch) {
			existingSwitch.cases = newCases;
			waitStep.next = existingSwitch.id;
		} else if (yesAns.next || noAns.next) {
			const switchId = uniqueSwitchId(nextPlan.steps, waitStep.id);
			nextPlan.steps[switchId] = {
				id: switchId,
				name: 'Route by answer',
				stepType: 'Switch',
				cases: newCases,
				...((cleanModel.fallbackNext ?? waitStep.next)
					? { defaultCase: cleanModel.fallbackNext ?? waitStep.next }
					: {})
			};
			waitStep.next = switchId;
		}
		return nextPlan;
	}

	// 'choice' mode
	const usedValues: string[] = [];
	const normalizedAnswers = cleanModel.answers.map((a) => {
		let val = a.value.trim();
		if (!val || usedValues.includes(val)) {
			val = slugifyAnswerValue(a.label || 'answer', usedValues);
		}
		usedValues.push(val);
		return {
			...a,
			value: val,
			label: a.label
		};
	});

	const enumValues = normalizedAnswers.map((a) => a.value);
	const enumOptions = normalizedAnswers.map((a) => ({
		value: a.value,
		label: a.label,
		...(a.effect.trim() ? { description: a.effect } : {})
	}));
	const defaultVal =
		cleanModel.defaultAnswer && enumValues.includes(cleanModel.defaultAnswer)
			? cleanModel.defaultAnswer
			: undefined;

	waitStep.responseSchema = {
		decision: {
			type: 'string',
			required: true,
			enum: enumValues,
			enumOptions,
			...(defaultVal !== undefined ? { default: defaultVal } : {})
		}
	};

	const prevCases = existingSwitch?.cases ?? [];
	const claimedCaseIndices = new Set<number>();
	const newCases = normalizedAnswers.map((ans) => {
		let matchIdx = prevCases.findIndex(
			(c, idx) => !claimedCaseIndices.has(idx) && String(c.value) === ans.value
		);
		if (matchIdx === -1 && ans.label.trim()) {
			matchIdx = prevCases.findIndex(
				(c, idx) => !claimedCaseIndices.has(idx) && c.label === ans.label
			);
		}
		const matched = matchIdx !== -1 ? prevCases[matchIdx] : undefined;
		if (matchIdx !== -1) claimedCaseIndices.add(matchIdx);
		return {
			value: ans.value,
			label: ans.label,
			next: ans.next ?? null,
			...(matched?.outputs ? { outputs: clonePlain(matched.outputs) } : {})
		};
	});

	if (existingSwitch) {
		existingSwitch.cases = newCases;
		waitStep.next = existingSwitch.id;
	} else if (normalizedAnswers.some((a) => Boolean(a.next))) {
		const switchId = uniqueSwitchId(nextPlan.steps, waitStep.id);
		nextPlan.steps[switchId] = {
			id: switchId,
			name: 'Route by answer',
			stepType: 'Switch',
			cases: newCases,
			...((cleanModel.fallbackNext ?? waitStep.next)
				? { defaultCase: cleanModel.fallbackNext ?? waitStep.next }
				: {})
		};
		waitStep.next = switchId;
	}

	return nextPlan;
}

export function ensureAskSwitchStep(
	plan: ExecutionPlan,
	model: AskPersonModel,
	scope?: AvailableValueScope
): { plan: ExecutionPlan; switchStepId: Id } {
	const nextPlan = compileAskPersonToPlan(plan, model, scope);
	const waitStep = nextPlan.steps?.[model.stepId];
	if (!waitStep) return { plan: nextPlan, switchStepId: '' };

	if (waitStep.next && nextPlan.steps[waitStep.next]?.stepType === 'Switch') {
		return { plan: nextPlan, switchStepId: waitStep.next };
	}

	const switchId = uniqueSwitchId(nextPlan.steps, waitStep.id);
	const cases =
		model.mode === 'yesno'
			? [
					{
						value: true,
						label: model.answers[0]?.label ?? 'Yes',
						next: model.answers[0]?.next ?? null
					},
					{
						value: false,
						label: model.answers[1]?.label ?? 'No',
						next: model.answers[1]?.next ?? null
					}
				]
			: model.answers.map((a) => ({
					value: a.value,
					label: a.label,
					next: a.next ?? null
				}));

	const defaultCase = model.fallbackNext ?? waitStep.next ?? null;
	nextPlan.steps[switchId] = {
		id: switchId,
		name: 'Route by answer',
		stepType: 'Switch',
		cases,
		...(defaultCase ? { defaultCase } : {})
	};
	waitStep.next = switchId;
	return { plan: nextPlan, switchStepId: switchId };
}

export function getAskPersonBranches(plan: ExecutionPlan, stepId: Id): AskPersonBranchesResult {
	const step = plan.steps?.[stepId];
	if (!step) return { switchStepId: null, branches: [], defaultCaseStepId: null };
	const nextStep = step.next ? plan.steps?.[step.next] : undefined;
	const switchStep = nextStep?.stepType === 'Switch' ? nextStep : null;

	if (switchStep) {
		const branches: AskPersonBranchInfo[] = (switchStep.cases ?? []).map((c, idx) => {
			const targetId = c.next ?? null;
			return {
				caseIndex: idx,
				value: String(c.value),
				label: c.label || humanise(c.value),
				targetStepId: targetId,
				targetStep: targetId ? (plan.steps[targetId] ?? null) : null,
				insertTarget: { kind: 'switch-case', fromStepId: switchStep.id, caseIndex: idx }
			};
		});
		return {
			switchStepId: switchStep.id,
			branches,
			defaultCaseStepId: switchStep.defaultCase ?? switchStep.next ?? null
		};
	}

	const model = decompileAskPerson(plan, stepId);
	return {
		switchStepId: null,
		branches: model.answers.map((a, idx) => ({
			caseIndex: idx,
			value: a.value,
			label: a.label,
			targetStepId: null,
			targetStep: null,
			insertTarget: null
		})),
		defaultCaseStepId: step.next ?? null
	};
}

export function isTargetOwnedByAskStep(
	plan: ExecutionPlan,
	askStepId: Id,
	target: EdgeInsertTarget | null | undefined
): boolean {
	if (!target) return false;
	const steps = plan.steps ?? {};
	const askStep = steps[askStepId];
	if (!askStep) return false;
	const switchStep =
		askStep.next && steps[askStep.next]?.stepType === 'Switch' ? steps[askStep.next] : null;
	const fallbackId = switchStep ? (switchStep.defaultCase ?? switchStep.next ?? null) : null;

	if (target.kind === 'on-wait') {
		return target.fromStepId === askStepId;
	}
	if (target.kind === 'switch-case') {
		return Boolean(switchStep && target.fromStepId === switchStep.id);
	}
	if (
		(target.kind === 'step-next' || target.kind === 'before-finish-copy') &&
		target.fromStepId === askStepId
	) {
		return !switchStep;
	}

	// Collect step IDs belonging exclusively to onWait or Switch branches (stopping at fallback/Finish/Error)
	const ownedStepIds = new Set<Id>();
	const walkBranch = (startId: Id | null | undefined) => {
		let curId = startId ?? null;
		const seen = new Set<Id>();
		while (curId && steps[curId] && !seen.has(curId)) {
			if (fallbackId && curId === fallbackId) break;
			seen.add(curId);
			const st = steps[curId];
			if (st.stepType === 'Finish' || st.stepType === 'Error') break;
			ownedStepIds.add(curId);
			curId = st.next ?? null;
		}
	};

	walkBranch(askStep.onWait);
	if (switchStep) {
		for (const c of switchStep.cases ?? []) {
			walkBranch(c.next);
		}
	} else if (askStep.mode === 'form') {
		walkBranch(askStep.next);
	}

	if ('fromStepId' in target && target.fromStepId) {
		return ownedStepIds.has(target.fromStepId);
	}
	return false;
}

export function toAskAPersonApiStep(model: AskPersonModel): AskAPersonStep {
	const hasValidWarning =
		Boolean(model.warning?.text.trim()) &&
		(model.warning?.op === 'exists' || Boolean(model.warning?.fact.trim()));

	const answers: AskAPersonStep['answers'] =
		model.mode === 'form'
			? []
			: model.mode === 'yesno'
				? [
						{
							value: 'true',
							label: model.answers[0]?.label || 'Yes',
							effect: model.answers[0]?.effect.trim() ? model.answers[0].effect : null
						},
						{
							value: 'false',
							label: model.answers[1]?.label || 'No',
							effect: model.answers[1]?.effect.trim() ? model.answers[1].effect : null
						}
					]
				: model.answers.map((a) => ({
						value: a.value,
						label: a.label,
						effect: a.effect.trim() ? a.effect : null
					}));

	return {
		actionKey: model.actionKey || model.stepId,
		mode: model.mode,
		question: model.question,
		why: model.why.trim() ? model.why : null,
		facts: model.facts.map((f) => ({
			key: f.key,
			label: f.label,
			value: f.value
		})),
		answers,
		defaultAnswer: model.mode === 'form' ? null : model.defaultAnswer,
		...(model.mode === 'form' ? { formSchema: formFieldsToSchema(model.formFields) } : {}),
		assignee: model.assignee ? clonePlain(model.assignee) : null,
		within: model.within,
		onTimeout: model.onTimeout,
		warning:
			hasValidWarning && model.warning
				? {
						fact: model.warning.fact,
						op: model.warning.op,
						value:
							model.warning.op === 'exists'
								? ''
								: model.warning.op === 'contains'
									? model.warning.value
									: parseWarningValue(model.warning.value),
						text: model.warning.text
					}
				: null
	};
}

export function buildPreviewQuestionRequest(
	model: AskPersonModel,
	instanceId?: Id
): PreviewQuestionRequest {
	const step = toAskAPersonApiStep(model);
	return instanceId ? { step, instanceId } : { step };
}

export function applyDraftQuestionResponse(
	model: AskPersonModel,
	drafted: AskAPersonStep
): AskPersonModel {
	const existingNextByValue = new Map<string, Id | null>();
	for (const a of model.answers) {
		existingNextByValue.set(a.value, a.next);
	}

	const nextMode: AskPersonMode = drafted.mode ?? 'choice';
	const answers: AskPersonAnswer[] =
		nextMode === 'form'
			? []
			: (drafted.answers ?? []).map((a, idx) => ({
					id: nextLocalId(`draft_ans_${idx}`),
					value: a.value,
					label: a.label,
					effect: a.effect ?? '',
					next: existingNextByValue.get(a.value) ?? null
				}));

	return {
		...clonePlain(model),
		started: true,
		mode: nextMode,
		question: drafted.question ?? '',
		why: drafted.why ?? '',
		facts: (drafted.facts ?? []).map((f, idx) => ({
			id: nextLocalId(`draft_fact_${idx}`),
			key: f.key,
			label: f.label,
			value: f.value
		})),
		answers,
		defaultAnswer: drafted.defaultAnswer ?? null,
		formFields:
			nextMode === 'form' && drafted.formSchema
				? Object.entries(drafted.formSchema).map(([k, f], idx) => schemaFieldToFormField(k, f, idx))
				: [],
		assignee: drafted.assignee ? clonePlain(drafted.assignee) : null,
		within: drafted.within ?? null,
		onTimeout: drafted.onTimeout === 'fail' ? 'fail' : 'remind',
		warning: drafted.warning
			? {
					fact: drafted.warning.fact,
					op: drafted.warning.op,
					value: strVal(drafted.warning.value),
					text: drafted.warning.text
				}
			: null
	};
}

export function switchDraftMode(model: AskPersonModel, nextMode: AskPersonMode): AskPersonModel {
	if (model.mode === nextMode) return model;
	const next = clonePlain(model);
	next.mode = nextMode;
	next.started = true;

	if (nextMode === 'yesno') {
		const prevYes = next.answers.find((a) => a.value === 'true');
		const prevNo = next.answers.find((a) => a.value === 'false');
		next.answers = [
			{
				id: prevYes?.id ?? nextLocalId('ans_yes'),
				value: 'true',
				label: prevYes?.label || 'Yes',
				effect: prevYes?.effect ?? '',
				next: prevYes?.next ?? null
			},
			{
				id: prevNo?.id ?? nextLocalId('ans_no'),
				value: 'false',
				label: prevNo?.label || 'No',
				effect: prevNo?.effect ?? '',
				next: prevNo?.next ?? null
			}
		];
		next.defaultAnswer =
			next.defaultAnswer === 'true' || next.defaultAnswer === 'false' ? next.defaultAnswer : null;
	} else if (nextMode === 'choice') {
		if (next.answers.length < 2) {
			next.answers = [
				{ id: nextLocalId('ans'), value: 'approve', label: 'Approve', effect: '', next: null },
				{ id: nextLocalId('ans'), value: 'reject', label: 'Reject', effect: '', next: null }
			];
		}
		if (next.defaultAnswer && !next.answers.some((a) => a.value === next.defaultAnswer)) {
			next.defaultAnswer = null;
		}
	} else {
		// 'form'
		if (next.formFields.length === 0) {
			next.formFields = [
				{
					id: nextLocalId('field'),
					key: 'notes',
					label: 'Details',
					fieldType: 'string',
					required: true,
					optionsText: ''
				}
			];
		}
		next.defaultAnswer = null;
	}
	return next;
}

function formatPreviewScalar(val: unknown): string | null {
	if (val === null || val === undefined) return null;
	if (typeof val === 'string' || typeof val === 'number' || typeof val === 'boolean') {
		return String(val);
	}
	return JSON.stringify(val);
}

export function collectRunValueTokens(
	scope: AvailableValueScope,
	runDetail?: RunDetail | null
): RunValueToken[] {
	const tokens: RunValueToken[] = [];
	const seenLabels = new Set<string>();
	const seenKeys = new Set<string>();

	for (const entry of scope.entries) {
		seenKeys.add(entry.key.toLowerCase());
		const label = bracketLabelForEntry(entry, scope);
		const lower = label.toLowerCase();
		if (seenLabels.has(lower)) continue;
		seenLabels.add(lower);
		tokens.push({
			key: entry.key,
			label,
			previewValue: formatPreviewScalar(entry.previewValue),
			entry
		});
	}

	const addRecordKeys = (obj: unknown, prefix: string) => {
		if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return;
		for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
			if (v === null || v === undefined || typeof v === 'object') continue;
			const fullKey = `${prefix}.${k}`.toLowerCase();
			if (seenKeys.has(fullKey)) continue;
			seenKeys.add(fullKey);
			const label = /^[a-z0-9_]+$/.test(k) ? humanise(k) : k;
			const lower = label.toLowerCase();
			if (seenLabels.has(lower)) continue;
			seenLabels.add(lower);
			tokens.push({
				key: `${prefix}.${k}`,
				label,
				previewValue: formatPreviewScalar(v)
			});
		}
	};

	addRecordKeys(runDetail?.inputs, '__input');
	addRecordKeys(runDetail?.state, '__state');

	return tokens;
}

export function listUnusedFactTokens(
	facts: AskPersonFact[],
	scope: AvailableValueScope,
	runDetail?: RunDetail | null
): RunValueToken[] {
	const tokens = collectRunValueTokens(scope, runDetail);
	const usedKeys = new Set(facts.map((f) => f.key.toLowerCase()));
	const usedLabels = new Set(facts.map((f) => f.label.trim().toLowerCase()));
	const usedRefs = new Set(facts.map((f) => f.value.trim().toLowerCase()));

	return tokens.filter((t) => {
		const lowerLabel = t.label.toLowerCase();
		const bracketed = `[${lowerLabel}]`;
		return (
			!usedLabels.has(lowerLabel) &&
			!usedKeys.has(t.key.toLowerCase()) &&
			!(t.entry && usedKeys.has(t.entry.path.toLowerCase())) &&
			!usedRefs.has(bracketed)
		);
	});
}

export function addFactFromScopeEntry(
	facts: AskPersonFact[],
	token: RunValueToken | AvailableValueEntry,
	scope?: AvailableValueScope
): AskPersonFact[] {
	const label =
		'scopeKind' in token ? (scope ? bracketLabelForEntry(token, scope) : token.label) : token.label;
	const key = 'scopeKind' in token ? token.path : (token.entry?.path ?? label);
	return [
		...facts,
		{
			id: nextLocalId('fact'),
			key,
			label,
			value: `[${label}]`
		}
	];
}

export function insertBracketToken(
	text: string,
	start: number | null,
	end: number | null,
	tokenLabel: string
): { nextText: string; nextCaret: number } {
	const insert = `[${tokenLabel}]`;
	const len = text.length;
	const s = start === null || start < 0 || start > len ? len : start;
	const e = end === null || end < s || end > len ? s : end;
	const nextText = text.slice(0, s) + insert + text.slice(e);
	return { nextText, nextCaret: s + insert.length };
}

const CURRENCY_NUMBER_RE = /^(?:-\s*[€$£]?|[€$£]\s*-?)?\s*[\d,.]+$/;

export function parseAskFactNumber(v: unknown): number | null {
	if (typeof v === 'number') return Number.isFinite(v) ? v : null;
	if (typeof v !== 'string') return null;
	const trimmed = v.trim();
	if (!trimmed || !CURRENCY_NUMBER_RE.test(trimmed)) return null;
	const s = trimmed.replace(/[€$£,\s]/g, '');
	if (!/^-?\d+(\.\d+)?$/.test(s)) return null;
	const n = Number(s);
	return Number.isFinite(n) ? n : null;
}

function evaluateLocalWarning(
	warning: AskPersonWarning,
	facts: { key: string; label: string; value: string }[],
	factValues: Record<string, string | number | null>,
	tokenValues: Record<string, string>
): boolean {
	const matchFact = facts.find(
		(f) => f.key === warning.fact || f.label.toLowerCase() === warning.fact.toLowerCase()
	);
	const raw =
		(matchFact ? (factValues[matchFact.key] ?? matchFact.value) : undefined) ??
		factValues[warning.fact] ??
		tokenValues[warning.fact];

	if (warning.op === 'exists') {
		return raw !== undefined && raw !== null && String(raw).trim() !== '';
	}
	if (raw === undefined || raw === null) return false;

	const leftNum = parseAskFactNumber(raw);
	const rightNum = parseAskFactNumber(warning.value);
	const emptyThreshold = String(warning.value ?? '').trim() === '';
	if (warning.op !== 'exists' && emptyThreshold) return false;

	switch (warning.op) {
		case 'gt':
			return leftNum !== null && rightNum !== null && leftNum > rightNum;
		case 'gte':
			return leftNum !== null && rightNum !== null && leftNum >= rightNum;
		case 'lt':
			return leftNum !== null && rightNum !== null && leftNum < rightNum;
		case 'lte':
			return leftNum !== null && rightNum !== null && leftNum <= rightNum;
		case 'eq':
			return leftNum !== null && rightNum !== null
				? leftNum === rightNum
				: String(raw).trim().toLowerCase() === String(warning.value).trim().toLowerCase();
		case 'neq':
			return leftNum !== null && rightNum !== null
				? leftNum !== rightNum
				: String(raw).trim().toLowerCase() !== String(warning.value).trim().toLowerCase();
		case 'contains':
			return String(matchFact?.value ?? raw)
				.toLowerCase()
				.includes(String(warning.value).toLowerCase());
		default:
			return false;
	}
}

export function buildLocalPreviewDecision(opts: {
	model: AskPersonModel;
	plan: ExecutionPlan;
	scope: AvailableValueScope;
	workflowId: Id;
	workflowName: string;
	spaceId: Id;
	spacePath: string;
	runDetail?: RunDetail | null;
	runSteps?: RunStep[];
	timeZone?: string;
}): { decision: Decision; runLabel: string } {
	const {
		model,
		plan,
		scope,
		workflowId,
		workflowName,
		spaceId,
		spacePath,
		runDetail,
		runSteps = [],
		timeZone
	} = opts;

	const tokenValues: Record<string, string> = {
		Order: '#1042',
		Customer: 'Jana Weber',
		Supplier: 'Nordlicht Leuchten GmbH',
		Amount: '€4,820.00',
		Refund: '€240.00',
		Partner: 'Brightwave Solutions'
	};

	const addRecord = (obj: unknown) => {
		if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return;
		for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
			if (v === null || v === undefined) continue;
			const str =
				typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean'
					? String(v)
					: JSON.stringify(v);
			tokenValues[k] = str;
			if (/^[a-z0-9_]+$/.test(k)) tokenValues[humanise(k)] = str;
			if (v && typeof v === 'object' && !Array.isArray(v)) {
				for (const [nk, nv] of Object.entries(v as Record<string, unknown>)) {
					if (nv === null || nv === undefined) continue;
					const nstr =
						typeof nv === 'string' || typeof nv === 'number' || typeof nv === 'boolean'
							? String(nv)
							: JSON.stringify(nv);
					tokenValues[`${k}.${nk}`] = nstr;
					tokenValues[nk] ??= nstr;
				}
			}
		}
	};

	for (const [k, f] of Object.entries(plan.inputSchema ?? {})) {
		if (f.default !== undefined && f.default !== null) {
			const val = strVal(f.default);
			tokenValues[k] = val;
			if (f.label) tokenValues[f.label] = val;
		}
	}

	for (const entry of scope.entries) {
		if (entry.previewValue !== null && entry.previewValue !== undefined) {
			const str = strVal(entry.previewValue);
			tokenValues[bracketLabelForEntry(entry, scope)] = str;
			tokenValues[entry.label] ??= str;
			tokenValues[entry.path] ??= str;
		}
	}

	if (runDetail) {
		addRecord(runDetail.inputs);
		const waitIdx = runSteps.findIndex(
			(s) => s.stepId === model.stepId || s.stepType === 'WaitForSignal'
		);
		const prior = waitIdx >= 0 ? runSteps.slice(0, waitIdx) : runSteps;
		for (const st of prior) {
			addRecord(st.outputs);
		}
		addRecord(runDetail.state);
	}

	const lowerMap = new Map<string, string>();
	for (const [k, v] of Object.entries(tokenValues)) {
		lowerMap.set(k.toLowerCase(), v);
	}

	const fill = (tpl: string) =>
		tpl.replace(/\[([^\]]+)\]/g, (_, token: string) => {
			if (tokenValues[token] !== undefined) return tokenValues[token];
			const lower = lowerMap.get(token.toLowerCase());
			if (lower !== undefined) return lower;
			const entry = findScopeEntryForBracketToken(token, scope);
			if (entry && entry.previewValue !== null && entry.previewValue !== undefined) {
				return strVal(entry.previewValue);
			}
			return token;
		});

	const resolvedFacts = model.facts.map((f) => ({
		key: f.key || f.label,
		label: f.label || f.key,
		value: fill(f.value)
	}));

	const factValues: Record<string, string | number | null> = {};
	for (const f of resolvedFacts) {
		const num = parseAskFactNumber(f.value);
		factValues[f.key] = num !== null ? num : f.value;
	}

	const warningValid =
		Boolean(model.warning?.text.trim()) &&
		(model.warning?.op === 'exists' || Boolean(model.warning?.fact.trim()));
	const warningMatches =
		warningValid && model.warning
			? evaluateLocalWarning(model.warning, resolvedFacts, factValues, tokenValues)
			: false;
	const warningText =
		warningMatches && model.warning?.text.trim() ? fill(model.warning.text) : null;

	let answer: Decision['answer'];
	if (model.mode === 'form') {
		answer = {
			kind: 'form',
			schema: formFieldsToSchema(model.formFields)
		};
	} else if (model.mode === 'yesno') {
		const yesAns = model.answers[0];
		const noAns = model.answers[1];
		answer = {
			kind: 'choice',
			field: 'decision',
			options: [
				{
					value: true,
					label: yesAns?.label || 'Yes',
					effect: yesAns?.effect.trim() ? fill(yesAns.effect) : null
				},
				{
					value: false,
					label: noAns?.label || 'No',
					effect: noAns?.effect.trim() ? fill(noAns.effect) : null
				}
			],
			default:
				model.defaultAnswer === 'true' ? true : model.defaultAnswer === 'false' ? false : null
		};
	} else {
		answer = {
			kind: 'choice',
			field: 'decision',
			options: model.answers.map((a) => ({
				value: a.value,
				label: a.label || 'New answer',
				effect: a.effect.trim() ? fill(a.effect) : null
			})),
			default: model.defaultAnswer
		};
	}

	const actionKey = model.actionKey || model.stepId;
	const decision: Decision = {
		id: `preview_${model.stepId}_${model.mode}`,
		requestId: 'req_preview',
		runId: runDetail?.id ?? 'run_preview',
		workflowId,
		workflowName,
		spaceId,
		spacePath,
		question: model.question.trim() ? fill(model.question) : 'Ask a person',
		why: model.why.trim() ? fill(model.why) : null,
		facts: resolvedFacts.map(({ label, value }) => ({ label, value })),
		questionKey: `${workflowId}/${actionKey}`,
		factValues,
		warning: warningText,
		answer,
		bulk: model.mode !== 'form' && model.answers.length > 0,
		assignee: model.assignee,
		deadline:
			model.within !== null && model.within > 0
				? {
						at: new Date(Date.now() + model.within).toISOString(),
						onTimeout: model.onTimeout
					}
				: null,
		askedAt: new Date().toISOString(),
		status: 'open',
		answered: null
	};

	const runLabel = runDetail
		? `${runDetail.runLabel || runDetail.startedBy} · ${clock(runDetail.startedAt, timeZone)}`
		: 'Sample from workflow inputs';

	return { decision, runLabel };
}

export function validateAskPersonModel(model: AskPersonModel): ValidationProblem[] {
	const problems: ValidationProblem[] = [];

	if (!model.question.trim()) {
		problems.push({
			code: 'missing_question',
			severity: 'error',
			stepId: model.stepId,
			field: 'label',
			message: 'Ask a person needs a question.'
		});
	}

	if (model.mode === 'choice') {
		const nonEmpty = model.answers.filter((a) => a.label.trim().length > 0);
		if (nonEmpty.length < 2) {
			problems.push({
				code: 'too_few_answers',
				severity: 'error',
				stepId: model.stepId,
				field: 'responseSchema',
				message: 'Ask a person needs at least two answers.'
			});
		} else if (model.answers.some((a) => !a.label.trim())) {
			problems.push({
				code: 'blank_answer_label',
				severity: 'error',
				stepId: model.stepId,
				field: 'responseSchema',
				message: 'Every answer needs a name.'
			});
		}
	} else if (model.mode === 'yesno') {
		const nonEmpty = model.answers.filter((a) => a.label.trim().length > 0);
		if (nonEmpty.length < 2) {
			problems.push({
				code: 'too_few_answers',
				severity: 'error',
				stepId: model.stepId,
				field: 'responseSchema',
				message: 'Both Yes and No answers need a name.'
			});
		} else if (model.answers.some((a) => !a.label.trim())) {
			problems.push({
				code: 'blank_answer_label',
				severity: 'error',
				stepId: model.stepId,
				field: 'responseSchema',
				message: 'Every answer needs a name.'
			});
		}
	} else if (model.mode === 'form') {
		if (model.formFields.length === 0) {
			problems.push({
				code: 'empty_form',
				severity: 'error',
				stepId: model.stepId,
				field: 'responseSchema',
				message: 'Add at least one form field.'
			});
		}
	}

	return problems;
}

export function canPublishAskPerson(model: AskPersonModel): boolean {
	return validateAskPersonModel(model).length === 0;
}
