// The canvas's own words (spec 15, "Three sources", rule 2): a step's settings put into words by
// a fixed rule per field. Never code: an expression that is not a plain literal or a simple
// comparison is named for what it is ("a condition holds"), not quoted.
import { agentName, capabilityInfo } from '../catalog';
import type { FlowEdge, FlowGraphView, FlowNode } from '../types';
import {
	branchWords,
	durationWords,
	kindWords,
	returnsWords,
	sentenceCase,
	stepName,
	THROWAWAY_BINDING
} from '../words';

const BRANCH_KINDS = new Set(['If', 'Cond', 'Case']);

/** A literal string `"…"` without its quotes, else null. */
export function stringLiteral(expr: string | undefined | null): string | null {
	const m = /^"((?:[^"\\]|\\.)*)"$/s.exec((expr ?? '').trim());
	return m ? m[1].replace(/\\(.)/g, '$1') : null;
}

/** A plain value in words: `"pro"` → pro, `:pro` → pro, `1000` → 1000, `(:amount data)` → amount. */
export function valueWords(expr: string | undefined | null): string | null {
	const v = (expr ?? '').trim();
	if (!v) return null;
	const str = stringLiteral(v);
	if (str !== null) return str;
	if (/^:[\w.*+!?<>=/-]+$/.test(v)) return v.slice(1);
	if (/^-?\d+(\.\d+)?$/.test(v)) return v;
	if (v === 'true' || v === 'false') return v === 'true' ? 'yes' : 'no';
	if (v === 'nil') return 'nothing';
	// (:field x) or (get x :field) reads one field.
	const kw = /^\(:([\w.*+!?<>=-]+)\s+[\w.*+!?<>=-]+\)$/.exec(v);
	if (kw) return kw[1];
	const get = /^\(get\s+[\w.*+!?<>=-]+\s+:([\w.*+!?<>=-]+)\)$/.exec(v);
	if (get) return get[1];
	// A bare name the author wrote (a let binding, a loop variable).
	if (/^[a-zA-Z_][\w.*+!?<>=-]*$/.test(v)) return v;
	return null;
}

const COMPARISONS: Record<string, string> = {
	'=': 'is',
	'==': 'is',
	'not=': 'is not',
	'>': 'is more than',
	'>=': 'is at least',
	'<': 'is less than',
	'<=': 'is at most'
};

/** Split a form's top-level items: `(= (:a x) "b")` → ['=', '(:a x)', '"b"']. */
function formItems(expr: string): string[] | null {
	const v = expr.trim();
	if (!v.startsWith('(') || !v.endsWith(')')) return null;
	const inner = v.slice(1, -1);
	const items: string[] = [];
	let depth = 0;
	let cur = '';
	let inStr = false;
	for (let i = 0; i < inner.length; i++) {
		const ch = inner[i];
		if (inStr) {
			cur += ch;
			if (ch === '\\' && i + 1 < inner.length) {
				cur += inner[++i];
			} else if (ch === '"') {
				inStr = false;
			}
			continue;
		}
		if (ch === '"') {
			inStr = true;
			cur += ch;
		} else if ('([{'.includes(ch)) {
			depth++;
			cur += ch;
		} else if (')]}'.includes(ch)) {
			depth--;
			cur += ch;
		} else if (/\s|,/.test(ch) && depth === 0) {
			if (cur) items.push(cur);
			cur = '';
		} else {
			cur += ch;
		}
	}
	if (cur) items.push(cur);
	return depth === 0 && !inStr ? items : null;
}

/**
 * A condition in words when it is a simple comparison or a yes/no value ("amount is at least
 * 1000", "low-stock is true"); null when it is anything else.
 */
export function conditionWords(expr: string | undefined | null): string | null {
	const v = (expr ?? '').trim();
	if (!v) return null;
	if (/^[a-zA-Z_][\w.*+!?<>=-]*$/.test(v) && v !== 'true' && v !== 'false' && v !== 'nil') {
		return `${v} is true`;
	}
	const items = formItems(v);
	if (!items) return null;
	if (items.length === 2 && items[0] === 'not') {
		const subject = valueWords(items[1]);
		return subject ? `${subject} is false` : null;
	}
	if (items.length !== 3) return null;
	const verb = COMPARISONS[items[0]];
	if (!verb) return null;
	const left = valueWords(items[1]);
	const right = valueWords(items[2]);
	if (!left || !right) return null;
	return `${left} ${verb} ${right}`;
}

/** "when amount is at least 1000", or "when a condition holds" for anything not simple. */
export function whenWords(expr: string | undefined | null): string {
	return `when ${conditionWords(expr) ?? 'a condition holds'}`;
}

/** A catch column: "If it fails", "If it fails · when category is transient". */
export function catchWords(condExpr: string | undefined, isElse: boolean, others: number): string {
	if (isElse) return others > 0 ? 'If it fails · otherwise' : 'If it fails';
	return `If it fails · ${whenWords(condExpr)}`;
}

/** The pill on a way out of a Yes / no, Paths with conditions or Route by value step. */
export function branchPillWords(edge: FlowEdge, from: FlowNode | undefined): string | undefined {
	if (!from || !BRANCH_KINDS.has(from.kind)) return edge.label;
	const slot = edge.insertAnchor?.kind === 'intoSlot' ? edge.insertAnchor.slot : undefined;
	const raw = (edge.label ?? '').trim();
	if (from.kind === 'If') {
		if (slot === 'then') return 'Yes';
		if (slot === 'else') return 'No';
		return raw ? branchWords(raw) : undefined;
	}
	if (slot === 'else' || raw === 'else' || raw === ':else' || raw === 'default') {
		return 'Otherwise';
	}
	const idx = slot?.startsWith('arm:') ? Number(slot.slice(4)) : NaN;
	if (from.kind === 'Cond') {
		const test =
			from.detail.kind === 'cond' && Number.isFinite(idx)
				? (from.detail.arms?.[idx]?.testExpr ?? raw)
				: raw;
		const n = Number.isFinite(idx) ? `${idx + 1} · ` : '';
		return `${n}${whenWords(test)}`;
	}
	// Case: the value it routes on.
	const match =
		from.detail.kind === 'case' && Number.isFinite(idx) ? from.detail.arms?.[idx]?.matchValue : raw;
	if (typeof match === 'string') return valueWords(match) ?? match;
	if (match === null || match === undefined)
		return raw ? (valueWords(raw) ?? 'a value') : undefined;
	return typeof match === 'number' || typeof match === 'boolean' ? String(match) : 'a value';
}

const LEVEL_WORDS: Record<string, string> = {
	debug: 'Debug',
	info: 'Info',
	warning: 'Warning',
	warn: 'Warning',
	error: 'Error'
};

function shortText(text: string, max = 60): string {
	const flat = text.replace(/\s+/g, ' ').trim();
	return flat.length > max ? `${flat.slice(0, max - 1)}…` : flat;
}

function listWords(names: readonly string[], max = 3): string {
	const shown = names.slice(0, max).join(', ');
	return names.length > max ? `${shown} +${names.length - max}` : shown;
}

function timeWords(raw: string | undefined): string | null {
	if (!raw) return null;
	const n = Number(raw.trim());
	return Number.isFinite(n) ? durationWords(n) : null;
}

/** A Split's collection: `(:items data)` → "items", a name as written, else null. */
function collectionWords(expr: string): string | null {
	return valueWords(expr);
}

/**
 * The name on a card: what the author wrote, else the id in words; a Yes / no step named only
 * by the projection ("If low-stock") and a Finish labelled "Output" read by their kind.
 */
export function cardName(node: FlowNode): string {
	const label = node.label?.trim() ?? '';
	if (node.kind === 'Finish') {
		return !label || label === node.id || /^(output|finish|done)$/i.test(label)
			? 'Done'
			: stepName(node);
	}
	if (node.kind === 'Start') return 'Starts';
	if (node.kind === 'If' && node.detail.kind === 'if') {
		if (!label || label === node.id || label === `If ${node.detail.condExpr}`) {
			return kindWords('If');
		}
	}
	if (node.kind === 'Parallel' && (!label || label === node.id || /^parallel/i.test(label))) {
		return kindWords('Parallel');
	}
	if (node.named === false) return kindWords(node.kind);
	// A binding kept only for the code (`res`, `sig`, `delay-1`): name the step by what it does.
	// A plain value keeps its name: there the name is the point.
	if (node.kind !== 'Binding' && (!label || label === node.id) && THROWAWAY_BINDING.test(node.id)) {
		if (node.detail.kind === 'agent' && node.detail.capabilityId) {
			return actionName(node.detail.agentId, node.detail.capabilityId);
		}
		return kindWords(node.kind);
	}
	// Before runtara 16 the projection did not say `named`; its made-up ids were `<kind>:<n>` or `<kind>-<n>`.
	if (node.named === undefined && LEGACY_SYNTHETIC_ID.test(node.id) && label === node.id) {
		return kindWords(node.kind);
	}
	return stepName(node);
}

/**
 * An action by the catalog's name for it (SYN-975), once its schema is loaded; until then its id
 * in words.
 */
function actionName(agentId: string, capabilityId: string): string {
	return capabilityInfo(agentId, capabilityId)?.displayName?.trim() || sentenceCase(capabilityId);
}

const LEGACY_SYNTHETIC_ID =
	/^(if|cond|case|try|parallel|split|while|merge|call|fail|bind)[:_-]\d+$/;

/** The settings line on a card, by a fixed rule per kind (spec 15, rule 2). */
export function cardSettings(node: FlowNode): string {
	const d = node.detail;
	switch (d.kind) {
		case 'agent': {
			const parts = [
				agentName(d.agentId) || sentenceCase(d.agentId),
				d.capabilityId ? actionName(d.agentId, d.capabilityId) : ''
			].filter(Boolean);
			return parts.join(' · ') || kindWords(node.kind);
		}
		case 'embedWorkflow':
			return d.childVersion && d.childVersion !== 'latest'
				? `Runs another workflow · version ${d.childVersion}`
				: 'Runs another workflow · latest version';
		case 'delay': {
			const t = timeWords(d.durationMs);
			return t ? `Waits ${t}` : 'Waits for a while';
		}
		case 'waitForSignal': {
			const fields = Object.keys(d.responseSchema ?? {});
			const what = fields.length ? `Waits for ${listWords(fields)}` : 'Waits for a signal';
			const t = timeWords(d.timeoutMs);
			return t ? `${what} · up to ${t}` : what;
		}
		case 'waitForInstances': {
			const what = d.mode === 'any' ? 'Waits for the first run' : 'Waits for all runs';
			const t = timeWords(d.deadlineMs);
			return t ? `${what} · up to ${t}` : what;
		}
		case 'setState': {
			const keys = Object.keys(d.values ?? {});
			return keys.length ? `Remembers ${listWords(keys)}` : kindWords(node.kind);
		}
		case 'getState':
			return 'Reads remembered values';
		case 'log': {
			const level = LEVEL_WORDS[d.level] ?? sentenceCase(d.level);
			const msg = stringLiteral(d.message);
			return msg !== null ? `${level} · ${shortText(msg)}` : `${level} · Writes to the log`;
		}
		case 'error': {
			const code = stringLiteral(d.code) ?? (/^[\w.:-]+$/.test(d.code) ? d.code : null);
			const msg = stringLiteral(d.message);
			return [code, msg !== null ? shortText(msg) : null].filter(Boolean).join(' · ') || 'Stops';
		}
		case 'if':
			return conditionWords(d.condExpr) ?? 'When a condition holds';
		case 'cond': {
			const n = d.arms?.length ?? 0;
			const base = `${n} ${n === 1 ? 'condition' : 'conditions'}`;
			return d.hasElse ? `${base} · otherwise` : base;
		}
		case 'case': {
			const by = valueWords(d.scrutineeExpr);
			return by ? `By ${by}` : 'By a value';
		}
		case 'parallel': {
			const n = d.branches?.length ?? 0;
			return `${n} ${n === 1 ? 'branch' : 'branches'}`;
		}
		case 'split': {
			const of = collectionWords(d.collectionExpr);
			const base = of ? `Each item of ${of}` : 'Each item of a list';
			const par = d.parallelism ? Number(d.parallelism) : NaN;
			return Number.isFinite(par) && par > 1 ? `${base} · ${par} at once` : base;
		}
		case 'loop': {
			// A loop's condition lives in its body; what it carries round is what names it.
			const carried = (d.bindings ?? [])
				.map((b) => b.pattern.trim())
				.filter((p) => p && p !== '_' && /^[\w?!*-]+$/.test(p));
			return carried.length ? `Repeats, carrying ${carried.join(', ')}` : 'Repeats';
		}
		case 'try':
			return kindWords('Try');
		case 'binding': {
			const lit = stringLiteral(d.exprSource) ?? valueWords(d.exprSource);
			if (lit !== null && !/[()[\]{}]/.test(d.exprSource) && lit !== node.label) return lit;
			const from = readsWords(node);
			return from ? `From ${from}` : kindWords('Binding');
		}
		case 'start':
		case 'finish':
		case 'merge':
		default:
			return kindWords(node.kind);
	}
}

/** The fields a step reads, in words: "qty, unitPrice". */
function readsWords(node: FlowNode): string | null {
	const names: string[] = [];
	for (const r of node.reads ?? []) {
		const name = r.path?.length ? r.path[r.path.length - 1] : r.binding;
		if (name && !names.includes(name)) names.push(name);
	}
	return names.length ? listWords(names) : null;
}

/** Top-level keys of a map literal `{:sku … :status …}`; null when the text is not a map. */
export function mapLiteralKeys(expr: string | undefined | null): string[] | null {
	const v = (expr ?? '').trim();
	if (!v.startsWith('{') || !v.endsWith('}')) return null;
	const items = formItems(`(${v.slice(1, -1)})`);
	if (!items) return null;
	const keys: string[] = [];
	for (let i = 0; i < items.length; i += 2) {
		const k = items[i];
		const word = stringLiteral(k) ?? (k.startsWith(':') ? k.slice(1) : k);
		if (word) keys.push(word);
	}
	return keys;
}

/** "returns sku, status", "returns nothing", or "returns a value" for a computed result. */
export function finishReturnsWords(node: FlowNode, outputs?: readonly string[]): string {
	const expr = node.detail.kind === 'finish' ? node.detail.returnExpr?.trim() : undefined;
	const keys = mapLiteralKeys(expr);
	if (keys) return returnsWords(keys);
	if (!expr || expr === 'nil') {
		return outputs?.length ? returnsWords(outputs) : returnsWords([]);
	}
	const lit = valueWords(expr);
	return lit && !/^[a-zA-Z_]/.test(expr) ? `returns ${lit}` : 'returns a value';
}

/** "returns orderId, notified, reason", or "returns a value" for a pure slot return expression. */
export function slotReturnWords(exprSource: string | undefined | null): string {
	const expr = (exprSource ?? '').trim();
	const keys = mapLiteralKeys(expr);
	if (keys) return returnsWords(keys);
	if (!expr || expr === 'nil') return returnsWords([]);
	const lit = valueWords(expr);
	return lit && !/^[a-zA-Z_]/.test(expr) ? `returns ${lit}` : 'returns a value';
}

/** "with sku, qty, unitPrice" from the workflow's inputs; empty when it takes none. */
export function startsWithWords(inputs: readonly string[] | undefined): string {
	return inputs?.length ? `with ${listWords(inputs)}` : '';
}

/** The workflow's declared input names, as the projection lists them. */
export function workflowInputNames(view: Pick<FlowGraphView, 'config'>): string[] {
	return Object.keys(view.config?.inputs ?? {});
}

/** The workflow's declared output names. */
export function workflowOutputNames(view: Pick<FlowGraphView, 'config'>): string[] {
	return Object.keys(view.config?.outputs ?? {});
}
