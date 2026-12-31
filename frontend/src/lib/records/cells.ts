// How a record's value shows in a cell (16, "Cells"): numbers right-aligned with two
// decimals, dates as "1 Dec", yes / no, chips, counts; a faint "—" for no value and a pale
// yellow ground for a value of another type.
import type { Column } from './schema';
import { sentenceCase } from './schema';

export type Cell =
	| { kind: 'none'; tip: string }
	| { kind: 'text'; text: string; tip?: string; numeric?: boolean }
	| { kind: 'other'; text: string; tip: string; numeric?: boolean }
	| { kind: 'chips'; shown: string[]; more: number; tip: string }
	| { kind: 'count'; text: string; items: unknown[] }
	| { kind: 'fields'; text: string; value: Record<string, unknown> };

const two = new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const whole = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 });

/** 1500 → "1,500.00"; a whole-number field → "1,500". */
export function numberText(n: number, integer = false): string {
	return integer && Number.isInteger(n) ? whole.format(n) : two.format(n);
}

/** "1 Dec" this year, "1 Dec 2025" otherwise. */
export function shortDate(iso: string, timeZone?: string, now = new Date()): string {
	// A date without a time is that day wherever the reader is.
	if (DAY.test(iso)) {
		iso = `${iso}T12:00:00Z`;
		timeZone = 'UTC';
	}
	const d = new Date(iso);
	const sameYear =
		new Intl.DateTimeFormat('en-GB', { year: 'numeric', timeZone }).format(d) ===
		new Intl.DateTimeFormat('en-GB', { year: 'numeric', timeZone }).format(now);
	return new Intl.DateTimeFormat('en-GB', {
		day: 'numeric',
		month: 'short',
		...(sameYear ? {} : { year: 'numeric' }),
		timeZone
	}).format(d);
}

const DAY = /^\d{4}-\d{2}-\d{2}$/;

/** "1 Dec 2026, 10:58:04"; a date without a time, "1 Dec 2026". */
export function fullTime(iso: string, timeZone?: string): string {
	if (DAY.test(iso))
		return new Intl.DateTimeFormat('en-GB', {
			day: 'numeric',
			month: 'short',
			year: 'numeric',
			timeZone: 'UTC'
		}).format(new Date(`${iso}T00:00:00Z`));
	return new Intl.DateTimeFormat('en-GB', {
		day: 'numeric',
		month: 'short',
		year: 'numeric',
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		timeZone
	}).format(new Date(iso));
}

/** A value as text, for values read from a record (strings, numbers, yes / no); else "". */
export function str(v: unknown): string {
	return typeof v === 'string'
		? v
		: typeof v === 'number' || typeof v === 'boolean'
			? String(v)
			: '';
}

export function isEmptyValue(v: unknown): boolean {
	return (
		v === undefined ||
		v === null ||
		v === '' ||
		(Array.isArray(v) && v.length === 0) ||
		(typeof v === 'object' && !Array.isArray(v) && Object.keys(v).length === 0)
	);
}

function asText(v: unknown): string {
	if (typeof v === 'string') return v;
	if (typeof v === 'number' || typeof v === 'boolean') return String(v);
	return JSON.stringify(v);
}

const TYPE_WORDS: Record<string, string> = {
	string: 'text',
	number: 'a number',
	boolean: 'yes / no',
	object: 'a set of fields',
	array: 'a list'
};

function otherType(v: unknown, col: Column): Cell {
	const t = Array.isArray(v) ? 'array' : typeof v;
	const numeric = col.kind === 'number';
	return {
		kind: 'other',
		text: asText(v),
		numeric: false,
		tip: numeric
			? `An older version saved this as ${TYPE_WORDS[t] ?? 'something else'}, so sums and number filters skip it.`
			: `An older version saved this as ${TYPE_WORDS[t] ?? 'something else'}, so filters on ${col.label} skip it.`
	};
}

/** The cell for one column of one record. */
export function cellOf(v: unknown, col: Column, timeZone?: string): Cell {
	if (isEmptyValue(v)) return { kind: 'none', tip: `${col.label} has no value yet.` };
	switch (col.kind) {
		case 'number':
			if (typeof v !== 'number') return otherType(v, col);
			return { kind: 'text', text: numberText(v, col.integer), numeric: true };
		case 'boolean':
			if (typeof v !== 'boolean') return otherType(v, col);
			return { kind: 'text', text: v ? 'Yes' : 'No' };
		case 'date': {
			if (typeof v !== 'string' || Number.isNaN(Date.parse(v))) return otherType(v, col);
			return { kind: 'text', text: shortDate(v, timeZone), tip: fullTime(v, timeZone) };
		}
		case 'choice':
			if (typeof v !== 'string') return otherType(v, col);
			return { kind: 'text', text: col.options.find((o) => o.value === v)?.label ?? v };
		case 'text':
			if (typeof v !== 'string') return otherType(v, col);
			return { kind: 'text', text: v };
		case 'textList': {
			if (!Array.isArray(v)) return otherType(v, col);
			const all = v.map(asText);
			return { kind: 'chips', shown: all.slice(0, 2), more: all.length - 2, tip: all.join(', ') };
		}
		case 'objectList':
			if (!Array.isArray(v)) return otherType(v, col);
			return { kind: 'count', text: `${v.length} ${v.length === 1 ? 'item' : 'items'}`, items: v };
		case 'object': {
			if (typeof v !== 'object' || Array.isArray(v)) return otherType(v, col);
			const n = Object.keys(v as object).length;
			return {
				kind: 'fields',
				text: `${n} ${n === 1 ? 'field' : 'fields'}`,
				value: v as Record<string, unknown>
			};
		}
	}
}

/** A value written out in words, for the record page and popovers. */
export function plainValue(v: unknown): string {
	if (isEmptyValue(v)) return 'Not set';
	if (typeof v === 'boolean') return v ? 'Yes' : 'No';
	if (typeof v === 'number') return Number.isInteger(v) ? whole.format(v) : two.format(v);
	if (typeof v === 'string') return v;
	if (Array.isArray(v)) return v.map(plainValue).join(', ');
	return Object.entries(v as Record<string, unknown>)
		.map(([k, x]) => `${sentenceCase(k)}: ${plainValue(x)}`)
		.join(' · ');
}
