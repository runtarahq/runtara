import { utf8ByteOffsetToUtf16 } from '../code/utf8';
import type {
	EffectType,
	FlowGraphView,
	FlowNode,
	MoveDirection,
	ScopeInfo,
	WorkflowConfigSummary
} from '../types';
import { buildReplStepContext, evaluateLispExpression } from '../wasm';

export function toPatchString(
	current: string | undefined,
	draft: string
): string | null | undefined {
	const cur = current ?? '';
	if (draft === cur) return undefined;
	if (draft.trim() === '') {
		return cur !== '' ? null : undefined;
	}
	return draft;
}

export function toPatchNumber(
	current: number | undefined,
	draft: string | number | null | undefined
): number | null | undefined {
	const trimmed = draft === null || draft === undefined ? '' : String(draft).trim();
	if (trimmed === '') {
		return current !== undefined ? null : undefined;
	}
	const parsed = Number(trimmed);
	if (!Number.isFinite(parsed)) return undefined;
	if (parsed === current) return undefined;
	return parsed;
}

export function toPatchBoolean(
	current: boolean | undefined,
	draft: boolean | null
): boolean | null | undefined {
	if (draft === null) {
		return current !== undefined ? null : undefined;
	}
	if (draft === current) return undefined;
	return draft;
}

const SIMPLE_LISP_SYMBOL = /^[a-zA-Z_*+!?<>-][a-zA-Z0-9_*+!?'<>.-]*$/;
const NUMBER_LITERAL = /^-?\d+(\.\d+)?$/;

/**
 * Quote plain text/URL values typed into a `string` app-step input so non-developers can enter
 * `https://example.com/orders` or `Order received` without Clojure `[L013]` syntax errors, while
 * keeping Clojure expressions (`(:url data)`, `(str ...)`, `"..."`, `my-var`) untouched.
 */
export function normalizeStringInputExpr(raw: string): string {
	const trimmed = raw.trim();
	if (!trimmed) return '';
	const first = trimmed[0];
	if (
		first === '"' ||
		first === '(' ||
		first === '[' ||
		first === '{' ||
		first === ':' ||
		first === '#' ||
		first === "'"
	) {
		return trimmed;
	}
	if (
		trimmed === 'true' ||
		trimmed === 'false' ||
		trimmed === 'nil' ||
		NUMBER_LITERAL.test(trimmed) ||
		SIMPLE_LISP_SYMBOL.test(trimmed)
	) {
		return trimmed;
	}
	return JSON.stringify(trimmed);
}

export function parseHelperParams(raw: string): string[] {
	const trimmed = raw.trim();
	const inner = trimmed.startsWith('[') && trimmed.endsWith(']') ? trimmed.slice(1, -1) : trimmed;
	return inner
		.split(/[\s,]+/)
		.map((s) => s.trim())
		.filter((s) => s.length > 0);
}

export function parseCaseMatchLiteral(raw: string): unknown {
	const trimmed = raw.trim();
	if (trimmed === 'true') return true;
	if (trimmed === 'false') return false;
	if (trimmed === 'nil') return null;
	if (/^-?\d+(\.\d+)?$/.test(trimmed)) {
		return Number(trimmed);
	}
	return trimmed;
}

export function formatCaseMatchLiteral(val: unknown): string {
	if (typeof val === 'string') return val;
	if (typeof val === 'number' || typeof val === 'boolean') return String(val);
	if (val === null || val === undefined) return 'nil';
	return JSON.stringify(val);
}

function defaultForSchemaType(typeName: unknown): unknown {
	switch (typeName) {
		case 'number':
			return 10;
		case 'integer':
			return 1;
		case 'boolean':
			return false;
		case 'array':
			return [];
		case 'object':
			return {};
		default:
			return 'sample';
	}
}

export function seedWorkflowSampleData(config: WorkflowConfigSummary): Record<string, unknown> {
	const data: Record<string, unknown> = {};
	for (const [key, rawField] of Object.entries(config.inputs ?? {})) {
		if (rawField && typeof rawField === 'object' && !Array.isArray(rawField)) {
			const rec = rawField as Record<string, unknown>;
			if (rec.example !== undefined) {
				data[key] = rec.example;
			} else if (rec.default !== undefined) {
				data[key] = rec.default;
			} else {
				data[key] = defaultForSchemaType(rec.type);
			}
		} else {
			data[key] = 'sample';
		}
	}
	return data;
}

export function seedWorkflowVariables(config: WorkflowConfigSummary): Record<string, unknown> {
	const vars: Record<string, unknown> = {};
	for (const [key, v] of Object.entries(config.variables ?? {})) {
		if (v && typeof v === 'object' && 'value' in v) {
			vars[key] = v.value;
		}
	}
	return vars;
}

export interface PureEvalPreviewResult {
	ok: boolean;
	value?: unknown;
	formatted?: string;
	error?: string;
}

export interface KvEntry {
	key: string;
	value: string;
}

export function formatEvalValue(val: unknown): string {
	if (val === undefined) return 'nil';
	if (typeof val === 'string') return JSON.stringify(val);
	if (typeof val === 'number' || typeof val === 'boolean' || val === null) {
		return String(val);
	}
	try {
		return JSON.stringify(val, null, 2);
	} catch {
		return 'unserializable';
	}
}

type PatternForm =
	| { kind: 'symbol'; text: string }
	| { kind: 'keyword'; text: string }
	| { kind: 'string'; text: string }
	| { kind: 'vector'; text: string; items: PatternForm[] }
	| { kind: 'map'; text: string; entries: Array<[PatternForm, PatternForm]> }
	| { kind: 'other'; text: string };

interface EvalPreviewContext {
	data: Record<string, unknown>;
	variables: Record<string, unknown>;
	run: Record<string, unknown>;
	bindings: Record<string, unknown>;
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

function readStringTokenEnd(src: string, start: number): number {
	let i = start + 1;
	while (i < src.length) {
		const ch = src[i];
		if (ch === '\\') {
			i += 2;
		} else if (ch === '"') {
			return i + 1;
		} else {
			i += 1;
		}
	}
	return src.length;
}

function readBalancedForm(src: string, startPos: number): string | null {
	const open = src[startPos];
	if (open !== '(' && open !== '[' && open !== '{') return null;
	const stack: string[] = [];
	let i = startPos;
	while (i < src.length) {
		const ch = src[i];
		if (ch === '\\') {
			i += 2;
			continue;
		}
		if (ch === '"') {
			i = readStringTokenEnd(src, i);
			continue;
		}
		if (ch === ';') {
			while (i < src.length && src[i] !== '\n') i += 1;
			continue;
		}
		if (ch === '(' || ch === '[' || ch === '{') {
			stack.push(ch);
		} else if (ch === ')' || ch === ']' || ch === '}') {
			const expected = ch === ')' ? '(' : ch === ']' ? '[' : '{';
			if (stack.length === 0 || stack[stack.length - 1] !== expected) {
				return null;
			}
			stack.pop();
			if (stack.length === 0) {
				return src.slice(startPos, i + 1);
			}
		}
		i += 1;
	}
	return null;
}

function findEnclosingBracketPos(src: string, targetPos: number, openChar: string): number {
	const stack: Array<{ ch: string; pos: number }> = [];
	let i = 0;
	const limit = Math.min(targetPos, src.length);
	while (i < limit) {
		const ch = src[i];
		if (ch === '\\') {
			i += 2;
			continue;
		}
		if (ch === '"') {
			i = readStringTokenEnd(src, i);
			continue;
		}
		if (ch === ';') {
			while (i < limit && src[i] !== '\n') i += 1;
			continue;
		}
		if (ch === '(' || ch === '[' || ch === '{') {
			stack.push({ ch, pos: i });
		} else if (ch === ')' || ch === ']' || ch === '}') {
			const expected = ch === ')' ? '(' : ch === ']' ? '[' : '{';
			if (stack.length > 0 && stack[stack.length - 1].ch === expected) {
				stack.pop();
			}
		}
		i += 1;
	}
	for (let k = stack.length - 1; k >= 0; k -= 1) {
		if (stack[k].ch === openChar) {
			return stack[k].pos;
		}
	}
	return -1;
}

function findImmediateEnclosingBracket(
	src: string,
	targetPos: number
): { ch: string; pos: number } | null {
	const stack: Array<{ ch: string; pos: number }> = [];
	let i = 0;
	const limit = Math.min(targetPos, src.length);
	while (i < limit) {
		const ch = src[i];
		if (ch === '\\') {
			i += 2;
			continue;
		}
		if (ch === '"') {
			i = readStringTokenEnd(src, i);
			continue;
		}
		if (ch === ';') {
			while (i < limit && src[i] !== '\n') i += 1;
			continue;
		}
		if (ch === '(' || ch === '[' || ch === '{') {
			stack.push({ ch, pos: i });
		} else if (ch === ')' || ch === ']' || ch === '}') {
			const expected = ch === ')' ? '(' : ch === ']' ? '[' : '{';
			if (stack.length > 0 && stack[stack.length - 1].ch === expected) {
				stack.pop();
			}
		}
		i += 1;
	}
	return stack.length > 0 ? stack[stack.length - 1] : null;
}

function isLetBindingVector(src: string, openBracketPos: number): boolean {
	if (src[openBracketPos] !== '[') return false;
	const end = findLastSignificantCharBefore(src, openBracketPos);
	if (end < 2) return false;
	if (src.slice(end - 2, end + 1) !== 'let') return false;
	const beforeLet = end - 3;
	if (beforeLet < 0) return false;
	const ch = src[beforeLet];
	return ch === '(' || ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === ',';
}

function findLastSignificantCharBefore(src: string, targetPos: number): number {
	const limit = Math.min(targetPos, src.length);
	let lastPos = -1;
	let i = 0;
	while (i < limit) {
		const ch = src[i];
		if (ch === '\\') {
			if (i + 1 < limit) {
				lastPos = i + 1;
			}
			i += 2;
			continue;
		}
		if (ch === '"') {
			const end = readStringTokenEnd(src, i);
			if (end <= limit) {
				lastPos = end - 1;
			}
			i = end;
			continue;
		}
		if (ch === ';') {
			while (i < limit && src[i] !== '\n') i += 1;
			continue;
		}
		if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === ',') {
			i += 1;
			continue;
		}
		lastPos = i;
		i += 1;
	}
	return lastPos;
}

function parsePatternFormAt(
	src: string,
	pos: number
): { form: PatternForm; nextPos: number } | null {
	const i = skipWsAndComments(src, pos);
	if (i >= src.length) return null;

	const ch = src[i];
	if (ch === '"') {
		const end = readStringTokenEnd(src, i);
		return { form: { kind: 'string', text: src.slice(i, end) }, nextPos: end };
	}

	if (ch === '[') {
		const items: PatternForm[] = [];
		let cur = i + 1;
		while (cur < src.length) {
			cur = skipWsAndComments(src, cur);
			if (cur >= src.length) break;
			if (src[cur] === ']') {
				return {
					form: { kind: 'vector', text: src.slice(i, cur + 1), items },
					nextPos: cur + 1
				};
			}
			const parsed = parsePatternFormAt(src, cur);
			if (!parsed) break;
			items.push(parsed.form);
			cur = parsed.nextPos;
		}
		return null;
	}

	if (ch === '{') {
		const forms: PatternForm[] = [];
		let cur = i + 1;
		while (cur < src.length) {
			cur = skipWsAndComments(src, cur);
			if (cur >= src.length) break;
			if (src[cur] === '}') {
				const entries: Array<[PatternForm, PatternForm]> = [];
				for (let idx = 0; idx + 1 < forms.length; idx += 2) {
					entries.push([forms[idx], forms[idx + 1]]);
				}
				return {
					form: { kind: 'map', text: src.slice(i, cur + 1), entries },
					nextPos: cur + 1
				};
			}
			const parsed = parsePatternFormAt(src, cur);
			if (!parsed) break;
			forms.push(parsed.form);
			cur = parsed.nextPos;
		}
		return null;
	}

	if (ch === '(' || (ch === '#' && src[i + 1] === '{')) {
		const openIdx = ch === '#' ? i + 1 : i;
		const balanced = readBalancedForm(src, openIdx);
		if (balanced) {
			return {
				form: { kind: 'other', text: src.slice(i, openIdx + balanced.length) },
				nextPos: openIdx + balanced.length
			};
		}
		return null;
	}

	if (ch === ')' || ch === ']' || ch === '}') {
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
	const text = src.slice(i, end);
	if (text.startsWith(':')) {
		return { form: { kind: 'keyword', text }, nextPos: end };
	}
	return { form: { kind: 'symbol', text }, nextPos: end };
}

function recoverFullBindingPattern(lispSource: string, producer: FlowNode): string {
	if (producer.detail.kind !== 'binding') return '';
	const fallback = producer.detail.pattern.trim();

	if (fallback.startsWith('{')) {
		if (lispSource && (producer.span.start > 0 || producer.span.end > 0)) {
			const startUtf16 = utf8ByteOffsetToUtf16(lispSource, producer.span.start);
			if (lispSource[startUtf16] === '{') {
				const direct = readBalancedForm(lispSource, startUtf16);
				if (direct) return direct;
			} else {
				const openPos = findEnclosingBracketPos(lispSource, startUtf16, '{');
				if (openPos >= 0) {
					const balanced = readBalancedForm(lispSource, openPos);
					if (balanced) return balanced;
				}
			}
		}
		const snippet = producer.sourceSnippet ?? '';
		const orMatch = snippet.match(/:or\s*\{/);
		if (orMatch && orMatch.index !== undefined) {
			const braceOffset = snippet.indexOf('{', orMatch.index);
			const orMap = braceOffset >= 0 ? readBalancedForm(snippet, braceOffset) : null;
			if (orMap && fallback.endsWith('}')) {
				return `${fallback.slice(0, -1)} :or ${orMap}}`;
			}
		}
		return fallback;
	}

	if (
		fallback.startsWith('[') &&
		fallback.includes('{') &&
		lispSource &&
		(producer.span.start > 0 || producer.span.end > 0)
	) {
		const startUtf16 = utf8ByteOffsetToUtf16(lispSource, producer.span.start);
		// A binding's span starts at its pattern.
		if (lispSource[startUtf16] === '[') {
			const direct = readBalancedForm(lispSource, startUtf16);
			if (direct) return direct;
		}
		const prev = findLastSignificantCharBefore(lispSource, startUtf16);
		if (prev >= 0 && lispSource[prev] === ']') {
			const openPos = findEnclosingBracketPos(lispSource, prev, '[');
			if (openPos >= 0) {
				const balanced = readBalancedForm(lispSource, openPos);
				if (balanced) return balanced;
			}
		}
	}

	return fallback;
}

function unquoteStringLiteral(raw: string): string {
	try {
		return JSON.parse(raw) as string;
	} catch {
		return raw.slice(1, -1);
	}
}

async function resolveDestructuredBindings(
	pattern: PatternForm,
	rawValue: unknown,
	out: Record<string, unknown>,
	evalContext: EvalPreviewContext
): Promise<void> {
	if (pattern.kind === 'symbol') {
		if (pattern.text && pattern.text !== '_') {
			out[pattern.text] = rawValue;
		}
		return;
	}

	if (pattern.kind === 'map') {
		const defaults: Record<string, string> = {};
		const keyBindings: Array<{ varName: string; lookupKey: string }> = [];
		let asVar: string | null = null;

		for (const [k, v] of pattern.entries) {
			if (k.kind === 'keyword' && k.text === ':or' && v.kind === 'map') {
				for (const [dk, dv] of v.entries) {
					if (dk.kind === 'symbol' && dk.text !== '_') {
						defaults[dk.text] = dv.text;
					}
				}
			} else if (
				k.kind === 'keyword' &&
				(k.text === ':keys' || k.text === ':strs' || k.text === ':syms') &&
				v.kind === 'vector'
			) {
				for (const item of v.items) {
					if (item.kind === 'symbol' && item.text !== '_') {
						keyBindings.push({ varName: item.text, lookupKey: item.text });
					} else if (item.kind === 'keyword' && item.text.length > 1) {
						const name = item.text.slice(1);
						keyBindings.push({ varName: name, lookupKey: name });
					}
				}
			} else if (k.kind === 'keyword' && k.text === ':as' && v.kind === 'symbol') {
				if (v.text !== '_') asVar = v.text;
			} else if (k.kind === 'symbol' && k.text !== '_') {
				if (v.kind === 'keyword' && v.text.length > 1) {
					keyBindings.push({ varName: k.text, lookupKey: v.text.slice(1) });
				} else if (v.kind === 'string') {
					keyBindings.push({ varName: k.text, lookupKey: unquoteStringLiteral(v.text) });
				}
			}
		}

		const obj =
			rawValue !== null && typeof rawValue === 'object' && !Array.isArray(rawValue)
				? (rawValue as Record<string, unknown>)
				: null;

		for (const { varName, lookupKey } of keyBindings) {
			if (obj && Object.prototype.hasOwnProperty.call(obj, lookupKey)) {
				out[varName] = obj[lookupKey];
			} else if (Object.prototype.hasOwnProperty.call(defaults, varName)) {
				const defRes = await evaluateLispExpression(defaults[varName], evalContext);
				out[varName] = defRes.success ? defRes.value : null;
			} else {
				out[varName] = null;
			}
		}

		if (asVar) {
			out[asVar] = rawValue;
		}
		return;
	}

	if (pattern.kind === 'vector') {
		const arr: unknown[] | null = Array.isArray(rawValue) ? (rawValue as unknown[]) : null;
		let posIdx = 0;
		for (let i = 0; i < pattern.items.length; i += 1) {
			const item = pattern.items[i];
			if (item.kind === 'symbol' && item.text === '&') {
				const restPat = pattern.items[i + 1];
				if (restPat) {
					const tail = arr && arr.length > posIdx ? arr.slice(posIdx) : null;
					await resolveDestructuredBindings(restPat, tail, out, evalContext);
				}
				i += 1;
				continue;
			}
			if (item.kind === 'keyword' && item.text === ':as') {
				const asPat = pattern.items[i + 1];
				if (asPat?.kind === 'symbol' && asPat.text !== '_') {
					out[asPat.text] = rawValue;
				}
				i += 1;
				continue;
			}
			const elem = arr && posIdx < arr.length ? arr[posIdx] : null;
			await resolveDestructuredBindings(item, elem, out, evalContext);
			posIdx += 1;
		}
	}
}

function recoverEffectfulLetPattern(lispSource: string, producer: FlowNode): string | null {
	if (!lispSource || (producer.span.start === 0 && producer.span.end === 0)) {
		return null;
	}
	const rhsStart = utf8ByteOffsetToUtf16(lispSource, producer.span.start);
	const enclosing = findImmediateEnclosingBracket(lispSource, rhsStart);
	if (!enclosing || !isLetBindingVector(lispSource, enclosing.pos)) {
		return null;
	}
	const prevEnd = findLastSignificantCharBefore(lispSource, rhsStart);
	if (prevEnd <= enclosing.pos) return null;
	const lastChar = lispSource[prevEnd];
	if (lastChar !== '}' && lastChar !== ']') {
		return null;
	}
	const openChar = lastChar === '}' ? '{' : '[';
	const openPos = findEnclosingBracketPos(lispSource, prevEnd, openChar);
	if (openPos <= enclosing.pos) return null;
	return readBalancedForm(lispSource, openPos);
}

export async function extractEffectfulBindingValues(
	producer: FlowNode,
	rawValue: unknown,
	lispSource: string,
	evalContext: EvalPreviewContext
): Promise<Record<string, unknown> | null> {
	const pattern = recoverEffectfulLetPattern(lispSource, producer);
	if (pattern) {
		const parsed = parsePatternFormAt(pattern, 0);
		if (parsed && (parsed.form.kind === 'map' || parsed.form.kind === 'vector')) {
			const resolved: Record<string, unknown> = {};
			await resolveDestructuredBindings(parsed.form, rawValue, resolved, evalContext);
			return resolved;
		}
	}
	const writes = producer.writes ?? [];
	if (writes.length > 1) {
		if (rawValue !== null && typeof rawValue === 'object' && !Array.isArray(rawValue)) {
			const rec = rawValue as Record<string, unknown>;
			const resolved: Record<string, unknown> = {};
			for (const w of writes) {
				if (w && w !== '_') {
					resolved[w] = Object.prototype.hasOwnProperty.call(rec, w) ? rec[w] : null;
				}
			}
			return resolved;
		}
		if (Array.isArray(rawValue)) {
			const resolved: Record<string, unknown> = {};
			writes.forEach((w, idx) => {
				if (w && w !== '_') {
					resolved[w] = idx < rawValue.length ? rawValue[idx] : null;
				}
			});
			return resolved;
		}
	}
	return null;
}

export async function extractBindingPreviewValues(
	producer: FlowNode,
	rawValue: unknown,
	lispSource: string,
	evalContext: EvalPreviewContext
): Promise<Record<string, unknown> | null> {
	if (producer.detail.kind !== 'binding') return null;
	const fullPattern = recoverFullBindingPattern(lispSource, producer).trim();
	if (!fullPattern.startsWith('{') && !fullPattern.startsWith('[')) {
		return null;
	}
	const parsed = parsePatternFormAt(fullPattern, 0);
	if (!parsed) return null;
	const resolved: Record<string, unknown> = {};
	await resolveDestructuredBindings(parsed.form, rawValue, resolved, evalContext);
	return resolved;
}

export async function extractBindingPreviewValue(
	producer: FlowNode,
	bindingName: string,
	rawValue: unknown,
	lispSource: string,
	evalContext: EvalPreviewContext
): Promise<unknown> {
	const resolved = await extractBindingPreviewValues(producer, rawValue, lispSource, evalContext);
	if (resolved && Object.prototype.hasOwnProperty.call(resolved, bindingName)) {
		return resolved[bindingName];
	}
	if (
		producer.detail.kind === 'binding' &&
		producer.detail.pattern.trim().startsWith('{') &&
		(producer.writes ?? []).includes(bindingName) &&
		rawValue !== null &&
		typeof rawValue === 'object' &&
		!Array.isArray(rawValue)
	) {
		const rec = rawValue as Record<string, unknown>;
		return Object.prototype.hasOwnProperty.call(rec, bindingName) ? rec[bindingName] : null;
	}
	return rawValue;
}

export async function evaluateBindingChainPreview(
	lispSource: string,
	flowGraph: FlowGraphView,
	nodeId: string,
	exprSource: string,
	sampleData?: Record<string, unknown>
): Promise<PureEvalPreviewResult> {
	const trimmed = exprSource.trim();
	if (!trimmed) {
		return { ok: false, error: 'Expression is empty' };
	}

	const data = sampleData ?? seedWorkflowSampleData(flowGraph.config);
	const variables = seedWorkflowVariables(flowGraph.config);
	const bindings: Record<string, unknown> = {};
	const run = { id: 'preview-run', version: 1 };

	try {
		const ctxRes = await buildReplStepContext(lispSource, nodeId);
		if (ctxRes.success) {
			Object.assign(variables, ctxRes.variables);
			const nodeById = new Map<string, FlowNode>();
			const nodeIndexById = new Map<string, number>();
			flowGraph.nodes.forEach((n, idx) => {
				nodeById.set(n.id, n);
				nodeIndexById.set(n.id, idx);
			});

			const findProducer = (producerNodeId: string, bindingName: string): FlowNode | undefined =>
				nodeById.get(producerNodeId) ??
				flowGraph.nodes.find((n) => (n.writes ?? []).includes(bindingName));

			const bindingScopeEntries = ctxRes.inScopeBindings
				.filter((b) => b.kind === 'binding')
				.map((b) => {
					const producer = findProducer(b.producerNodeId, b.name);
					const order = producer
						? (nodeIndexById.get(producer.id) ?? Number.MAX_SAFE_INTEGER)
						: Number.MAX_SAFE_INTEGER;
					return { b, producer, order };
				})
				.sort((a, c) => a.order - c.order);

			type CachedProducerResult =
				{ ok: true; value: unknown; destructured: Record<string, unknown> | null } | { ok: false };
			const evaluatedProducers = new Map<string, CachedProducerResult>();

			const evaluateProducer = async (
				producer: FlowNode,
				visited: Set<string>
			): Promise<CachedProducerResult> => {
				const existing = evaluatedProducers.get(producer.id);
				if (existing) return existing;
				if (visited.has(producer.id)) return { ok: false };
				if (producer.detail.kind !== 'binding' || !producer.detail.isPure) {
					return { ok: false };
				}

				visited.add(producer.id);
				const producerBindings: Record<string, unknown> = { ...bindings };
				for (const r of producer.reads ?? []) {
					if (r.kind !== 'binding') continue;
					const upstream = findProducer(r.producerNodeId, r.binding);
					if (!upstream || upstream.id === producer.id) continue;
					const upRes = await evaluateProducer(upstream, visited);
					if (upRes.ok) {
						if (
							upRes.destructured &&
							Object.prototype.hasOwnProperty.call(upRes.destructured, r.binding)
						) {
							producerBindings[r.binding] = upRes.destructured[r.binding];
						} else {
							producerBindings[r.binding] = await extractBindingPreviewValue(
								upstream,
								r.binding,
								upRes.value,
								lispSource,
								{ data, variables, run, bindings: producerBindings }
							);
						}
					}
				}

				const evalPrev = await evaluateLispExpression(producer.detail.exprSource, {
					data,
					variables,
					run,
					bindings: producerBindings
				});

				let cached: CachedProducerResult;
				if (evalPrev.success) {
					const destructured = await extractBindingPreviewValues(
						producer,
						evalPrev.value,
						lispSource,
						{ data, variables, run, bindings: producerBindings }
					);
					cached = { ok: true, value: evalPrev.value, destructured };
				} else {
					cached = { ok: false };
				}
				visited.delete(producer.id);
				evaluatedProducers.set(producer.id, cached);
				return cached;
			};

			for (const { b, producer } of bindingScopeEntries) {
				if (producer?.detail.kind === 'binding' && producer.detail.isPure) {
					const cached = await evaluateProducer(producer, new Set<string>());
					if (cached.ok) {
						if (
							cached.destructured &&
							Object.prototype.hasOwnProperty.call(cached.destructured, b.name)
						) {
							bindings[b.name] = cached.destructured[b.name];
						} else {
							bindings[b.name] = await extractBindingPreviewValue(
								producer,
								b.name,
								cached.value,
								lispSource,
								{ data, variables, run, bindings }
							);
						}
					}
				}
			}
		} else {
			// Fallback: sequentially evaluate preceding pure Binding nodes in graph order
			for (const node of flowGraph.nodes) {
				if (node.id === nodeId) break;
				if (node.detail.kind === 'binding' && node.detail.isPure) {
					const evalPrev = await evaluateLispExpression(node.detail.exprSource, {
						data,
						variables,
						run,
						bindings
					});
					if (evalPrev.success) {
						const destructured = await extractBindingPreviewValues(
							node,
							evalPrev.value,
							lispSource,
							{ data, variables, run, bindings }
						);
						for (const w of node.writes ?? []) {
							if (w && w !== '_') {
								if (destructured && Object.prototype.hasOwnProperty.call(destructured, w)) {
									bindings[w] = destructured[w];
								} else {
									bindings[w] = await extractBindingPreviewValue(
										node,
										w,
										evalPrev.value,
										lispSource,
										{ data, variables, run, bindings }
									);
								}
							}
						}
					}
				}
			}
		}

		const result = await evaluateLispExpression(trimmed, {
			data,
			variables,
			run,
			bindings
		});
		if (!result.success) {
			return {
				ok: false,
				error: result.error || result.diagnostic?.message || 'Evaluation failed'
			};
		}
		return {
			ok: true,
			value: result.value,
			formatted: formatEvalValue(result.value)
		};
	} catch (err) {
		return {
			ok: false,
			error: err instanceof Error ? err.message : String(err)
		};
	}
}

function isTypeCompatible(actual: EffectType | undefined, expected: string | undefined): boolean {
	if (!actual || !expected || actual.type === 'any') return false;
	if (actual.type === expected) return true;
	if (expected === 'number' && actual.type === 'integer') return true;
	if (expected === 'connection' && actual.type === 'string') return true;
	return false;
}

export function buildExpressionSuggestions(
	flowGraph: FlowGraphView,
	node: FlowNode,
	scope?: ScopeInfo | null,
	expectedType?: string
): string[] {
	const seen = new Set<string>();
	const prioritized: string[] = [];
	const rest: string[] = [];
	const push = (val: string, priority = false) => {
		if (!val || val === '_' || seen.has(val)) return;
		seen.add(val);
		if (priority) prioritized.push(val);
		else rest.push(val);
	};

	if (scope) {
		for (const binding of scope.bindings) {
			if (!binding.name || binding.name === '_') continue;
			push(binding.name, isTypeCompatible(binding.type, expectedType));
			if (binding.type.type === 'object' && binding.type.fields) {
				for (const [k, ft] of Object.entries(binding.type.fields)) {
					push(`(:${k} ${binding.name})`, isTypeCompatible(ft, expectedType));
					if (ft.type === 'object' && ft.fields) {
						for (const [nk, nft] of Object.entries(ft.fields)) {
							push(`(:${nk} (:${k} ${binding.name}))`, isTypeCompatible(nft, expectedType));
						}
					}
				}
			}
		}
		for (const [k, vt] of Object.entries(scope.variables ?? {})) {
			push(`(:${k} variables)`, isTypeCompatible(vt, expectedType));
		}
	}

	push('data');
	push('variables');
	push('run');

	for (const key of Object.keys(flowGraph.config.inputs ?? {})) {
		push(`(:${key} data)`);
	}
	for (const key of Object.keys(flowGraph.config.variables ?? {})) {
		push(`(:${key} variables)`);
	}
	for (const read of node.reads ?? []) {
		push(read.binding);
	}
	if (!scope) {
		for (const n of flowGraph.nodes) {
			if (n.id === node.id) break;
			for (const w of n.writes ?? []) {
				push(w);
			}
		}
	}
	return [...prioritized, ...rest];
}

export function getLexicalSiblingNeighbors(
	flowGraph: FlowGraphView,
	nodeId: string
): { prevId: string | null; nextId: string | null } {
	const node = flowGraph.nodes.find((n) => n.id === nodeId);
	if (!node) return { prevId: null, nextId: null };
	const siblings = flowGraph.nodes.filter(
		(n) =>
			n.kind !== 'Start' &&
			n.kind !== 'Finish' &&
			n.kind !== 'Merge' &&
			(n.parentId ?? null) === (node.parentId ?? null) &&
			(n.slot ?? null) === (node.slot ?? null)
	);
	const idx = siblings.findIndex((n) => n.id === nodeId);
	if (idx === -1) return { prevId: null, nextId: null };
	return {
		prevId: idx > 0 ? siblings[idx - 1].id : null,
		nextId: idx < siblings.length - 1 ? siblings[idx + 1].id : null
	};
}

export function wouldInvertDataFlow(
	flowGraph: FlowGraphView,
	nodeId: string,
	direction: MoveDirection
): { inverts: boolean; conflicts: string[] } {
	const { prevId, nextId } = getLexicalSiblingNeighbors(flowGraph, nodeId);
	const neighborId = direction === 'up' ? prevId : nextId;
	if (!neighborId) return { inverts: false, conflicts: [] };

	const dfEdges = flowGraph.dataFlowEdges ?? [];
	const conflicts = new Set<string>();

	for (const edge of dfEdges) {
		if (direction === 'up' && edge.fromNodeId === neighborId && edge.toNodeId === nodeId) {
			conflicts.add(neighborId);
		}
		if (direction === 'down' && edge.fromNodeId === nodeId && edge.toNodeId === neighborId) {
			conflicts.add(neighborId);
		}
	}

	return {
		inverts: conflicts.size > 0,
		conflicts: [...conflicts]
	};
}

export function formatValueLiteralForClojure(val: unknown): string {
	if (typeof val === 'string') return val;
	if (typeof val === 'number' || typeof val === 'boolean') return String(val);
	if (val === null || val === undefined) return '';
	return JSON.stringify(val);
}

export function parseValueFromDraft(raw: string, typeName: string): unknown {
	const trimmed = raw.trim();
	if (typeName === 'number' || typeName === 'integer') {
		const n = Number(trimmed);
		return Number.isFinite(n) ? (typeName === 'integer' ? Math.trunc(n) : n) : trimmed;
	}
	if (typeName === 'boolean') {
		if (trimmed === 'true') return true;
		if (trimmed === 'false') return false;
		return Boolean(trimmed);
	}
	if (typeName === 'array' || typeName === 'object') {
		try {
			return JSON.parse(trimmed);
		} catch {
			return trimmed;
		}
	}
	return raw;
}

function stripOrDefaultMaps(src: string): string {
	let out = '';
	let i = 0;
	while (i < src.length) {
		const ch = src[i];
		if (ch === '\\') {
			out += src.slice(i, i + 2);
			i += 2;
			continue;
		}
		if (ch === '"') {
			const end = readStringTokenEnd(src, i);
			out += src.slice(i, end);
			i = end;
			continue;
		}
		if (ch === ';') {
			const start = i;
			while (i < src.length && src[i] !== '\n') i += 1;
			out += src.slice(start, i);
			continue;
		}
		if (
			src.startsWith(':or', i) &&
			(i === 0 || /[\s{[(,]/.test(src[i - 1])) &&
			i + 3 < src.length &&
			/[\s,;{}]/.test(src[i + 3])
		) {
			const afterOr = skipWsAndComments(src, i + 3);
			if (src[afterOr] === '{') {
				const balanced = readBalancedForm(src, afterOr);
				if (balanced !== null) {
					out += ' ';
					i = afterOr + balanced.length;
					continue;
				}
			}
		}
		out += ch;
		i += 1;
	}
	return out;
}

export function extractBindingNamesFromPattern(pattern: string): string[] {
	const trimmed = pattern.trim();
	if (!trimmed || trimmed === '_') return [];
	if (!trimmed.startsWith('{') && !trimmed.startsWith('[')) {
		return [trimmed];
	}
	// Strip balanced `:or { ... }` default maps so nested default symbols are not treated as bound names.
	const withoutOr = stripOrDefaultMaps(trimmed);
	const cleaned = withoutOr.replace(/[{}[\],]/g, ' ');
	const out: string[] = [];
	for (const token of cleaned.split(/\s+/)) {
		if (!token || token === '_' || token === '&' || token.startsWith(':')) continue;
		out.push(token);
	}
	return out;
}

function getContainerInternalScopeVars(node: FlowNode): Set<string> {
	const vars = new Set<string>();
	switch (node.detail.kind) {
		case 'split':
			if (node.detail.itemVar && node.detail.itemVar !== '_') vars.add(node.detail.itemVar);
			if (node.detail.indexVar && node.detail.indexVar !== '_') vars.add(node.detail.indexVar);
			break;
		case 'loop':
			for (const b of node.detail.bindings ?? []) {
				for (const name of extractBindingNamesFromPattern(b.pattern)) vars.add(name);
			}
			break;
		case 'try':
			if (node.detail.errorVar && node.detail.errorVar !== '_') vars.add(node.detail.errorVar);
			break;
		case 'waitForSignal':
			if (node.detail.onWaitSignalVar && node.detail.onWaitSignalVar !== '_') {
				vars.add(node.detail.onWaitSignalVar);
			}
			break;
	}
	return vars;
}

export function collectInScopeNamesFromGraph(
	node: FlowNode,
	flowGraph: FlowGraphView | null
): Record<string, true> {
	const names: Record<string, true> = { data: true, variables: true, run: true };
	for (const r of node.reads ?? []) {
		if (r.binding) names[r.binding] = true;
	}
	if (!flowGraph) return names;

	const nodeById = new Map<string, FlowNode>();
	const nodeIndexById = new Map<string, number>();
	flowGraph.nodes.forEach((n, idx) => {
		nodeById.set(n.id, n);
		nodeIndexById.set(n.id, idx);
	});

	for (const n of flowGraph.nodes) {
		if (n.detail.kind === 'start') {
			if (n.detail.dataParam && n.detail.dataParam !== '_') names[n.detail.dataParam] = true;
			if (n.detail.ctxParam && n.detail.ctxParam !== '_') names[n.detail.ctxParam] = true;
			for (const k of n.detail.inputKeys ?? []) names[k] = true;
		}
	}

	const visitedAncestors = new Set<string>();
	let cur: FlowNode | undefined = node;
	while (cur && !visitedAncestors.has(cur.id)) {
		visitedAncestors.add(cur.id);
		const curParentId: string | null = cur.parentId ?? null;
		const curSlot: string | null = cur.slot ?? null;
		const curIdx = nodeIndexById.get(cur.id) ?? flowGraph.nodes.length;

		if (curParentId) {
			const parent = nodeById.get(curParentId);
			if (parent) {
				if (parent.detail.kind === 'split') {
					if (parent.detail.itemVar && parent.detail.itemVar !== '_') {
						names[parent.detail.itemVar] = true;
					}
					if (parent.detail.indexVar && parent.detail.indexVar !== '_') {
						names[parent.detail.indexVar] = true;
					}
				} else if (parent.detail.kind === 'loop') {
					for (const b of parent.detail.bindings ?? []) {
						for (const name of extractBindingNamesFromPattern(b.pattern)) names[name] = true;
					}
				} else if (parent.detail.kind === 'try' && curSlot?.startsWith('catch:')) {
					if (parent.detail.errorVar && parent.detail.errorVar !== '_') {
						names[parent.detail.errorVar] = true;
					}
				} else if (parent.detail.kind === 'waitForSignal' && curSlot === 'on-wait') {
					if (parent.detail.onWaitSignalVar && parent.detail.onWaitSignalVar !== '_') {
						names[parent.detail.onWaitSignalVar] = true;
					}
				}
			}
		}

		const precedingIds = new Set<string>([cur.id]);
		for (let idx = 0; idx < curIdx; idx += 1) {
			const sibling = flowGraph.nodes[idx];
			if ((sibling.parentId ?? null) === curParentId && (sibling.slot ?? null) === curSlot) {
				precedingIds.add(sibling.id);
				const internalVars = getContainerInternalScopeVars(sibling);
				const writeCounts = new Map<string, number>();
				if (internalVars.size > 0) {
					for (const w of sibling.writes ?? []) {
						if (w && w !== '_') {
							writeCounts.set(w, (writeCounts.get(w) ?? 0) + 1);
						}
					}
				}
				for (const w of sibling.writes ?? []) {
					if (!w || w === '_') continue;
					if (internalVars.has(w) && sibling.id !== w && (writeCounts.get(w) ?? 0) <= 1) {
						continue;
					}
					names[w] = true;
				}
			}
		}

		for (const edge of flowGraph.edges ?? []) {
			if (edge.kind === 'join' || edge.from === edge.to) continue;
			if (!precedingIds.has(edge.to)) continue;
			const toNode = nodeById.get(edge.to);
			if (!toNode || toNode.kind === 'Merge') continue;
			const fromNode = nodeById.get(edge.from);
			const fromInSameScope =
				fromNode !== undefined &&
				((fromNode.parentId ?? null) === curParentId || fromNode.id === curParentId);
			if (!fromInSameScope) continue;

			for (const cb of edge.collapsedBindings ?? []) {
				const isBeforeNode =
					node.span.start === 0 || cb.span.start === 0 || cb.span.start < node.span.start;
				if (!isBeforeNode) continue;
				for (const name of extractBindingNamesFromPattern(cb.bindingName)) {
					names[name] = true;
				}
			}
		}

		cur = curParentId ? nodeById.get(curParentId) : undefined;
	}

	for (const k of Object.keys(flowGraph.config.variables ?? {})) {
		names[k] = true;
	}
	return names;
}
