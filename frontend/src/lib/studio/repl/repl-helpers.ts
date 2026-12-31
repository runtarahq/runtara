export interface ParsedDefnHelper {
	name: string;
	params: string[];
	body: string;
}

export function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function skipWsAndComments(src: string, pos: number): number {
	let i = pos;
	while (i < src.length) {
		const ch = src[i];
		if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === ',') {
			i += 1;
		} else if (ch === ';') {
			while (i < src.length && src[i] !== '\n') i += 1;
		} else {
			break;
		}
	}
	return i;
}

function readStringEnd(src: string, start: number): number {
	let i = start + 1;
	while (i < src.length) {
		if (src[i] === '\\') {
			i += 2;
		} else if (src[i] === '"') {
			return i + 1;
		} else {
			i += 1;
		}
	}
	return src.length;
}

function stripLineComments(src: string): string {
	let out = '';
	let i = 0;
	while (i < src.length) {
		const ch = src[i];
		if (ch === '"') {
			const end = readStringEnd(src, i);
			out += src.slice(i, end);
			i = end;
		} else if (ch === ';') {
			while (i < src.length && src[i] !== '\n') {
				i += 1;
			}
		} else {
			out += ch;
			i += 1;
		}
	}
	return out;
}

function readBalancedForm(src: string, pos: number): { text: string; end: number } | null {
	const i = skipWsAndComments(src, pos);
	if (i >= src.length) return null;
	const ch = src[i];
	if (ch === '"') {
		const end = readStringEnd(src, i);
		return { text: src.slice(i, end), end };
	}
	if (ch === '(' || ch === '[' || ch === '{' || (ch === '#' && src[i + 1] === '{')) {
		const stack: string[] = [];
		let cur = i;
		if (ch === '#') {
			stack.push('{');
			cur += 2;
		}
		while (cur < src.length) {
			const c = src[cur];
			if (c === '\\') {
				cur += 2;
				continue;
			}
			if (c === '"') {
				cur = readStringEnd(src, cur);
				continue;
			}
			if (c === ';') {
				while (cur < src.length && src[cur] !== '\n') cur += 1;
				continue;
			}
			if (c === '(' || c === '[' || c === '{') {
				stack.push(c);
			} else if (c === ')' || c === ']' || c === '}') {
				const expected = c === ')' ? '(' : c === ']' ? '[' : '{';
				if (stack.length === 0 || stack[stack.length - 1] !== expected) return null;
				stack.pop();
				if (stack.length === 0) {
					return { text: src.slice(i, cur + 1), end: cur + 1 };
				}
			}
			cur += 1;
		}
		return null;
	}
	let end = i;
	while (end < src.length) {
		const c = src[end];
		if (
			c === ' ' ||
			c === '\t' ||
			c === '\n' ||
			c === '\r' ||
			c === ',' ||
			c === '(' ||
			c === ')' ||
			c === '[' ||
			c === ']' ||
			c === '{' ||
			c === '}' ||
			c === '"' ||
			c === ';'
		) {
			break;
		}
		end += 1;
	}
	return { text: src.slice(i, end), end };
}

function splitListForms(listSrc: string): string[] | null {
	const trimmed = stripLineComments(listSrc).trim();
	if (!trimmed.startsWith('(') || !trimmed.endsWith(')')) return null;
	const outer = readBalancedForm(trimmed, 0);
	if (!outer || outer.end !== trimmed.length) return null;
	const inner = trimmed.slice(1, -1);
	const forms: string[] = [];
	let pos = 0;
	while (pos < inner.length) {
		const nextPos = skipWsAndComments(inner, pos);
		if (nextPos >= inner.length) break;
		const form = readBalancedForm(inner, nextPos);
		if (!form || form.end <= nextPos) return null;
		forms.push(form.text);
		pos = form.end;
	}
	return forms;
}

function parseParamVector(paramsStr: string): string[] | null {
	const trimmed = paramsStr.trim();
	if (!trimmed.startsWith('[') || !trimmed.endsWith(']')) return null;
	const outer = readBalancedForm(trimmed, 0);
	if (!outer || outer.end !== trimmed.length) return null;
	const inner = trimmed.slice(1, -1);
	const params: string[] = [];
	let pos = 0;
	while (pos < inner.length) {
		const np = skipWsAndComments(inner, pos);
		if (np >= inner.length) break;
		const form = readBalancedForm(inner, np);
		if (!form || form.end <= np) return null;
		params.push(form.text);
		pos = form.end;
	}
	return params;
}

function parseDefnForms(source: string): ParsedDefnHelper | null {
	const forms = splitListForms(source);
	if (!forms || forms.length < 4 || forms[0] !== 'defn-') return null;
	const name = forms[1];
	if (!name || /^["[\]{}()]/.test(name)) return null;
	let paramsIdx = 2;
	if (forms[paramsIdx]?.startsWith('"')) {
		paramsIdx += 1;
	}
	if (forms.length <= paramsIdx + 1) return null;
	const params = parseParamVector(forms[paramsIdx]);
	if (!params) return null;
	const bodyForms = forms.slice(paramsIdx + 1);
	const body = bodyForms.length === 1 ? bodyForms[0] : `(do ${bodyForms.join(' ')})`;
	return { name, params, body };
}

export function extractHelperName(source: string): string | null {
	return parseDefnForms(source)?.name ?? null;
}

export function parseDefnHelpers(helpers: string[] | undefined): Map<string, ParsedDefnHelper> {
	const map = new Map<string, ParsedDefnHelper>();
	for (const raw of helpers ?? []) {
		const parsed = parseDefnForms(raw);
		if (parsed) {
			map.set(parsed.name, parsed);
		}
	}
	return map;
}

export function expandDefnHelperCalls(
	expr: string,
	helpers: Map<string, ParsedDefnHelper>,
	depth = 0,
	counter: { n: number } = { n: 0 }
): string {
	if (helpers.size === 0 || depth > 8) return expr;
	const trimmed = stripLineComments(expr).trim();
	if (trimmed.startsWith('(') && trimmed.endsWith(')')) {
		const forms = splitListForms(trimmed);
		if (forms && forms.length >= 1) {
			const head = forms[0];
			const helper = helpers.get(head);
			if (helper && helper.params.length === forms.length - 1) {
				const expandedArgs = forms
					.slice(1)
					.map((a) => expandDefnHelperCalls(a, helpers, depth + 1, counter));
				const expandedBody = expandDefnHelperCalls(helper.body, helpers, depth + 1, counter);
				if (helper.params.length === 0) return expandedBody;
				const temps = helper.params.map(() => `repl-arg-${counter.n++}`);
				const tempBindings = expandedArgs.map((arg, idx) => `${temps[idx]} ${arg}`);
				const paramBindings = helper.params.map((p, idx) => `${p} ${temps[idx]}`);
				return `(let [${[...tempBindings, ...paramBindings].join(' ')}] ${expandedBody})`;
			}
			return `(${forms.map((f) => expandDefnHelperCalls(f, helpers, depth + 1, counter)).join(' ')})`;
		}
	}
	if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
		const outer = readBalancedForm(trimmed, 0);
		if (outer && outer.end === trimmed.length) {
			const inner = trimmed.slice(1, -1);
			const items: string[] = [];
			let pos = 0;
			while (pos < inner.length) {
				const np = skipWsAndComments(inner, pos);
				if (np >= inner.length) break;
				const f = readBalancedForm(inner, np);
				if (!f || f.end <= np) return expr;
				items.push(expandDefnHelperCalls(f.text, helpers, depth + 1, counter));
				pos = f.end;
			}
			return `[${items.join(' ')}]`;
		}
	}
	if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
		const outer = readBalancedForm(trimmed, 0);
		if (outer && outer.end === trimmed.length) {
			const inner = trimmed.slice(1, -1);
			const items: string[] = [];
			let pos = 0;
			while (pos < inner.length) {
				const np = skipWsAndComments(inner, pos);
				if (np >= inner.length) break;
				const f = readBalancedForm(inner, np);
				if (!f || f.end <= np) return expr;
				items.push(expandDefnHelperCalls(f.text, helpers, depth + 1, counter));
				pos = f.end;
			}
			return `{${items.join(' ')}}`;
		}
	}
	if (trimmed.startsWith('#{') && trimmed.endsWith('}')) {
		const outer = readBalancedForm(trimmed, 0);
		if (outer && outer.end === trimmed.length) {
			const inner = trimmed.slice(2, -1);
			const items: string[] = [];
			let pos = 0;
			while (pos < inner.length) {
				const np = skipWsAndComments(inner, pos);
				if (np >= inner.length) break;
				const f = readBalancedForm(inner, np);
				if (!f || f.end <= np) return expr;
				items.push(expandDefnHelperCalls(f.text, helpers, depth + 1, counter));
				pos = f.end;
			}
			return `#{${items.join(' ')}}`;
		}
	}
	return expr;
}

/** A value as Runtara Lisp writes it: nil, "text", [1 2 3], {:key value}. */
export function formatReplResult(value: unknown): string {
	try {
		return lispValue(value, 0);
	} catch {
		return 'unserializable';
	}
}

const KEYWORD = /^[A-Za-z_*+!?<>=-][A-Za-z0-9_*+!?<>=.-]*$/;

function lispValue(v: unknown, indent: number): string {
	if (v === null || v === undefined) return 'nil';
	if (typeof v === 'string') return JSON.stringify(v);
	if (typeof v === 'number' || typeof v === 'boolean') return String(v);
	const pad = ' '.repeat(indent + 1);
	if (Array.isArray(v)) {
		const parts = v.map((x) => lispValue(x, indent + 1));
		const flat = `[${parts.join(' ')}]`;
		return flat.length <= 60 && !flat.includes('\n') ? flat : `[${parts.join(`\n${pad}`)}]`;
	}
	if (typeof v === 'object') {
		const parts = Object.entries(v as Record<string, unknown>).map(
			([k, x]) => `${KEYWORD.test(k) ? `:${k}` : JSON.stringify(k)} ${lispValue(x, indent + 1)}`
		);
		const flat = `{${parts.join(', ')}}`;
		return flat.length <= 60 && !flat.includes('\n') ? flat : `{${parts.join(`\n${pad}`)}}`;
	}
	return typeof v === 'bigint' ? v.toString() : 'unserializable';
}

export function nowIso(): string {
	return new Date().toISOString();
}

export function formatJsonOrDash(value: unknown): string {
	if (value === null || value === undefined) return '—';
	if (typeof value === 'string') return value;
	try {
		return JSON.stringify(value, null, 2);
	} catch {
		return 'unserializable';
	}
}

export interface FormattedTraceEvent {
	stepLabel: string | null;
	stepType: string | null;
	detail: string | null;
}

function safeCompactJson(value: unknown): string {
	if (typeof value === 'string') return value;
	if (typeof value === 'number' || typeof value === 'boolean' || typeof value === 'bigint') {
		return String(value);
	}
	try {
		return JSON.stringify(value);
	} catch {
		return 'unserializable';
	}
}

function nonEmptyString(value: unknown): string | null {
	return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null;
}

const TRACE_META_KEYS = new Set([
	'step_id',
	'stepId',
	'step_name',
	'stepName',
	'step_type',
	'stepType'
]);

export function formatTraceEvent(ev: { kind: string; payload: unknown }): FormattedTraceEvent {
	const payload = ev.payload;
	if (isRecord(payload)) {
		const stepId = nonEmptyString(payload.step_id ?? payload.stepId);
		const stepName = nonEmptyString(payload.step_name ?? payload.stepName);
		const stepLabel =
			stepId && stepName && stepId !== stepName
				? `${stepName} (${stepId})`
				: (stepId ?? stepName ?? null);
		const stepType = nonEmptyString(payload.step_type ?? payload.stepType);

		const msg = nonEmptyString(payload.message) ?? nonEmptyString(payload.error);
		let detail: string | null = msg;
		if (!detail && payload.outputs !== undefined) {
			detail = `outputs: ${safeCompactJson(payload.outputs)}`;
		} else if (!detail && payload.inputs !== undefined) {
			detail = `inputs: ${safeCompactJson(payload.inputs)}`;
		} else if (!detail) {
			const restEntries = Object.entries(payload).filter(([k]) => !TRACE_META_KEYS.has(k));
			if (restEntries.length > 0) {
				detail = safeCompactJson(Object.fromEntries(restEntries));
			}
		}
		return { stepLabel, stepType, detail };
	}

	if (payload === null || payload === undefined) {
		return { stepLabel: null, stepType: null, detail: null };
	}
	return {
		stepLabel: null,
		stepType: null,
		detail: safeCompactJson(payload)
	};
}
