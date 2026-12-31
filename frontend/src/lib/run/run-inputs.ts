// Run now's form (audit H1): what a workflow says it takes (its input schema) becomes one
// control per field, checked before anything is sent. Every type runtara accepts has a
// control: text (and its formats), numbers, yes/no, a choice, a file, a connection, an
// object with named fields, a list, and JSON for shapes with no fields declared.
import type { FieldCondition, SchemaField } from '#lib/api/types.js';
import { isBlobRef } from '#lib/domain/blob-ref.js';
import { humanise } from '#lib/domain/decisions.js';

export type InputKind =
	| 'text'
	| 'longtext'
	| 'email'
	| 'url'
	| 'tel'
	| 'password'
	| 'color'
	| 'date'
	| 'datetime'
	| 'number'
	| 'integer'
	| 'onoff'
	| 'choice'
	| 'file'
	| 'connection'
	| 'group'
	| 'list'
	| 'json';

/**
 * What each field holds while it is being filled in, by field name. Text, numbers, choices
 * (the option's index) and connections are strings; yes/no is a boolean, or null when not
 * set; a file is its uploaded reference; an object is its fields' drafts; a list, its items'.
 */
export type Drafts = Record<string, unknown>;

const STRING_FORMATS: Record<string, InputKind> = {
	textarea: 'longtext',
	markdown: 'longtext',
	email: 'email',
	url: 'url',
	tel: 'tel',
	password: 'password',
	color: 'color',
	date: 'date',
	datetime: 'datetime',
	'date-time': 'datetime'
};

function hasFields(f: SchemaField): boolean {
	return !!f.properties && Object.keys(f.properties).length > 0;
}

/** The control a field gets. */
export function inputKind(f: SchemaField): InputKind {
	if (Array.isArray(f.enum) && f.enum.length > 0) return 'choice';
	switch (f.type) {
		case 'file':
			return 'file';
		case 'connection':
			return 'connection';
		case 'boolean':
			return 'onoff';
		case 'integer':
			return 'integer';
		case 'number':
			return 'number';
		case 'object':
			return hasFields(f) ? 'group' : 'json';
		case 'array': {
			if (!f.items) return 'json';
			const item = inputKind(f.items);
			return item === 'list' || item === 'json' ? 'json' : 'list';
		}
		default:
			if (f.format === 'blob') return 'file';
			return STRING_FORMATS[f.format ?? ''] ?? 'text';
	}
}

// Short names read as letters, not words: `llm` is "LLM", not "Llm".
const ACRONYMS = new Set([
	'ai',
	'api',
	'csv',
	'id',
	'ip',
	'llm',
	'mcp',
	'pdf',
	'po',
	'sku',
	'sms',
	'url',
	'vat'
]);

/** What the author called it, else its name in words: `maxIterations` → "Max iterations". */
export function fieldLabel(key: string, f: SchemaField): string {
	const own = f.label?.trim();
	if (own) return own;
	return humanise(key)
		.split(' ')
		.map((w) => (ACRONYMS.has(w.toLowerCase()) ? w.toUpperCase() : w))
		.join(' ');
}

/** The field's fields in the order the author gave, else as declared. */
export function orderedFields(schema: Record<string, SchemaField>): [string, SchemaField][] {
	return Object.entries(schema)
		.map((e, i) => ({ e, i }))
		.sort(
			(a, b) =>
				(a.e[1].order ?? Number.MAX_SAFE_INTEGER) - (b.e[1].order ?? Number.MAX_SAFE_INTEGER) ||
				a.i - b.i
		)
		.map(({ e }) => e);
}

/** An example to show in an empty field, never sent. */
export function placeholderOf(f: SchemaField): string {
	if (f.placeholder) return f.placeholder;
	const ex = f.example;
	if (ex === undefined || ex === null) return '';
	if (typeof ex === 'string' || typeof ex === 'number') return String(ex);
	return JSON.stringify(ex);
}

// ---------------------------------------------------------------- drafts

function asRecord(v: unknown): Record<string, unknown> {
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
}

/** A field's draft holding `value` (its default, an item, or nothing yet). */
export function draftOf(f: SchemaField, value: unknown, required = Boolean(f.required)): unknown {
	const kind = inputKind(f);
	const has = value !== undefined && value !== null;
	switch (kind) {
		case 'onoff':
			return typeof value === 'boolean' ? value : required ? false : null;
		case 'choice': {
			const i = has ? (f.enum ?? []).findIndex((o) => sameValue(o, value)) : -1;
			return i >= 0 ? String(i) : '';
		}
		case 'file':
			return isBlobRef(value) ? value : null;
		case 'group': {
			const given = asRecord(value);
			const out: Drafts = {};
			for (const [k, sub] of Object.entries(f.properties ?? {}))
				out[k] = draftOf(sub, given[k] ?? sub.default);
			return out;
		}
		case 'list': {
			const items = f.items!;
			if (Array.isArray(value)) return value.map((v) => draftOf(items, v, true));
			// A list that must have something starts with one empty row to fill in.
			return required ? [draftOf(items, items.default, true)] : [];
		}
		case 'json':
			return has ? JSON.stringify(value, null, 2) : '';
		case 'date':
			return typeof value === 'string' ? value.slice(0, 10) : '';
		case 'datetime':
			return typeof value === 'string' ? toLocalDateTime(value) : '';
		default:
			if (typeof value === 'string') return value;
			if (typeof value === 'number' || typeof value === 'boolean') return String(value);
			return has ? JSON.stringify(value) : '';
	}
}

/** Every field's starting draft: its default when it has one. */
export function initialDrafts(schema: Record<string, SchemaField>): Drafts {
	const out: Drafts = {};
	for (const [k, f] of Object.entries(schema)) out[k] = draftOf(f, f.default);
	return out;
}

/** A blank item for a list: what "Add" appends. */
export function blankItem(list: SchemaField): unknown {
	return draftOf(list.items!, list.items!.default, true);
}

/** Nothing given: such a field is left out, and the workflow's default (if any) applies. */
export function isEmpty(f: SchemaField, draft: unknown): boolean {
	switch (inputKind(f)) {
		case 'onoff':
			return draft !== true && draft !== false;
		case 'file':
			return !isBlobRef(draft);
		case 'group': {
			const d = asRecord(draft);
			return Object.entries(f.properties ?? {}).every(([k, sub]) =>
				// A switch that is merely off says nothing on its own.
				inputKind(sub) === 'onoff' ? d[k] !== true : isEmpty(sub, d[k])
			);
		}
		case 'list':
			return !Array.isArray(draft) || draft.every((d) => isEmpty(f.items!, d));
		case 'password':
		case 'longtext':
			return typeof draft !== 'string' || draft === '';
		default:
			return typeof draft !== 'string' || draft.trim() === '';
	}
}

// ---------------------------------------------------------------- values

function toLocalDateTime(iso: string): string {
	const d = new Date(iso);
	if (Number.isNaN(d.getTime())) return iso.slice(0, 16);
	const p = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** The value a filled-in draft stands for, as the workflow receives it. */
export function valueOf(f: SchemaField, draft: unknown): unknown {
	switch (inputKind(f)) {
		case 'onoff':
			return draft === true;
		case 'choice':
			return (f.enum ?? [])[Number(draft)];
		case 'file':
			return draft;
		case 'number':
		case 'integer':
			return Number(String(draft).trim());
		case 'group':
			return payloadOf(f.properties ?? {}, asRecord(draft));
		case 'list':
			return (draft as unknown[])
				.filter((d) => !isEmpty(f.items!, d))
				.map((d) => valueOf(f.items!, d));
		case 'json':
			return JSON.parse(String(draft));
		case 'datetime': {
			// The browser's local time, sent with its offset so the workflow reads the same moment.
			const d = new Date(String(draft));
			return Number.isNaN(d.getTime()) ? String(draft) : d.toISOString();
		}
		case 'password':
		case 'longtext':
			return String(draft);
		default:
			return String(draft).trim();
	}
}

/** Equal as a workflow condition counts it: 5.0 equals 5. */
function sameValue(a: unknown, b: unknown): boolean {
	if (typeof a === 'number' && typeof b === 'number') return a === b;
	if (a === b) return true;
	if (a && b && typeof a === 'object' && typeof b === 'object')
		return JSON.stringify(a) === JSON.stringify(b);
	return false;
}

/** A sibling's value for a condition: null when it is not given. */
function siblingValue(schema: Record<string, SchemaField>, drafts: Drafts, key: string): unknown {
	const f = schema[key];
	if (!f || isEmpty(f, drafts[key])) return null;
	try {
		return valueOf(f, drafts[key]);
	} catch {
		return null;
	}
}

/** runtara's rule: both `equals` and `notEquals` must hold when set; with neither it holds. */
function holds(cond: FieldCondition, value: unknown): boolean {
	if (cond.equals !== undefined && !sameValue(value, cond.equals)) return false;
	if (cond.notEquals !== undefined && sameValue(value, cond.notEquals)) return false;
	return true;
}

/** Shown now: unless it is only for when a sibling says something else. */
export function isShown(
	f: SchemaField,
	schema: Record<string, SchemaField>,
	drafts: Drafts
): boolean {
	return !f.visibleWhen || holds(f.visibleWhen, siblingValue(schema, drafts, f.visibleWhen.field));
}

/** Needed now: always, or because of what a sibling says ("reason, when rejecting"). */
export function isNeeded(
	f: SchemaField,
	schema: Record<string, SchemaField>,
	drafts: Drafts
): boolean {
	return (
		Boolean(f.required) ||
		(!!f.requiredWhen && holds(f.requiredWhen, siblingValue(schema, drafts, f.requiredWhen.field)))
	);
}

// ---------------------------------------------------------------- checking

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

function emptyWords(kind: InputKind): string {
	switch (kind) {
		case 'file':
			return 'Choose a file.';
		case 'connection':
			return 'Pick a connection.';
		case 'choice':
			return 'Pick one.';
		case 'list':
			return 'Add at least one.';
		case 'onoff':
			return 'Choose yes or no.';
		default:
			return 'Fill this in.';
	}
}

function plural(n: number, one: string): string {
	return `${n} ${one}${n === 1 ? '' : 's'}`;
}

/** What is wrong with one filled-in field, keyed by its path ("orders.0.qty"). */
function checkFilled(
	f: SchemaField,
	draft: unknown,
	path: string,
	errors: Record<string, string>
): void {
	const kind = inputKind(f);
	const min = f.min ?? null;
	const max = f.max ?? null;
	switch (kind) {
		case 'number':
		case 'integer': {
			const n = Number(String(draft).trim());
			if (!Number.isFinite(n)) errors[path] = 'Enter a number.';
			else if (kind === 'integer' && !Number.isInteger(n)) errors[path] = 'Enter a whole number.';
			else if (min !== null && n < min) errors[path] = `Enter ${min} or more.`;
			else if (max !== null && n > max) errors[path] = `Enter ${max} or less.`;
			return;
		}
		case 'file':
		case 'onoff':
		case 'choice':
		case 'connection':
			return;
		case 'group':
			checkFields(f.properties ?? {}, asRecord(draft), path, errors);
			return;
		case 'list': {
			const items = (draft as unknown[]) ?? [];
			items.forEach((item, i) => {
				const at = `${path}.${i}`;
				if (isEmpty(f.items!, item)) errors[at] = 'Fill this in, or remove it.';
				else checkFilled(f.items!, item, at, errors);
			});
			const count = items.filter((d) => !isEmpty(f.items!, d)).length;
			if (min !== null && count < min) errors[path] = `Add at least ${plural(min, 'item')}.`;
			else if (max !== null && count > max) errors[path] = `Keep it to ${plural(max, 'item')}.`;
			return;
		}
		case 'json': {
			let v: unknown;
			try {
				v = JSON.parse(String(draft));
			} catch {
				errors[path] =
					f.type === 'array'
						? 'Write it as a JSON list, e.g. ["a", "b"].'
						: 'Write it as a JSON object, e.g. {"name": "value"}.';
				return;
			}
			if (f.type === 'array' && !Array.isArray(v)) errors[path] = 'Write a list: [ … ].';
			else if (f.type === 'object' && (v === null || typeof v !== 'object' || Array.isArray(v)))
				errors[path] = 'Write an object: { … }.';
			return;
		}
		default: {
			const s = valueOf(f, draft) as string;
			if (min !== null && s.length < min)
				errors[path] = `Use at least ${plural(min, 'character')}.`;
			else if (max !== null && s.length > max)
				errors[path] = `Use at most ${plural(max, 'character')}.`;
			else if (kind === 'email' && !EMAIL_RE.test(s)) errors[path] = 'Enter an email address.';
			else if (kind === 'url' && !/^[a-z][a-z0-9+.-]*:\/\/\S+$/i.test(s))
				errors[path] = 'Enter a full web address, starting with https://.';
			else if (f.pattern) {
				let re: RegExp | null;
				try {
					re = new RegExp(f.pattern);
				} catch {
					re = null; // A pattern the browser cannot read is left to the server.
				}
				if (re && !re.test(s)) errors[path] = 'This is not in the expected format.';
			}
		}
	}
}

function checkFields(
	schema: Record<string, SchemaField>,
	drafts: Drafts,
	prefix: string,
	errors: Record<string, string>
): void {
	for (const [key, f] of Object.entries(schema)) {
		if (!isShown(f, schema, drafts)) continue;
		const path = prefix ? `${prefix}.${key}` : key;
		const draft = drafts[key];
		if (isEmpty(f, draft)) {
			// Left empty and not needed: not sent, and the workflow's default (if any) applies.
			if (!isNeeded(f, schema, drafts)) continue;
			const kind = inputKind(f);
			const rows = kind === 'list' && Array.isArray(draft) ? draft : [];
			if (kind === 'group') {
				// A needed object points at its own needed fields; with none, at itself.
				checkFields(f.properties ?? {}, asRecord(draft), path, errors);
				if (!Object.keys(errors).some((e) => e.startsWith(`${path}.`)))
					errors[path] = emptyWords('group');
			} else if (rows.length && f.items) {
				// A needed list with a blank row: that row is what to fill in.
				const at = `${path}.0`;
				if (inputKind(f.items) === 'group') {
					checkFields(f.items.properties ?? {}, asRecord(rows[0]), at, errors);
					if (!Object.keys(errors).some((e) => e.startsWith(`${at}.`)))
						errors[at] = emptyWords('group');
				} else errors[at] = emptyWords(inputKind(f.items));
			} else errors[path] = emptyWords(kind);
			continue;
		}
		checkFilled(f, draft, path, errors);
	}
}

/** Everything that stops the run from starting, keyed by field path. Empty when it can start. */
export function checkInputs(
	schema: Record<string, SchemaField>,
	drafts: Drafts
): Record<string, string> {
	const errors: Record<string, string> = {};
	checkFields(schema, drafts, '', errors);
	return errors;
}

/** The inputs to send: what was filled in, as each field's type. Empty fields are left out. */
export function payloadOf(
	schema: Record<string, SchemaField>,
	drafts: Drafts
): Record<string, unknown> {
	const out: Record<string, unknown> = {};
	for (const [key, f] of Object.entries(schema)) {
		if (!isShown(f, schema, drafts)) continue;
		const draft = drafts[key];
		if (isEmpty(f, draft)) continue;
		out[key] = valueOf(f, draft);
	}
	return out;
}
