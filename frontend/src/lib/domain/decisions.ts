// Decisions from wait steps (13-api.md 1.9): how the step's responseSchema
// becomes answers, and how the deadline is worded. Shared by the console and
// the mock server, so both read the platform's fields the same way.
import type {
	Decision,
	DecisionAnswer,
	DecisionQuestion,
	FieldCondition,
	JsonObjectSchema,
	SchemaField
} from '#lib/api/types.js';
import { isBlobRef } from './blob-ref.js';

export type FormSchemaInput = Record<string, SchemaField> | JsonObjectSchema;

const KNOWN_FIELD_TYPES = new Set([
	'string',
	'integer',
	'number',
	'boolean',
	'array',
	'object',
	'file',
	'connection'
]);

function isPlainObject(v: unknown): v is Record<string, unknown> {
	return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function isFieldDefinition(v: unknown): v is SchemaField {
	return isPlainObject(v) && typeof v.type === 'string' && KNOWN_FIELD_TYPES.has(v.type);
}

function isJsonSchemaObjectWrapper(raw: Record<string, unknown>): boolean {
	if (!isPlainObject(raw.properties)) return false;
	if (raw.type === 'object') return true;
	if (Array.isArray(raw.required)) return true;
	// A flat field map could theoretically contain a field named "properties" whose own `type`
	// is a known SchemaField type (e.g. { properties: { type: 'string' } }).
	return !isFieldDefinition(raw.properties);
}

function normalizeSchemaField(
	rawField: Record<string, unknown>,
	requiredByParent: boolean
): SchemaField {
	const clone: Record<string, unknown> = { ...rawField };
	const rawReq = clone.required;
	const nestedRequiredList = Array.isArray(rawReq)
		? rawReq.filter((x): x is string => typeof x === 'string')
		: null;
	clone.required = (typeof rawReq === 'boolean' ? rawReq : false) || requiredByParent;

	if (isPlainObject(clone.properties)) {
		const subProps = clone.properties;
		const subRequiredSet = new Set(nestedRequiredList ?? []);
		const normalizedProps: Record<string, SchemaField> = {};
		for (const [k, v] of Object.entries(subProps)) {
			if (isPlainObject(v)) {
				normalizedProps[k] = normalizeSchemaField(v, subRequiredSet.has(k));
			}
		}
		clone.properties = normalizedProps;
	}

	if (isPlainObject(clone.items)) {
		clone.items = normalizeSchemaField(clone.items, false);
	}

	return clone as unknown as SchemaField;
}

/**
 * Unwrap JSON Schema `{ type: "object", properties: {...}, required: [...] }` (including nested
 * object `properties` / `required`) into a normalized `Record<string, SchemaField>` map.
 */
export function normalizeFormSchema(
	raw: FormSchemaInput | Record<string, unknown> | null | undefined
): Record<string, SchemaField> {
	if (!isPlainObject(raw)) return {};
	const wrapped = isJsonSchemaObjectWrapper(raw);
	const source = wrapped ? (raw.properties as Record<string, unknown>) : raw;
	const requiredSet = new Set(
		wrapped && Array.isArray(raw.required)
			? raw.required.filter((x): x is string => typeof x === 'string')
			: []
	);
	const out: Record<string, SchemaField> = {};
	for (const [key, entry] of Object.entries(source)) {
		if (!isPlainObject(entry)) continue;
		out[key] = normalizeSchemaField(entry, requiredSet.has(key));
	}
	return out;
}

export function isStructuredObjectField(f: SchemaField): boolean {
	return f.type === 'object' && isPlainObject(f.properties) && Object.keys(f.properties).length > 0;
}

export function isStructuredArrayField(f: SchemaField): boolean {
	if (f.type !== 'array' || !f.items) return false;
	if (f.items.type === 'array') return false;
	if (f.items.type === 'object' && !isStructuredObjectField(f.items)) return false;
	return true;
}

/** `approve` → "Approve", `send_replacement` → "Send replacement". */
export function humanise(value: unknown): string {
	if (typeof value === 'boolean') return value ? 'Yes' : 'No';
	const s = String(value)
		.replace(/[_-]+/g, ' ')
		.replace(/([a-z])([A-Z])/g, '$1 $2')
		.trim()
		.toLowerCase();
	return s.charAt(0).toUpperCase() + s.slice(1);
}

/**
 * One required enum field (or a boolean) is a choice, shown as one card per
 * value; anything else is a form generated from the schema.
 */
export function answerFromSchema(rawSchema: FormSchemaInput): DecisionAnswer {
	const schema = normalizeFormSchema(rawSchema);
	const keys = Object.keys(schema);
	if (keys.length === 1) {
		const field = keys[0];
		const f = schema[field];
		if (f.enum && f.enum.length) {
			return {
				kind: 'choice',
				field,
				options: f.enum.map((value) => {
					const named = f.enumOptions?.find((o) => o.value === value);
					return {
						value,
						label: named?.label ?? humanise(value),
						effect: named?.description ?? null
					};
				}),
				default: f.default ?? null
			};
		}
		if (f.type === 'boolean') {
			return {
				kind: 'choice',
				field,
				options: [true, false].map((value) => {
					const named = f.enumOptions?.find((o) => o.value === value);
					return {
						value,
						label: named?.label ?? humanise(value),
						effect: named?.description ?? null
					};
				}),
				default: f.default ?? null
			};
		}
	}
	return { kind: 'form', schema };
}

/** What happens if nobody answers (11), from the step's timeout and onTimeout. */
export function deadlineLine(
	d: Pick<Decision, 'deadline' | 'assignee'>,
	when: (iso: string) => string
): string[] {
	const lines: string[] = [];
	if (!d.deadline) lines.push('The run keeps waiting until someone answers.');
	else if (d.deadline.onTimeout === 'remind')
		lines.push(
			`If nobody answers by ${when(d.deadline.at)}, the run keeps waiting and your team lead is reminded.`
		);
	else if (d.deadline.onTimeout === 'fallback')
		lines.push(
			`If nobody answers by ${when(d.deadline.at)}, the run carries on with its fallback.`
		);
	else
		lines.push(`If nobody answers by ${when(d.deadline.at)}, this step fails and the run stops.`);
	if (!d.assignee) lines.push('Anyone can answer. The first answer counts.');
	else if (d.assignee.kind === 'team')
		lines.push('Anyone in the team can answer. The first answer counts.');
	return lines;
}

function calendarDateKey(
	d: Date,
	timeZone?: string
): { year: number; month: number; day: number; key: string } {
	const parts = new Intl.DateTimeFormat('en-CA', {
		timeZone,
		year: 'numeric',
		month: '2-digit',
		day: '2-digit'
	}).formatToParts(d);
	const get = (t: string) => Number(parts.find((p) => p.type === t)?.value ?? 0);
	const year = get('year');
	const month = get('month');
	const day = get('day');
	const pad2 = (n: number) => String(n).padStart(2, '0');
	return { year, month, day, key: `${year}-${pad2(month)}-${pad2(day)}` };
}

/** "tomorrow 09:00", "Friday 12:00", "today 16:30". */
export function whenWords(iso: string, timeZone?: string, now = Date.now()): string {
	const at = new Date(iso);
	const atDay = calendarDateKey(at, timeZone);
	const nowDay = calendarDateKey(new Date(now), timeZone);
	const next = new Date(Date.UTC(nowDay.year, nowDay.month - 1, nowDay.day + 1));
	const pad2 = (n: number) => String(n).padStart(2, '0');
	const tomorrowKey = `${next.getUTCFullYear()}-${pad2(next.getUTCMonth() + 1)}-${pad2(next.getUTCDate())}`;
	const time = new Intl.DateTimeFormat('en-GB', {
		hour: '2-digit',
		minute: '2-digit',
		timeZone
	}).format(at);
	if (atDay.key === nowDay.key) return `today ${time}`;
	if (atDay.key === tomorrowKey) return `tomorrow ${time}`;
	const diffMs = at.getTime() - now;
	if (diffMs < 0 || diffMs > 6 * 86_400_000) {
		const date = new Intl.DateTimeFormat('en-GB', {
			day: 'numeric',
			month: 'short',
			timeZone
		}).format(at);
		return `${date} ${time}`;
	}
	const weekday = new Intl.DateTimeFormat('en-GB', { weekday: 'long', timeZone }).format(at);
	return `${weekday} ${time}`;
}

/** The label of a submitted value, for "Split it. The run carried on…". */
export function answerLabel(answer: DecisionAnswer, value: unknown): string {
	if (answer.kind === 'choice')
		return answer.options.find((o) => o.value === value)?.label ?? humanise(value);
	return 'Answered';
}

export function blankValueForField(f: SchemaField): unknown {
	if (f.default !== undefined && f.default !== null) {
		if (isStructuredObjectField(f) && isPlainObject(f.default)) {
			const nested = initialFormValues(f.properties!);
			for (const [k, v] of Object.entries(f.default)) nested[k] = v;
			return nested;
		}
		if (
			(f.type === 'object' || f.type === 'array') &&
			!isStructuredObjectField(f) &&
			!isStructuredArrayField(f)
		) {
			return typeof f.default === 'string' ? f.default : JSON.stringify(f.default, null, 2);
		}
		return f.default;
	}
	if (f.type === 'boolean') return false;
	if (isStructuredObjectField(f)) return initialFormValues(f.properties!);
	if (isStructuredArrayField(f)) return [];
	if (f.type === 'string' || f.type === 'connection') return '';
	return undefined;
}

export function initialFormValues(rawSchema: FormSchemaInput): Record<string, unknown> {
	const schema = normalizeFormSchema(rawSchema);
	const out: Record<string, unknown> = {};
	for (const [key, f] of Object.entries(schema)) {
		if (f.default !== undefined && f.default !== null) {
			if (isStructuredObjectField(f) && isPlainObject(f.default)) {
				const nested = initialFormValues(f.properties!);
				for (const [sk, sv] of Object.entries(f.default)) nested[sk] = sv;
				out[key] = nested;
			} else if (
				(f.type === 'object' || f.type === 'array') &&
				!isStructuredObjectField(f) &&
				!isStructuredArrayField(f)
			) {
				out[key] = typeof f.default === 'string' ? f.default : JSON.stringify(f.default, null, 2);
			} else if (isStructuredArrayField(f) && Array.isArray(f.default)) {
				out[key] = [...(f.default as unknown[])];
			} else {
				out[key] = f.default;
			}
		} else if (f.type === 'boolean') {
			out[key] = false;
		} else if (f.type === 'connection') {
			out[key] = '';
		} else if (isStructuredObjectField(f)) {
			out[key] = initialFormValues(f.properties!);
		} else if (isStructuredArrayField(f)) {
			out[key] = [];
		}
	}
	return out;
}

/** Whether `cond` holds for the form's current values. */
function holds(cond: FieldCondition, values: Record<string, unknown>): boolean {
	const v = values[cond.field];
	if ('equals' in cond && cond.equals !== undefined) return v === cond.equals;
	if ('notEquals' in cond && cond.notEquals !== undefined) return v !== cond.notEquals;
	return v !== undefined && v !== null && v !== '';
}

/** Required now: always, or because of what another field says ("reason, when rejecting"). */
export function isRequired(f: SchemaField, values: Record<string, unknown>): boolean {
	return Boolean(f.required) || (!!f.requiredWhen && holds(f.requiredWhen, values));
}

/** Shown now: unless it is only for when another field says something else. */
export function isVisible(f: SchemaField, values: Record<string, unknown>): boolean {
	return !f.visibleWhen || holds(f.visibleWhen, values);
}

function isFieldEmpty(f: SchemaField, v: unknown): boolean {
	if (isStructuredObjectField(f)) {
		if (!isPlainObject(v)) return true;
		return Object.entries(f.properties!).every(([sk, sf]) =>
			sf.type === 'boolean' ? v[sk] !== true : isFieldEmpty(sf, v[sk])
		);
	}
	if (isStructuredArrayField(f)) {
		return !Array.isArray(v) || v.length === 0;
	}
	if (f.type === 'boolean') return v !== true && v !== false;
	return v === undefined || v === null || (typeof v === 'string' && v.trim() === '');
}

function validateScalarOrJsonValue(
	f: SchemaField,
	v: unknown,
	label: string,
	path: string,
	errors: Record<string, string>,
	required: boolean
): void {
	const empty = isFieldEmpty(f, v);
	if (empty) {
		if (required) errors[path] = `${label} is required.`;
		return;
	}
	if (f.type === 'file') {
		if (!isBlobRef(v)) {
			errors[path] = `${label} must be an uploaded file.`;
		}
	} else if (f.type === 'connection') {
		if (typeof v !== 'string' || !v.trim()) {
			errors[path] = `${label} is required.`;
		}
	} else if (f.type === 'number' || f.type === 'integer') {
		if (typeof v !== 'number' || Number.isNaN(v)) {
			errors[path] = `${label} must be a number.`;
		} else if (f.type === 'integer' && !Number.isInteger(v)) {
			errors[path] = `${label} must be a whole number.`;
		}
	} else if (isStructuredObjectField(f)) {
		const obj = isPlainObject(v) ? v : {};
		validateFieldsMap(f.properties!, obj, `${path}.`, errors);
		if (
			required &&
			isFieldEmpty(f, obj) &&
			!Object.keys(errors).some((k) => k.startsWith(`${path}.`))
		) {
			errors[path] = `${label} is required.`;
		}
	} else if (f.type === 'object') {
		if (typeof v === 'string') {
			try {
				const parsed: unknown = JSON.parse(v);
				if (!isPlainObject(parsed)) {
					errors[path] = `${label} must be a valid JSON object.`;
				}
			} catch {
				errors[path] = `${label} must be a valid JSON object.`;
			}
		} else if (!isPlainObject(v)) {
			errors[path] = `${label} must be a valid JSON object.`;
		}
	} else if (isStructuredArrayField(f)) {
		if (!Array.isArray(v)) {
			errors[path] = `${label} must be a list.`;
			return;
		}
		if (f.min != null && v.length < f.min) {
			errors[path] = `${label} requires at least ${f.min} item${f.min === 1 ? '' : 's'}.`;
		} else if (f.max != null && v.length > f.max) {
			errors[path] = `${label} allows at most ${f.max} item${f.max === 1 ? '' : 's'}.`;
		}
		v.forEach((item, idx) => {
			validateScalarOrJsonValue(
				f.items!,
				item,
				`${label} ${idx + 1}`,
				`${path}.${idx}`,
				errors,
				true
			);
		});
	} else if (f.type === 'array') {
		if (typeof v === 'string') {
			try {
				const parsed: unknown = JSON.parse(v);
				if (!Array.isArray(parsed)) {
					errors[path] = `${label} must be a valid JSON array.`;
				}
			} catch {
				errors[path] = `${label} must be a valid JSON array.`;
			}
		} else if (!Array.isArray(v)) {
			errors[path] = `${label} must be a valid JSON array.`;
		}
	}
}

function validateFieldsMap(
	schema: Record<string, SchemaField>,
	values: Record<string, unknown>,
	prefix: string,
	errors: Record<string, string>
): void {
	for (const [key, f] of Object.entries(schema)) {
		if (!isVisible(f, values)) continue;
		const path = `${prefix}${key}`;
		const label = f.label ?? humanise(key);
		const v = values[key];
		const required = isRequired(f, values);
		if (isStructuredObjectField(f)) {
			const obj = isPlainObject(v) ? v : {};
			const emptyObj = isFieldEmpty(f, obj);
			if (!required && emptyObj) continue;
			validateScalarOrJsonValue(f, obj, label, path, errors, required);
			continue;
		}
		validateScalarOrJsonValue(f, v, label, path, errors, required);
	}
}

export function validateFormValues(
	rawSchema: FormSchemaInput,
	values: Record<string, unknown>
): Record<string, string> {
	const schema = normalizeFormSchema(rawSchema);
	const errors: Record<string, string> = {};
	validateFieldsMap(schema, values, '', errors);
	return errors;
}

function serializeFieldValue(f: SchemaField, v: unknown): unknown {
	if (isStructuredObjectField(f)) {
		return buildNormalizedPayload(f.properties!, isPlainObject(v) ? v : {});
	}
	if (f.type === 'object' && typeof v === 'string') {
		return JSON.parse(v.trim());
	}
	if (isStructuredArrayField(f) && Array.isArray(v)) {
		return v.map((item) => serializeFieldValue(f.items!, item));
	}
	if (f.type === 'array' && typeof v === 'string') {
		return JSON.parse(v.trim());
	}
	return typeof v === 'string' ? v.trim() : v;
}

function buildNormalizedPayload(
	schema: Record<string, SchemaField>,
	values: Record<string, unknown>
): Record<string, unknown> {
	const out: Record<string, unknown> = {};
	for (const [key, f] of Object.entries(schema)) {
		if (!isVisible(f, values)) continue;
		const v = values[key];
		const empty = isFieldEmpty(f, v);
		if (empty && !isRequired(f, values)) continue;
		if (!empty) {
			out[key] = serializeFieldValue(f, v);
		} else if (isStructuredObjectField(f)) {
			out[key] = {};
		} else if (isStructuredArrayField(f)) {
			out[key] = [];
		}
	}
	return out;
}

export function buildFormPayload(
	rawSchema: FormSchemaInput,
	values: Record<string, unknown>
): Record<string, unknown> | null {
	const schema = normalizeFormSchema(rawSchema);
	if (Object.keys(validateFormValues(schema, values)).length > 0) return null;
	return buildNormalizedPayload(schema, values);
}

export function encodeQuestionKey(key: string): string {
	return key.split('/').map(encodeURIComponent).join('/');
}

export function questionHref(key: string, who: 'me' | 'team' | 'all'): string {
	const q = who === 'team' ? '?team=1' : who === 'all' ? '?everyone=1' : '';
	return `/waiting/questions/${encodeQuestionKey(key)}${q}`;
}

export function actionKeyFromQuestionKey(questionKey: string): string {
	const i = questionKey.indexOf('/');
	return i === -1 ? questionKey : questionKey.slice(i + 1);
}

export function editQuestionHref(workflowId: string, questionKey: string): string {
	return `/workflows/${encodeURIComponent(workflowId)}/edit?step=${encodeURIComponent(actionKeyFromQuestionKey(questionKey))}`;
}

export function maskQuestionTemplate(question: string): string {
	return question.replace(/\[[^\]]+\]/g, '…');
}

/** Short compact age for By question rows: "just now", "4m", "3h", "2d". */
export function shortAge(iso: string, now = Date.now()): string {
	const s = Math.max(0, Math.floor((now - new Date(iso).getTime()) / 1000));
	if (s < 60) return 'just now';
	const m = Math.floor(s / 60);
	if (m < 60) return `${m}m`;
	const h = Math.floor(m / 60);
	if (h < 24) return `${h}h`;
	const d = Math.floor(h / 24);
	return `${d}d`;
}

export interface FactFilterChip {
	id: string;
	label: string;
	param: string;
	value: string;
}

export function buildFactFilterChips(
	facts: DecisionQuestion['facts'],
	decisions: Decision[]
): FactFilterChip[] {
	if (decisions.length < 2) return [];
	const chips: FactFilterChip[] = [];
	const seen = new Set<string>();
	const pushChip = (chip: FactFilterChip) => {
		if (seen.has(chip.id) || chips.length >= 6) return;
		seen.add(chip.id);
		chips.push(chip);
	};

	for (const fact of facts) {
		if (fact.type === 'number' || fact.type === 'money') {
			const nums: number[] = [];
			let currency = '';
			for (const d of decisions) {
				const v = d.factValues[fact.key];
				if (typeof v === 'number' && !Number.isNaN(v)) nums.push(v);
				if (!currency && fact.type === 'money') {
					const display = d.facts.find((f) => f.label === fact.label)?.value;
					const match = display?.match(/^([€$£¥])/);
					if (match) currency = match[1];
				}
			}
			const uniq = [...new Set(nums)].sort((a, b) => a - b);
			if (uniq.length >= 2) {
				const mid = uniq[Math.floor((uniq.length - 1) / 2)];
				const max = uniq[uniq.length - 1];
				const rounded = mid < 20 ? Math.ceil(mid) : Math.ceil(mid / 10) * 10;
				const threshold = rounded < max ? rounded : mid;
				pushChip({
					id: `f.${fact.key}.max=${threshold}`,
					label: `${fact.label} up to ${currency}${threshold}`,
					param: `f.${fact.key}.max`,
					value: String(threshold)
				});
			}
		} else {
			const counts = new Map<string, number>();
			for (const d of decisions) {
				const v = d.factValues[fact.key];
				if (v === null || v === undefined) continue;
				const str = String(v).trim();
				if (!str) continue;
				counts.set(str, (counts.get(str) ?? 0) + 1);
			}
			if (counts.size === decisions.length) continue;
			const top = [...counts.entries()]
				.filter(([, count]) => count >= 2 && count < decisions.length)
				.sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
				.slice(0, 2);
			for (const [val] of top) {
				pushChip({
					id: `f.${fact.key}=${val}`,
					label: `${fact.label}: ${val}`,
					param: `f.${fact.key}`,
					value: val
				});
			}
		}
	}

	return chips;
}

export const WAITING_OPTIMISTIC_EVENT = 'runtara:waiting-optimistic';
export const WAITING_OPTIMISTIC_SETTLED_EVENT = 'runtara:waiting-optimistic-settled';

export function emitWaitingOptimistic(meDelta: number, teamDelta = 0) {
	if (typeof window === 'undefined') return;
	window.dispatchEvent(
		new CustomEvent(WAITING_OPTIMISTIC_EVENT, { detail: { meDelta, teamDelta } })
	);
}

export function emitWaitingOptimisticSettled() {
	if (typeof window === 'undefined') return;
	window.dispatchEvent(new CustomEvent(WAITING_OPTIMISTIC_SETTLED_EVENT));
}
