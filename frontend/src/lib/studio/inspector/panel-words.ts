import type { ConnectionTypeRef } from '#lib/api/types.js';
// The panel's own words and small mechanics (spec 15, "Selecting and the panel"): durations in
// human units, fixed text shown without code quotes, the step's outputs with a run's values,
// where the step goes next, and edits that apply as the person makes them.
import { capabilityInfo } from '../catalog';
import { branchWords, sentenceCase, stepName } from '../words';
import type { FlowGraphView, FlowNode, UiEdit, WasmOutputField } from '../types';

// ---------------------------------------------------------------------------
// Durations
// ---------------------------------------------------------------------------

export type DurationUnit = 'milliseconds' | 'seconds' | 'minutes' | 'hours';

export const DURATION_UNIT_MS: Record<DurationUnit, number> = {
	milliseconds: 1,
	seconds: 1000,
	minutes: 60_000,
	hours: 3_600_000
};

/** A plain number of milliseconds, or null when the draft is empty or an expression. */
export function parseMs(raw: string | number | null | undefined): number | null {
	if (raw === null || raw === undefined) return null;
	if (typeof raw === 'number') return Number.isFinite(raw) ? raw : null;
	const t = raw.trim();
	if (!/^\d+(\.\d+)?$/.test(t)) return null;
	return Number(t);
}

/** True when a stored duration is code (a value or a formula), not a plain number. */
export function isDurationExpression(raw: string | number | null | undefined): boolean {
	if (raw === null || raw === undefined) return false;
	if (typeof raw === 'number') return false;
	return raw.trim() !== '' && parseMs(raw) === null;
}

/** 60000 → { amount: '1', unit: 'minutes' }; the largest unit that keeps a short number. */
export function durationParts(ms: number | null): { amount: string; unit: DurationUnit } {
	if (ms === null || !Number.isFinite(ms)) return { amount: '', unit: 'seconds' };
	if (ms > 0 && ms < 1000) return { amount: String(ms), unit: 'milliseconds' };
	if (ms > 0 && ms % DURATION_UNIT_MS.hours === 0) {
		return { amount: String(ms / DURATION_UNIT_MS.hours), unit: 'hours' };
	}
	if (ms > 0 && ms % DURATION_UNIT_MS.minutes === 0) {
		return { amount: String(ms / DURATION_UNIT_MS.minutes), unit: 'minutes' };
	}
	return { amount: String(Math.round((ms / 1000) * 1000) / 1000), unit: 'seconds' };
}

/** { '1.5', 'minutes' } → 90000; empty or not a number → null. */
export function durationToMs(amount: string, unit: DurationUnit): number | null {
	const t = amount.trim().replace(',', '.');
	if (t === '') return null;
	const n = Number(t);
	if (!Number.isFinite(n) || n < 0) return null;
	return Math.round(n * DURATION_UNIT_MS[unit]);
}

const LIFETIME_UNITS: Record<string, [string, string]> = {
	s: ['second', 'seconds'],
	m: ['minute', 'minutes'],
	h: ['hour', 'hours'],
	d: ['day', 'days'],
	w: ['week', 'weeks'],
	y: ['year', 'years']
};

/**
 * A workflow's `:max-lifetime` in words: "30d" → "30 days". As the DSL reads it, a whole number
 * and one unit; anything else is shown as written.
 */
export function lifetimeWords(raw: string | null | undefined): string | null {
	const t = raw?.trim();
	if (!t) return null;
	const m = /^(\d+)([smhdwy])$/.exec(t);
	if (!m) return t;
	const n = Number(m[1]);
	const [one, many] = LIFETIME_UNITS[m[2]];
	return `${n} ${n === 1 ? one : many}`;
}

// ---------------------------------------------------------------------------
// Fixed text (string literals) shown without code quotes
// ---------------------------------------------------------------------------

/** `"Assist"` → `Assist`; anything that is not one string literal → null. */
export function literalText(expr: string | undefined | null): string | null {
	const t = (expr ?? '').trim();
	if (t === '') return '';
	const m = /^"((?:[^"\\]|\\.)*)"$/s.exec(t);
	if (!m) return null;
	return m[1].replace(/\\(.)/gs, (_, ch: string) => {
		switch (ch) {
			case 'n':
				return '\n';
			case 't':
				return '\t';
			case 'r':
				return '\r';
			default:
				return ch;
		}
	});
}

/** Text → a string literal for the source. */
export function textLiteral(text: string): string {
	return `"${text
		.replace(/\\/g, '\\\\')
		.replace(/"/g, '\\"')
		.replace(/\n/g, '\\n')
		.replace(/\t/g, '\\t')
		.replace(/\r/g, '\\r')}"`;
}

// ---------------------------------------------------------------------------
// Values from a run
// ---------------------------------------------------------------------------

/** A value as the panel shows it: text without quotes, yes/no, short JSON for the rest. */
export function valueWords(value: unknown, max = 80): string {
	let out: string;
	if (value === null) out = 'empty';
	else if (typeof value === 'string') out = value;
	else if (typeof value === 'boolean') out = value ? 'yes' : 'no';
	else if (typeof value === 'number') out = String(value);
	else if (Array.isArray(value)) {
		out = value.length === 0 ? 'an empty list' : `${value.length} items · ${safeJson(value)}`;
	} else out = safeJson(value);
	return out.length > max ? `${out.slice(0, max - 1)}…` : out;
}

function safeJson(value: unknown): string {
	try {
		return JSON.stringify(value) ?? '';
	} catch {
		return '';
	}
}

/** Reads a path out of a recorded value. Undefined when the run did not record it. */
export function readPath(value: unknown, path: readonly string[]): unknown {
	let cur: unknown = value;
	for (const seg of path) {
		if (cur === null || cur === undefined || typeof cur !== 'object') return undefined;
		cur = (cur as Record<string, unknown>)[seg];
	}
	return cur;
}

function schemaKeys(schema: Record<string, unknown> | undefined): string[] {
	return Object.keys(schema ?? {});
}

/** The names later steps can use from this step; an empty path is the whole result. */
export interface StepOutput {
	name: string;
	path: string[];
	typeLabel?: string;
	nullable?: boolean;
	description?: string;
}

function outputsFromCapabilityFields(fields: readonly WasmOutputField[]): StepOutput[] {
	const out: StepOutput[] = [];
	for (const f of fields) {
		if (!f.name) continue;
		out.push({
			name: f.name,
			path: [f.name],
			typeLabel: dataTypeWords(f.type),
			nullable: Boolean(f.nullable),
			description: f.description || undefined
		});
		if (f.fields && f.fields.length > 0 && f.fields.length <= 6) {
			for (const nested of f.fields) {
				if (!nested.name) continue;
				out.push({
					name: `${f.name}.${nested.name}`,
					path: [f.name, nested.name],
					typeLabel: dataTypeWords(nested.type),
					nullable: Boolean(f.nullable || nested.nullable),
					description: nested.description || undefined
				});
			}
		}
	}
	return out;
}

export function stepOutputs(node: FlowNode, flowGraph: FlowGraphView | null): StepOutput[] {
	const d = node.detail;
	if (d.kind === 'finish' || d.kind === 'merge') return [];
	if (d.kind === 'start') {
		return schemaKeys(flowGraph?.config.inputs).map((k) => {
			const raw = flowGraph?.config.inputs?.[k];
			const rawType =
				raw && typeof raw === 'object' && 'type' in raw
					? (raw as { type?: unknown }).type
					: undefined;
			const typeStr = typeof rawType === 'string' && rawType ? rawType : undefined;
			return { name: k, path: [k], typeLabel: typeStr ? dataTypeWords(typeStr) : undefined };
		});
	}
	if (d.kind === 'waitForSignal' && schemaKeys(d.responseSchema).length > 0) {
		return schemaKeys(d.responseSchema).map((k) => ({ name: k, path: [k] }));
	}
	if (d.kind === 'binding' && (d.boundNames?.length ?? 0) > 1) {
		return (d.boundNames ?? []).map((k) => ({ name: k, path: [k] }));
	}
	if (d.kind === 'agent') {
		const cap = capabilityInfo(d.agentId, d.capabilityId);
		const fields = (cap?.output as { fields?: WasmOutputField[] } | undefined)?.fields;
		if (fields && fields.length > 0) {
			return outputsFromCapabilityFields(fields);
		}
	}
	// What later steps actually read from it, by field.
	const fields: string[] = [];
	for (const edge of flowGraph?.dataFlowEdges ?? []) {
		if (edge.fromNodeId !== node.id) continue;
		for (const p of edge.paths ?? []) {
			const first = p[0];
			if (first && !fields.includes(first)) fields.push(first);
		}
	}
	if (fields.length > 0) return fields.map((k) => ({ name: k, path: [k] }));
	return [{ name: 'result', path: [] }];
}

// ---------------------------------------------------------------------------
// Next
// ---------------------------------------------------------------------------

export interface NextTarget {
	id: string;
	label: string;
	way: string | null;
}

/** Where the step goes: each outgoing path, named in words, joins followed to the next step. */
export function nextTargets(node: FlowNode, flowGraph: FlowGraphView): NextTarget[] {
	const byId = new Map(flowGraph.nodes.map((n) => [n.id, n]));
	const out: NextTarget[] = [];
	const follow = (id: string, depth = 0): FlowNode | undefined => {
		const n = byId.get(id);
		if (!n || n.kind !== 'Merge' || depth > 8) return n;
		const onward = flowGraph.edges.find((e) => e.from === n.id && e.kind !== 'onWait');
		return onward ? follow(onward.to, depth + 1) : n;
	};
	for (const edge of flowGraph.edges) {
		if (edge.from !== node.id) continue;
		const target = follow(edge.to);
		if (!target) continue;
		let way: string | null = null;
		if (edge.kind === 'branch') way = branchWords(edge.label) || null;
		else if (edge.kind === 'onError') way = 'If it fails';
		else if (edge.kind === 'onWait') way = 'Before waiting';
		const label =
			target.kind === 'Merge' ? 'Join' : target.kind === 'Finish' ? 'Done' : stepName(target);
		if (out.some((t) => t.id === target.id && t.way === way)) continue;
		out.push({ id: target.id, label, way });
	}
	return out;
}

// ---------------------------------------------------------------------------
// Words for choices
// ---------------------------------------------------------------------------

export const LOG_LEVEL_WORDS: Record<string, string> = {
	debug: 'Detail',
	info: 'Information',
	warning: 'Warning',
	error: 'Error'
};

export const SEVERITY_WORDS: Record<string, string> = {
	info: 'Information',
	warning: 'Warning',
	error: 'Error',
	critical: 'Critical'
};

export const DATA_TYPE_WORDS: Record<string, string> = {
	string: 'Text',
	number: 'Number',
	integer: 'Whole number',
	boolean: 'Yes / no',
	array: 'List',
	object: 'Group of values'
};

export function dataTypeWords(type: string | undefined): string {
	return DATA_TYPE_WORDS[type ?? ''] ?? (type || 'Any');
}

/**
 * An action as the picker names it (SYN-975): its catalog display name, else its name or id in
 * words, never `http_request` as it is spelled in code.
 */
export function actionWords(cap: {
	id: string;
	name?: string | null;
	displayName?: string | null;
}): string {
	return cap.displayName?.trim() || sentenceCase(cap.name?.trim() || cap.id) || cap.id;
}

/** A field as the form labels it: its display name, else its name in words. */
export function fieldWords(field: { name: string; displayName?: string | null }): string {
	return field.displayName?.trim() || sentenceCase(field.name) || field.name;
}

/**
 * The kinds of connection an action takes, by their own names (runtara's `connectionTypes`):
 * "Takes a connection of type Anthropic or Mistral." Null when it names none.
 */
export function connectionTypesWords(
	types: readonly ConnectionTypeRef[] | undefined
): string | null {
	const names = (types ?? []).map((t) => t.displayName.trim()).filter(Boolean);
	if (names.length === 0) return null;
	const list =
		names.length === 1 ? names[0] : `${names.slice(0, -1).join(', ')} or ${names.at(-1)}`;
	return `Takes a connection of type ${list}.`;
}

/** "3 tries · 5 seconds apart · up to 1 minute" — the If it fails summary. */
export function triesWords(opts: {
	maxRetries?: number | null;
	retryDelayMs?: number | null;
	timeoutMs?: number | null;
	durationWords: (ms: number) => string;
}): string {
	const parts: string[] = [];
	if (opts.maxRetries !== null && opts.maxRetries !== undefined) {
		parts.push(
			opts.maxRetries === 0
				? 'no retries'
				: `${opts.maxRetries} ${opts.maxRetries === 1 ? 'retry' : 'retries'}`
		);
		if (opts.retryDelayMs) parts.push(`${opts.durationWords(opts.retryDelayMs)} apart`);
	}
	if (opts.timeoutMs) parts.push(`up to ${opts.durationWords(opts.timeoutMs)}`);
	return parts.length > 0 ? parts.join(' · ') : 'stops the run';
}

// ---------------------------------------------------------------------------
// Edits that apply as they are made
// ---------------------------------------------------------------------------

/** True when an edit carries anything beyond its op and target. */
export function editHasChanges(edit: UiEdit | null): edit is UiEdit {
	if (!edit) return false;
	return Object.keys(edit).some((k) => k !== 'op' && k !== 'nodeId');
}

export interface AutoApply {
	/** Apply after the person pauses typing. */
	schedule(): void;
	/** Apply now (blur, change of a toggle or a choice). */
	flush(): Promise<void>;
	/** Drop a pending apply (another step was selected). */
	cancel(): void;
	/** Commit a scheduled apply immediately if one is pending (e.g. on unmount). */
	flushIfPending(): void;
}

/**
 * Runs `apply` debounced while typing and at once on blur/change, one at a time: a request
 * while one is running runs once more after it.
 */
export function createAutoApply(apply: () => Promise<void> | void, delayMs = 600): AutoApply {
	let timer: ReturnType<typeof setTimeout> | null = null;
	let running: Promise<void> | null = null;
	let again = false;

	const clear = () => {
		if (timer !== null) {
			clearTimeout(timer);
			timer = null;
		}
	};

	const flush = (): Promise<void> => {
		clear();
		if (running) {
			again = true;
			return running;
		}
		running = (async () => {
			try {
				await apply();
				while (again) {
					again = false;
					await apply();
				}
			} finally {
				running = null;
			}
		})();
		return running;
	};

	return {
		schedule() {
			clear();
			timer = setTimeout(() => {
				timer = null;
				void flush();
			}, delayMs);
		},
		flush,
		cancel() {
			clear();
			again = false;
		},
		flushIfPending() {
			if (timer !== null) void flush();
		}
	};
}

// ---------------------------------------------------------------------------
// Field styles shared by the panel's forms (13px supporting text, 12px labels)
// ---------------------------------------------------------------------------

export const FIELD_CLASS =
	'h-8 w-full rounded-control border border-line bg-white px-2.5 text-support text-ink disabled:bg-tint disabled:text-muted';
export const CODE_FIELD_CLASS = `${FIELD_CLASS} mono`;
export const AREA_CLASS =
	'w-full rounded-control border border-line bg-white p-2 text-support text-ink disabled:bg-tint disabled:text-muted';
export const CODE_AREA_CLASS = `${AREA_CLASS} mono`;
export const LABEL_CLASS = 'mb-1 block text-meta text-secondary';
export const HINT_CLASS = 'mt-1 text-meta text-muted';
export const ADD_CLASS = 'text-meta font-medium text-link hover:text-link-hover';

/** Records compared by content, keys in any order. */
export function sameRecord(
	a: Record<string, string> | undefined,
	b: Record<string, string> | undefined
): boolean {
	const ka = Object.keys(a ?? {}).sort();
	const kb = Object.keys(b ?? {}).sort();
	if (ka.length !== kb.length) return false;
	return ka.every((k, i) => k === kb[i] && (a ?? {})[k] === (b ?? {})[k]);
}

export function sameList(a: readonly string[], b: readonly string[]): boolean {
	return a.length === b.length && a.every((v, i) => v === b[i]);
}

/** Durable: inherit / on / off, in words. */
export const DURABLE_CHOICES: Array<{ value: 'inherit' | 'true' | 'false'; label: string }> = [
	{ value: 'inherit', label: 'Same as the workflow' },
	{ value: 'true', label: 'Yes' },
	{ value: 'false', label: 'No' }
];
