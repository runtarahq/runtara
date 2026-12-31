import type {
	ConditionExpr,
	ConditionRule,
	ConnectionSummary,
	ExecutionPlan,
	ExecutionStep,
	Id,
	MappingValue,
	RunDetail,
	RunStep,
	SchemaField,
	StepTypeSchema,
	ValidationProblem
} from '#lib/api/types.js';
import { formatMappingValueWords, getStepKindMeta } from './catalog.js';
import {
	availableValuesAt,
	getOutgoingEdges,
	type AvailableValueEntry,
	type AvailableValueScope
} from './graph.js';

export const BUILTIN_SCOPE_IDS: ReadonlySet<string> = new Set([
	'__input',
	'input',
	'__loop',
	'loop',
	'__error',
	'error'
]);

export interface SlotIssue {
	severity: 'error' | 'warning';
	code:
		| 'required_empty'
		| 'removed_reference'
		| 'out_of_scope_reference'
		| 'type_mismatch'
		| 'invalid_template_ref';
	message: string;
}

export interface SlotCheckResult {
	valid: boolean;
	severity: 'error' | 'warning' | null;
	message: string | null;
	issues: SlotIssue[];
	mayBeMissing: boolean;
	actualType: string | null;
}

export interface ResolvedReference {
	stepId: string;
	path: string;
	entry: AvailableValueEntry | null;
	rootEntry: AvailableValueEntry | null;
	exists: boolean;
	inScope: boolean;
	mayBeMissing: boolean;
	resolvedType: string | null;
	previewValue: unknown;
	displayLabel: string;
}

export type TemplateSegment =
	| { kind: 'text'; text: string }
	| {
			kind: 'ref';
			raw: string;
			stepId: string;
			path: string;
			display: string;
			entry: AvailableValueEntry | null;
			missing: boolean;
			mayBeMissing: boolean;
	  };

export type SlotMode = MappingValue['type'];
export type SlotModeCache = Partial<Record<SlotMode, MappingValue>>;

export interface LookupContext {
	plan: ExecutionPlan;
	scope?: AvailableValueScope;
	stepNames?: Record<string, string>;
	previewSteps?: RunStep[];
	runDetail?: RunDetail | null;
}

export interface ValidateSlotOptions extends LookupContext {
	expectedType?: string;
	required?: boolean;
	fieldLabel?: string;
}

export function normalizeBuiltinStepId(stepId?: string): string {
	if (!stepId || stepId === 'input' || stepId === '__input') return '__input';
	if (stepId === 'loop' || stepId === '__loop') return '__loop';
	if (stepId === 'error' || stepId === '__error') return '__error';
	return stepId;
}

export function humanTypeName(t: string): string {
	switch (t) {
		case 'integer':
			return 'whole number';
		case 'number':
			return 'number';
		case 'string':
			return 'text';
		case 'boolean':
			return 'yes/no';
		case 'array':
			return 'list';
		case 'object':
			return 'group';
		case 'connection':
			return 'connection';
		case 'file':
			return 'file';
		default:
			return t || 'value';
	}
}

export function inferTypeFromValue(v: unknown): string | null {
	if (v === undefined || v === null) return null;
	if (Array.isArray(v)) return 'array';
	switch (typeof v) {
		case 'string':
			return 'string';
		case 'boolean':
			return 'boolean';
		case 'number':
			return Number.isInteger(v) ? 'integer' : 'number';
		case 'object':
			return 'object';
		default:
			return null;
	}
}

export function areTypesCompatible(expected?: string | null, actual?: string | null): boolean {
	if (
		!expected ||
		!actual ||
		expected === 'any' ||
		expected === 'unknown' ||
		actual === 'any' ||
		actual === 'unknown'
	) {
		return true;
	}
	if (expected === actual) return true;
	if (expected === 'number' && actual === 'integer') return true;
	if (expected === 'connection' && actual === 'string') return true;
	if (expected === 'string' && actual === 'template') return true;
	return false;
}

export function walkJsonPath(root: unknown, path: string): { found: boolean; value: unknown } {
	if (!path) {
		return { found: root !== undefined, value: root };
	}
	const segments = path
		.replace(/\[(\d+)\]/g, '.$1')
		.split('.')
		.filter((s) => s.length > 0);
	let cur: unknown = root;
	for (const seg of segments) {
		if (cur === null || cur === undefined) {
			return { found: false, value: undefined };
		}
		if (Array.isArray(cur)) {
			if (!/^\d+$/.test(seg)) return { found: false, value: undefined };
			const idx = Number(seg);
			if (idx < 0 || idx >= cur.length) return { found: false, value: undefined };
			cur = cur[idx];
		} else if (typeof cur === 'object') {
			if (!Object.prototype.hasOwnProperty.call(cur, seg)) {
				return { found: false, value: undefined };
			}
			cur = (cur as Record<string, unknown>)[seg];
		} else {
			return { found: false, value: undefined };
		}
	}
	return { found: true, value: cur };
}

function operationalStepOrder(plan: ExecutionPlan): Id[] {
	const steps = plan.steps ?? {};
	const order: Id[] = [];
	const visited = new Set<Id>();
	const q: Id[] = [];
	if (plan.entryPoint && steps[plan.entryPoint]) q.push(plan.entryPoint);

	while (q.length > 0) {
		const id = q.shift()!;
		if (visited.has(id)) continue;
		visited.add(id);
		const st = steps[id];
		if (!st) continue;
		if (st.stepType !== 'Finish' && st.stepType !== 'Error') {
			order.push(id);
		}
		for (const e of getOutgoingEdges(st)) {
			if (steps[e.targetId] && !visited.has(e.targetId)) {
				q.push(e.targetId);
			}
		}
	}
	return order;
}

export function findRunStep(
	plan: ExecutionPlan,
	stepId: Id,
	previewSteps?: RunStep[]
): RunStep | undefined {
	if (!previewSteps || previewSteps.length === 0) return undefined;
	const exact = previewSteps.find((rs) => rs.stepId === stepId);
	if (exact) return exact;

	const step = plan.steps?.[stepId];
	if (step?.name?.trim()) {
		const byName = previewSteps.find((rs) => rs.stepName === step.name);
		if (byName) return byName;
	}

	const opOrder = operationalStepOrder(plan);
	const opIdx = opOrder.indexOf(stepId);
	if (opIdx !== -1) {
		const byNumber = previewSteps.find((rs) => rs.number === opIdx + 1);
		if (byNumber) return byNumber;
	}
	// Step ids are opaque: no number is read out of one.
	return undefined;
}

function unwrapImmediateOutputs(
	outputs?: Record<string, MappingValue>
): Record<string, unknown> | undefined {
	if (!outputs) return undefined;
	const out: Record<string, unknown> = {};
	let hasAny = false;
	for (const [k, v] of Object.entries(outputs)) {
		if (v && v.type === 'immediate') {
			out[k] = v.value;
			hasAny = true;
		}
	}
	return hasAny ? out : undefined;
}

function stepDefinesField(step: ExecutionStep, rootKey: string): boolean | null {
	const hasSchema =
		Boolean(step.outputSchema && Object.keys(step.outputSchema).length > 0) ||
		Boolean(step.outputs && Object.keys(step.outputs).length > 0) ||
		Boolean(
			step.stepType === 'WaitForSignal' &&
			step.responseSchema &&
			Object.keys(step.responseSchema).length > 0
		);

	if (!hasSchema) return null;
	if (step.outputSchema && rootKey in step.outputSchema) return true;
	if (step.outputs && rootKey in step.outputs) return true;
	if (step.stepType === 'WaitForSignal' && step.responseSchema && rootKey in step.responseSchema) {
		return true;
	}
	if (step.stepType === 'Switch') {
		for (const c of step.cases ?? []) {
			if (c.outputs && rootKey in c.outputs) return true;
		}
	}
	return false;
}

export function resolveReference(
	ref: Extract<MappingValue, { type: 'reference' }>,
	ctx: LookupContext
): ResolvedReference {
	const normStepId = normalizeBuiltinStepId(ref.stepId);
	const entries = ctx.scope?.entries ?? [];
	const displayLabel = formatMappingValueWords({ ...ref, stepId: normStepId }, ctx.stepNames);

	const matchesStep = (e: AvailableValueEntry) => normalizeBuiltinStepId(e.stepId) === normStepId;

	const exactEntry = entries.find((e) => matchesStep(e) && e.path === ref.path) ?? null;

	let rootEntry: AvailableValueEntry | null = exactEntry;
	if (!rootEntry && ref.path) {
		let bestLen = -1;
		for (const e of entries) {
			if (!matchesStep(e)) continue;
			if (
				ref.path === e.path ||
				ref.path.startsWith(e.path + '.') ||
				ref.path.startsWith(e.path + '[')
			) {
				if (e.path.length > bestLen) {
					bestLen = e.path.length;
					rootEntry = e;
				}
			}
		}
	}

	const rootKey = ref.path.replace(/\[(\d+)\]/g, '.$1').split('.')[0] ?? '';
	const runInputs =
		ctx.runDetail?.inputs &&
		typeof ctx.runDetail.inputs === 'object' &&
		!Array.isArray(ctx.runDetail.inputs)
			? (ctx.runDetail.inputs as Record<string, unknown>)
			: undefined;

	let exists = false;
	let inScope = false;

	if (normStepId === '__input') {
		const hasSchema = Boolean(ctx.plan.inputSchema && Object.keys(ctx.plan.inputSchema).length > 0);
		if (rootEntry) {
			exists = true;
			inScope = true;
		} else if (hasSchema) {
			exists = Boolean(rootKey && ctx.plan.inputSchema?.[rootKey]);
			inScope = exists;
		} else if (runInputs) {
			exists = Boolean(rootKey && rootKey in runInputs);
			inScope = exists;
		}
	} else if (normStepId === '__loop' || normStepId === '__error') {
		exists = Boolean(rootEntry);
		inScope = Boolean(rootEntry);
	} else {
		const step = ctx.plan.steps?.[normStepId];
		if (!step) {
			exists = false;
			inScope = false;
		} else {
			const runStep = findRunStep(ctx.plan, normStepId, ctx.previewSteps);
			const runOut =
				runStep?.outputs && typeof runStep.outputs === 'object' && !Array.isArray(runStep.outputs)
					? (runStep.outputs as Record<string, unknown>)
					: undefined;
			const schemaMatch = rootKey ? stepDefinesField(step, rootKey) : null;
			const inRunOut = Boolean(runOut && rootKey && rootKey in runOut);
			const stepInScope = Boolean(rootEntry || ctx.scope?.byStepId.has(normStepId));

			if (rootEntry) {
				if (schemaMatch === false && !inRunOut) {
					exists = false;
					inScope = false;
				} else {
					exists = true;
					inScope = true;
				}
			} else if (schemaMatch === false && !inRunOut) {
				exists = false;
				inScope = false;
			} else if (schemaMatch === true || inRunOut) {
				exists = true;
				inScope = stepInScope;
			} else {
				// Step exists, no restrictive schema excludes rootKey, check if step is in scope
				exists = Boolean(ref.path);
				inScope = stepInScope;
			}
		}
	}

	let previewValue: unknown = undefined;
	if (exists) {
		if (normStepId === '__input') {
			const fromRun = runInputs
				? walkJsonPath(runInputs, ref.path)
				: { found: false, value: undefined };
			if (fromRun.found) {
				previewValue = fromRun.value;
			} else if (
				exactEntry &&
				exactEntry.previewValue !== null &&
				exactEntry.previewValue !== undefined
			) {
				previewValue = exactEntry.previewValue;
			} else if (
				rootEntry &&
				rootEntry.previewValue !== null &&
				rootEntry.previewValue !== undefined
			) {
				const rem = ref.path.slice(rootEntry.path.length).replace(/^\./, '');
				const walked = walkJsonPath(rootEntry.previewValue, rem);
				previewValue = walked.found ? walked.value : undefined;
			} else if (rootKey && ctx.plan.inputSchema?.[rootKey]?.default !== undefined) {
				const rem = ref.path.slice(rootKey.length).replace(/^\./, '');
				const walked = walkJsonPath(ctx.plan.inputSchema[rootKey].default, rem);
				previewValue = walked.found ? walked.value : undefined;
			}
		} else if (normStepId === '__loop' || normStepId === '__error') {
			if (exactEntry) {
				previewValue = exactEntry.previewValue ?? undefined;
			} else if (
				rootEntry &&
				rootEntry.previewValue !== null &&
				rootEntry.previewValue !== undefined
			) {
				const rem = ref.path.slice(rootEntry.path.length).replace(/^\./, '');
				const walked = walkJsonPath(rootEntry.previewValue, rem);
				previewValue = walked.found ? walked.value : undefined;
			}
		} else {
			const runStep = findRunStep(ctx.plan, normStepId, ctx.previewSteps);
			const walkedRun =
				runStep?.outputs !== undefined && runStep?.outputs !== null
					? walkJsonPath(runStep.outputs, ref.path)
					: { found: false, value: undefined };
			if (walkedRun.found) {
				previewValue = walkedRun.value;
			} else if (
				exactEntry &&
				exactEntry.previewValue !== null &&
				exactEntry.previewValue !== undefined
			) {
				previewValue = exactEntry.previewValue;
			} else if (
				rootEntry &&
				rootEntry.previewValue !== null &&
				rootEntry.previewValue !== undefined
			) {
				const rem = ref.path.slice(rootEntry.path.length).replace(/^\./, '');
				const walked = walkJsonPath(rootEntry.previewValue, rem);
				previewValue = walked.found ? walked.value : undefined;
			} else {
				const step = ctx.plan.steps?.[normStepId];
				const immOut = unwrapImmediateOutputs(step?.outputs);
				if (immOut) {
					const walkedImm = walkJsonPath(immOut, ref.path);
					if (walkedImm.found) previewValue = walkedImm.value;
				}
			}
		}
	}

	const mayBeMissing = Boolean(rootEntry && !rootEntry.guaranteed);
	const resolvedType =
		ref.typeHint?.trim() ||
		(exactEntry && exactEntry.type !== 'unknown' ? exactEntry.type : null) ||
		inferTypeFromValue(previewValue) ||
		(rootEntry && ref.path === rootEntry.path && rootEntry.type !== 'unknown'
			? rootEntry.type
			: null);

	return {
		stepId: normStepId,
		path: ref.path,
		entry: exactEntry,
		rootEntry,
		exists,
		inScope,
		mayBeMissing,
		resolvedType,
		previewValue,
		displayLabel
	};
}

function unknownToStr(v: unknown): string {
	if (typeof v === 'string') return v;
	if (typeof v === 'number' || typeof v === 'boolean') return String(v);
	if (v === null || v === undefined) return '';
	return JSON.stringify(v);
}

export function lookupPreviewValue(
	value: MappingValue | undefined,
	ctx: LookupContext
): { found: boolean; value: unknown } {
	if (!value) return { found: false, value: undefined };
	switch (value.type) {
		case 'immediate':
			return { found: value.value !== undefined, value: value.value };
		case 'reference': {
			const res = resolveReference(value, ctx);
			if (!res.exists) return { found: false, value: undefined };
			if (res.previewValue !== undefined && res.previewValue !== null) {
				return { found: true, value: res.previewValue };
			}
			if (value.default !== undefined) {
				return { found: true, value: value.default };
			}
			return { found: false, value: undefined };
		}
		case 'template': {
			const segs = parseTemplateSegments(
				value.template,
				ctx.scope ?? { entries: [], byStepId: new Map() },
				ctx.stepNames,
				ctx.plan
			);
			const text = segs
				.map((s) => {
					if (s.kind === 'text') return s.text;
					const pv = lookupPreviewValue({ type: 'reference', stepId: s.stepId, path: s.path }, ctx);
					return pv.found && pv.value !== undefined && pv.value !== null
						? unknownToStr(pv.value)
						: s.raw;
				})
				.join('');
			return { found: true, value: text };
		}
		case 'composite': {
			if (value.items) {
				return {
					found: true,
					value: value.items.map((it) => lookupPreviewValue(it, ctx).value)
				};
			}
			const out: Record<string, unknown> = {};
			for (const [k, v] of Object.entries(value.fields ?? {})) {
				out[k] = lookupPreviewValue(v, ctx).value;
			}
			return { found: true, value: out };
		}
	}
}

export function formatPreviewValue(val: unknown, maxLen = 40): string {
	if (val === undefined || val === null) return '';
	if (typeof val === 'string') {
		return val.length > maxLen ? `${val.slice(0, maxLen - 1)}…` : val;
	}
	if (typeof val === 'number' || typeof val === 'boolean') return String(val);
	if (Array.isArray(val)) return `${val.length} ${val.length === 1 ? 'item' : 'items'}`;
	if (typeof val === 'object') {
		const keys = Object.keys(val);
		if (keys.length === 0) return 'empty group';
		return `{${keys.slice(0, 3).join(', ')}${keys.length > 3 ? ', …' : ''}}`;
	}
	return '';
}

export function isEmptyMappingValue(v?: MappingValue): boolean {
	if (!v) return true;
	switch (v.type) {
		case 'immediate':
			return (
				v.value === undefined ||
				v.value === null ||
				(typeof v.value === 'string' && v.value.trim() === '')
			);
		case 'template':
			return v.template.trim() === '';
		case 'reference':
			return !v.path.trim();
		case 'composite':
			return Object.keys(v.fields ?? {}).length === 0 && (v.items?.length ?? 0) === 0;
	}
}

export function validateMappingSlot(
	value: MappingValue | undefined,
	opts: ValidateSlotOptions
): SlotCheckResult {
	const issues: SlotIssue[] = [];
	let mayBeMissing = false;
	let actualType: string | null = null;

	const empty = isEmptyMappingValue(value);
	if (opts.required && empty) {
		issues.push({
			severity: 'error',
			code: 'required_empty',
			message: `${opts.fieldLabel ?? 'This value'} is required.`
		});
	}

	if (value && !empty) {
		switch (value.type) {
			case 'reference': {
				const res = resolveReference(value, opts);
				mayBeMissing = res.mayBeMissing;
				actualType = res.resolvedType;
				const fieldName = value.path || 'step';
				if (!res.exists) {
					issues.push({
						severity: 'error',
						code: 'removed_reference',
						message: `The ${fieldName} field this used was removed. Pick another value or choose a different step.`
					});
				} else if (!res.inScope) {
					const stepLabel = opts.stepNames?.[res.stepId] ?? res.stepId;
					issues.push({
						severity: 'error',
						code: 'out_of_scope_reference',
						message: `The ${fieldName} field from "${stepLabel}" is not available at this step.`
					});
				} else if (
					opts.expectedType &&
					res.resolvedType &&
					!areTypesCompatible(opts.expectedType, res.resolvedType)
				) {
					issues.push({
						severity: 'warning',
						code: 'type_mismatch',
						message: `Expected ${humanTypeName(opts.expectedType)}, got ${humanTypeName(res.resolvedType)}.`
					});
				}
				break;
			}
			case 'immediate': {
				actualType = inferTypeFromValue(value.value);
				if (opts.expectedType && actualType && !areTypesCompatible(opts.expectedType, actualType)) {
					issues.push({
						severity: 'warning',
						code: 'type_mismatch',
						message: `Expected ${humanTypeName(opts.expectedType)}, got ${humanTypeName(actualType)}.`
					});
				}
				break;
			}
			case 'template': {
				actualType = 'string';
				const scope = opts.scope ?? { entries: [], byStepId: new Map() };
				const segs = parseTemplateSegments(value.template, scope, opts.stepNames, opts.plan);
				for (const seg of segs) {
					if (seg.kind !== 'ref') continue;
					if (seg.mayBeMissing) mayBeMissing = true;
					if (seg.missing) {
						issues.push({
							severity: 'error',
							code: 'invalid_template_ref',
							message: `The ${seg.path || seg.raw} field this used was removed. Pick another value.`
						});
					}
				}
				if (opts.expectedType && !areTypesCompatible(opts.expectedType, 'string')) {
					issues.push({
						severity: 'warning',
						code: 'type_mismatch',
						message: `Expected ${humanTypeName(opts.expectedType)}, got ${humanTypeName('string')}.`
					});
				}
				break;
			}
			case 'composite': {
				actualType = value.items ? 'array' : 'object';
				const children = [...Object.values(value.fields ?? {}), ...(value.items ?? [])];
				for (const child of children) {
					const childRes = validateMappingSlot(child, {
						...opts,
						expectedType: undefined,
						required: false
					});
					if (childRes.mayBeMissing) mayBeMissing = true;
					issues.push(...childRes.issues);
				}
				if (opts.expectedType && actualType && !areTypesCompatible(opts.expectedType, actualType)) {
					issues.push({
						severity: 'warning',
						code: 'type_mismatch',
						message: `Expected ${humanTypeName(opts.expectedType)}, got ${humanTypeName(actualType)}.`
					});
				}
				break;
			}
		}
	}

	const firstError = issues.find((i) => i.severity === 'error');
	const firstWarning = issues.find((i) => i.severity === 'warning');
	const top = firstError ?? firstWarning ?? null;
	return {
		valid: !firstError,
		severity: top ? top.severity : null,
		message: top ? top.message : null,
		issues,
		mayBeMissing,
		actualType
	};
}

function collectConditionDiagnostics(
	expr: ConditionExpr | undefined,
	stepId: Id,
	field: string,
	opts: ValidateSlotOptions,
	out: ValidationProblem[]
) {
	if (!expr) return;
	for (const r of expr.rules ?? []) {
		if ('logic' in r && Array.isArray(r.rules)) {
			collectConditionDiagnostics(r, stepId, field, opts, out);
		} else {
			const rule = r as ConditionRule;
			if (rule.fact) {
				const res = validateMappingSlot(rule.fact, { ...opts, required: false });
				for (const issue of res.issues) {
					out.push({
						code: issue.code,
						severity: issue.severity,
						stepId,
						field,
						message: issue.message
					});
				}
			}
			if (rule.value) {
				const res = validateMappingSlot(rule.value, { ...opts, required: false });
				for (const issue of res.issues) {
					out.push({
						code: issue.code,
						severity: issue.severity,
						stepId,
						field,
						message: issue.message
					});
				}
			}
		}
	}
}

export function collectStepDiagnostics(
	step: ExecutionStep,
	plan: ExecutionPlan,
	opts?: {
		scope?: AvailableValueScope;
		stepNames?: Record<string, string>;
		previewSteps?: RunStep[];
		runDetail?: RunDetail | null;
		stepTypeSchema?: StepTypeSchema | null;
		nonBlockingSchemaErrors?: boolean;
	}
): ValidationProblem[] {
	const scope =
		opts?.scope ??
		availableValuesAt(plan, step.id, opts?.previewSteps, opts?.runDetail ?? undefined);
	const baseOpts: ValidateSlotOptions = {
		plan,
		scope,
		stepNames: opts?.stepNames,
		previewSteps: opts?.previewSteps,
		runDetail: opts?.runDetail
	};
	const problems: ValidationProblem[] = [];

	const checkSlot = (
		val: MappingValue | undefined,
		field: string,
		extra?: Partial<ValidateSlotOptions>
	) => {
		const res = validateMappingSlot(val, { ...baseOpts, ...extra });
		for (const issue of res.issues) {
			problems.push({
				code: issue.code,
				severity: issue.severity,
				stepId: step.id,
				field,
				message: issue.message
			});
		}
	};

	if (step.connectionRef) {
		checkSlot(step.connectionRef, 'connectionRef', { expectedType: 'connection' });
	}
	if (step.items) {
		checkSlot(step.items, 'items', { expectedType: 'array', fieldLabel: 'Items' });
	}
	if (step.until) {
		checkSlot(step.until, 'until', { expectedType: 'string', fieldLabel: 'Until' });
	}
	if (step.maxConcurrency && typeof step.maxConcurrency === 'object') {
		checkSlot(step.maxConcurrency, 'maxConcurrency', { expectedType: 'integer' });
	}
	if (step.maxIterations && typeof step.maxIterations === 'object') {
		checkSlot(step.maxIterations, 'maxIterations', { expectedType: 'integer' });
	}
	if (step.durationMs && typeof step.durationMs === 'object') {
		checkSlot(step.durationMs, 'durationMs', { expectedType: 'number' });
	}
	if (step.message && typeof step.message === 'object') {
		checkSlot(step.message, 'message', { expectedType: 'string' });
	}
	const schemaFields = opts?.stepTypeSchema?.fields;
	const capSeverity = (sev: 'error' | 'warning'): 'error' | 'warning' =>
		opts?.nonBlockingSchemaErrors && sev === 'error' ? 'warning' : sev;
	const isReferenceIssueCode = (code: string) =>
		code === 'removed_reference' ||
		code === 'out_of_scope_reference' ||
		code === 'invalid_template_ref';

	for (const [k, v] of Object.entries(step.inputMapping ?? {})) {
		const sf = schemaFields?.[k];
		if (sf) {
			const res = validateMappingSlot(v, {
				...baseOpts,
				fieldLabel: sf.label || k,
				expectedType: sf.type,
				required: Boolean(sf.required)
			});
			for (const issue of res.issues) {
				problems.push({
					code: issue.code,
					severity: isReferenceIssueCode(issue.code) ? issue.severity : capSeverity(issue.severity),
					stepId: step.id,
					field: `inputMapping.${k}`,
					message: issue.message
				});
			}
		} else {
			checkSlot(v, `inputMapping.${k}`, { fieldLabel: k });
		}
	}
	if (schemaFields) {
		for (const [k, sf] of Object.entries(schemaFields)) {
			if (k === 'name') continue;
			if (!step.inputMapping || !(k in step.inputMapping)) {
				const rawVal = (step as Record<string, unknown>)[k];
				if (rawVal && typeof rawVal === 'object' && 'type' in rawVal) {
					const res = validateMappingSlot(rawVal as MappingValue, {
						...baseOpts,
						fieldLabel: sf.label || k,
						expectedType: sf.type,
						required: Boolean(sf.required)
					});
					for (const issue of res.issues) {
						problems.push({
							code: issue.code,
							severity: isReferenceIssueCode(issue.code)
								? issue.severity
								: capSeverity(issue.severity),
							stepId: step.id,
							field: `inputMapping.${k}`,
							message: issue.message
						});
					}
				} else if (
					sf.required &&
					(rawVal === undefined ||
						rawVal === null ||
						(typeof rawVal === 'string' && rawVal.trim() === ''))
				) {
					problems.push({
						severity: capSeverity('error'),
						code: 'required_empty',
						stepId: step.id,
						field: `inputMapping.${k}`,
						message: `${sf.label || k} is required.`
					});
				}
			}
		}
	}
	for (const [k, v] of Object.entries(step.context ?? {})) {
		checkSlot(v, `context.${k}`, { fieldLabel: k });
	}
	for (const [k, v] of Object.entries(step.outputs ?? {})) {
		checkSlot(v, `outputs.${k}`, { fieldLabel: k });
	}
	for (const c of step.cases ?? []) {
		for (const [k, v] of Object.entries(c.outputs ?? {})) {
			checkSlot(v, `cases.${k}`, { fieldLabel: k });
		}
	}

	collectConditionDiagnostics(step.condition, step.id, 'condition', baseOpts, problems);
	(step.conditionalPaths ?? []).forEach((cp, idx) => {
		collectConditionDiagnostics(
			cp.condition,
			step.id,
			`conditionalPaths.${idx}`,
			baseOpts,
			problems
		);
	});
	(step.errorPaths ?? []).forEach((ep, idx) => {
		const errScope: AvailableValueScope = {
			entries: [
				...scope.entries,
				{
					key: '__error.code',
					stepId: '__error',
					path: 'code',
					label: 'Error code',
					sourceLabel: 'If it fails',
					type: 'string',
					guaranteed: true,
					previewValue: 'TIMEOUT',
					scopeKind: 'error'
				},
				{
					key: '__error.message',
					stepId: '__error',
					path: 'message',
					label: 'Error message',
					sourceLabel: 'If it fails',
					type: 'string',
					guaranteed: true,
					previewValue: 'Request timed out',
					scopeKind: 'error'
				},
				{
					key: '__error.kind',
					stepId: '__error',
					path: 'kind',
					label: 'Error kind',
					sourceLabel: 'If it fails',
					type: 'string',
					guaranteed: true,
					previewValue: 'temporary',
					scopeKind: 'error'
				}
			],
			byStepId: scope.byStepId
		};
		collectConditionDiagnostics(
			ep.condition,
			step.id,
			`errorPaths.${idx}`,
			{ ...baseOpts, scope: errScope },
			problems
		);
	});

	return problems;
}

export function clonePlain<T>(value: T, seen = new WeakMap<object, unknown>()): T {
	if (value === null || typeof value !== 'object') {
		return value;
	}
	if (value instanceof Date) {
		return new Date(value.getTime()) as unknown as T;
	}
	if (value instanceof RegExp) {
		return new RegExp(value.source, value.flags) as unknown as T;
	}
	const objRef = value as unknown as object;
	if (seen.has(objRef)) {
		return seen.get(objRef) as T;
	}
	if (Array.isArray(value)) {
		const arr: unknown[] = [];
		seen.set(objRef, arr);
		for (let i = 0; i < value.length; i += 1) {
			arr.push(clonePlain(value[i], seen));
		}
		return arr as unknown as T;
	}
	if (value instanceof Set) {
		const outSet = new Set<unknown>();
		seen.set(objRef, outSet);
		for (const item of value) {
			outSet.add(clonePlain(item, seen));
		}
		return outSet as unknown as T;
	}
	if (value instanceof Map) {
		const outMap = new Map<unknown, unknown>();
		seen.set(objRef, outMap);
		for (const [k, v] of value.entries()) {
			outMap.set(clonePlain(k, seen), clonePlain(v, seen));
		}
		return outMap as unknown as T;
	}
	const out: Record<string, unknown> = {};
	seen.set(objRef, out);
	for (const k of Object.keys(objRef)) {
		out[k] = clonePlain((objRef as Record<string, unknown>)[k], seen);
	}
	return out as T;
}

export function createSlotCache(initial?: MappingValue): SlotModeCache {
	if (!initial) return {};
	return { [initial.type]: clonePlain(initial) };
}

export function defaultValueForSchemaType(type?: string): unknown {
	switch (type) {
		case 'boolean':
			return false;
		case 'integer':
		case 'number':
			return 0;
		case 'array':
			return [];
		case 'object':
			return {};
		default:
			return '';
	}
}

export function switchSlotMode(
	current: MappingValue | undefined,
	nextMode: SlotMode,
	cache: SlotModeCache,
	field?: SchemaField
): { value: MappingValue; cache: SlotModeCache } {
	const nextCache: SlotModeCache = { ...cache };
	if (current) {
		nextCache[current.type] = clonePlain(current);
	}
	const cached = nextCache[nextMode];
	if (cached) {
		return {
			value: clonePlain(cached),
			cache: nextCache
		};
	}

	let value: MappingValue;
	switch (nextMode) {
		case 'immediate':
			value = {
				type: 'immediate',
				value:
					field?.default !== undefined
						? clonePlain(field.default)
						: defaultValueForSchemaType(field?.type)
			};
			break;
		case 'reference':
			value = { type: 'reference', stepId: '__input', path: '' };
			break;
		case 'template':
			if (current?.type === 'reference' && current.path) {
				value = {
					type: 'template',
					template: `{{${normalizeBuiltinStepId(current.stepId)}.${current.path}}}`
				};
			} else if (current?.type === 'immediate' && typeof current.value === 'string') {
				value = { type: 'template', template: current.value };
			} else {
				value = { type: 'template', template: '' };
			}
			break;
		case 'composite':
			value =
				field?.type === 'array'
					? { type: 'composite', items: [] }
					: { type: 'composite', fields: {} };
			break;
	}
	nextCache[nextMode] = clonePlain(value);
	return { value, cache: nextCache };
}

export function updateReferenceMetadata(
	ref: Extract<MappingValue, { type: 'reference' }>,
	patch: { default?: unknown; typeHint?: string }
): Extract<MappingValue, { type: 'reference' }> {
	const next: Extract<MappingValue, { type: 'reference' }> = {
		type: 'reference',
		stepId: ref.stepId,
		path: ref.path
	};
	const nextDefault = 'default' in patch ? patch.default : ref.default;
	if (nextDefault !== undefined && nextDefault !== '') {
		next.default = nextDefault;
	}
	const nextTypeHint = 'typeHint' in patch ? patch.typeHint : ref.typeHint;
	if (nextTypeHint && nextTypeHint.trim()) {
		next.typeHint = nextTypeHint.trim();
	}
	return next;
}

export function normalizeMappingForSave(v: MappingValue | undefined): MappingValue | undefined {
	if (!v) return undefined;
	switch (v.type) {
		case 'reference': {
			const next: Extract<MappingValue, { type: 'reference' }> = {
				type: 'reference',
				stepId: v.stepId,
				path: v.path
			};
			if (v.default !== undefined && v.default !== '') next.default = v.default;
			if (v.typeHint && v.typeHint.trim()) next.typeHint = v.typeHint.trim();
			return next;
		}
		case 'composite': {
			if (v.items) {
				return {
					type: 'composite',
					items: v.items
						.map((it) => normalizeMappingForSave(it))
						.filter((it): it is MappingValue => Boolean(it))
				};
			}
			const fields: Record<string, MappingValue> = {};
			for (const [k, child] of Object.entries(v.fields ?? {})) {
				const norm = normalizeMappingForSave(child);
				if (norm) fields[k] = norm;
			}
			return { type: 'composite', fields };
		}
		default:
			return clonePlain(v);
	}
}

export function resolveConnectionDisplay(
	step: Pick<ExecutionStep, 'connectionId' | 'connectionRef'>,
	connections: ConnectionSummary[],
	ctx: LookupContext
): {
	mode: 'id' | 'ref';
	label: string;
	resolvedConnection: ConnectionSummary | null;
} {
	if (step.connectionRef) {
		const pv = lookupPreviewValue(step.connectionRef, ctx);
		const val = pv.found ? unknownToStr(pv.value) : '';
		const conn = val ? (connections.find((c) => c.id === val || c.title === val) ?? null) : null;
		return {
			mode: 'ref',
			label: `From an input (${formatMappingValueWords(step.connectionRef, ctx.stepNames)})`,
			resolvedConnection: conn
		};
	}
	const conn = step.connectionId
		? (connections.find((c) => c.id === step.connectionId) ?? null)
		: null;
	return {
		mode: 'id',
		label: conn?.title ?? step.connectionId ?? 'Pick a connection',
		resolvedConnection: conn
	};
}

function findEntryInScope(
	scope: AvailableValueScope,
	stepId: string,
	path: string
): { exact: AvailableValueEntry | null; root: AvailableValueEntry | null } {
	const norm = normalizeBuiltinStepId(stepId);
	const exact =
		scope.entries.find((e) => normalizeBuiltinStepId(e.stepId) === norm && e.path === path) ?? null;
	if (exact) return { exact, root: exact };

	let root: AvailableValueEntry | null = null;
	let bestLen = -1;
	for (const e of scope.entries) {
		if (normalizeBuiltinStepId(e.stepId) !== norm) continue;
		if (path === e.path || path.startsWith(e.path + '.') || path.startsWith(e.path + '[')) {
			if (e.path.length > bestLen) {
				bestLen = e.path.length;
				root = e;
			}
		}
	}
	return { exact: null, root };
}

export function parseTemplateSegments(
	template: string,
	scope: AvailableValueScope,
	stepNames?: Record<string, string>,
	plan?: ExecutionPlan
): TemplateSegment[] {
	if (!template) return [];
	const segments: TemplateSegment[] = [];
	const re = /\{\{([^}]+)\}\}|\[([^\]]+)\]/g;
	let lastIndex = 0;
	let match: RegExpExecArray | null;

	while ((match = re.exec(template)) !== null) {
		if (match.index > lastIndex) {
			segments.push({ kind: 'text', text: template.slice(lastIndex, match.index) });
		}
		const raw = match[0];
		if (match[1] !== undefined) {
			const expr = match[1].trim();
			const dotIdx = expr.indexOf('.');
			let rawStepId = '__input';
			let path = expr;
			if (dotIdx !== -1) {
				rawStepId = expr.slice(0, dotIdx).trim();
				path = expr.slice(dotIdx + 1).trim();
			}
			const stepId = normalizeBuiltinStepId(rawStepId);
			const { exact, root } = findEntryInScope(scope, stepId, path);
			let missing = !root;
			if (missing && plan) {
				const res = resolveReference(
					{ type: 'reference', stepId, path },
					{ plan, scope, stepNames }
				);
				missing = !res.exists || !res.inScope;
			}
			segments.push({
				kind: 'ref',
				raw,
				stepId,
				path,
				display: formatMappingValueWords({ type: 'reference', stepId, path }, stepNames),
				entry: exact ?? root,
				missing,
				mayBeMissing: Boolean(root && !root.guaranteed)
			});
		} else if (match[2] !== undefined) {
			const token = match[2].trim();
			let stepId = '__input';
			let path = token;
			let matchedEntry: AvailableValueEntry | null;

			if (token.includes('›')) {
				const [src, ...rest] = token.split('›');
				const srcTrim = src.trim();
				path = rest.join('›').trim();
				if (srcTrim === 'Workflow input') stepId = '__input';
				else if (srcTrim === 'This item') stepId = '__loop';
				else if (srcTrim === 'Error') stepId = '__error';
				else if (stepNames) {
					const foundId = Object.entries(stepNames).find(([, n]) => n === srcTrim)?.[0];
					if (foundId) stepId = foundId;
				}
				const found = findEntryInScope(scope, stepId, path);
				matchedEntry = found.exact ?? found.root;
			} else {
				matchedEntry =
					scope.entries.find(
						(e) =>
							e.label.toLowerCase() === token.toLowerCase() ||
							e.path.toLowerCase() === token.toLowerCase()
					) ?? null;
				if (matchedEntry) {
					stepId = normalizeBuiltinStepId(matchedEntry.stepId);
					path = matchedEntry.path;
				}
			}

			const missing = !matchedEntry;
			segments.push({
				kind: 'ref',
				raw,
				stepId,
				path,
				display: matchedEntry
					? formatMappingValueWords({ type: 'reference', stepId, path }, stepNames)
					: token,
				entry: matchedEntry,
				missing,
				mayBeMissing: Boolean(matchedEntry && !matchedEntry.guaranteed)
			});
		}
		lastIndex = match.index + raw.length;
	}

	if (lastIndex < template.length) {
		segments.push({ kind: 'text', text: template.slice(lastIndex) });
	}
	return segments;
}

export function insertTemplateToken(
	template: string,
	cursorPos: number,
	ref: { stepId?: string; path: string }
): { template: string; nextCursorPos: number } {
	const pos = Math.max(0, Math.min(cursorPos, template.length));
	const stepId = normalizeBuiltinStepId(ref.stepId);
	const token = `{{${stepId}.${ref.path}}}`;
	const next = template.slice(0, pos) + token + template.slice(pos);
	return { template: next, nextCursorPos: pos + token.length };
}

export function buildStepNamesMap(plan: ExecutionPlan): Record<string, string> {
	const names: Record<string, string> = {};
	for (const st of Object.values(plan.steps ?? {})) {
		names[st.id] = st.name?.trim() || getStepKindMeta(st).label;
	}
	return names;
}
