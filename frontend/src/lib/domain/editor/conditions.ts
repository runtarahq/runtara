import type {
	ConditionExpr,
	ConditionRule,
	ExecutionPlan,
	MappingValue,
	RunDetail,
	RunStep
} from '#lib/api/types.js';
import { formatMappingValueWords } from './catalog.js';
import type { AvailableValueScope } from './graph.js';
import {
	clonePlain,
	formatPreviewValue,
	lookupPreviewValue,
	normalizeBuiltinStepId,
	resolveReference,
	walkJsonPath
} from './values.js';

export type ConditionRhsKind = 'none' | 'value' | 'list' | 'similarity';

export interface ConditionOperatorDef {
	op: string;
	label: string;
	shortLabel: string;
	rhsKind: ConditionRhsKind;
}

export const CONDITION_OPERATORS: ConditionOperatorDef[] = [
	{ op: 'eq', label: 'equals', shortLabel: 'is', rhsKind: 'value' },
	{ op: 'neq', label: 'does not equal', shortLabel: 'is not', rhsKind: 'value' },
	{ op: 'gte', label: 'is at least', shortLabel: '≥', rhsKind: 'value' },
	{ op: 'gt', label: 'is greater than', shortLabel: '>', rhsKind: 'value' },
	{ op: 'lte', label: 'is at most', shortLabel: '≤', rhsKind: 'value' },
	{ op: 'lt', label: 'is less than', shortLabel: '<', rhsKind: 'value' },
	{ op: 'contains', label: 'contains', shortLabel: 'contains', rhsKind: 'value' },
	{ op: 'starts_with', label: 'starts with', shortLabel: 'starts with', rhsKind: 'value' },
	{ op: 'exists', label: 'exists', shortLabel: 'exists', rhsKind: 'none' },
	{ op: 'in', label: 'is one of', shortLabel: 'is one of', rhsKind: 'list' },
	{ op: 'similar', label: 'is similar to', shortLabel: 'is similar to', rhsKind: 'similarity' },
	{ op: 'is_true', label: 'is true', shortLabel: 'is true', rhsKind: 'none' }
];

export interface ConditionEvalContext {
	plan: ExecutionPlan;
	scope?: AvailableValueScope;
	previewSteps?: RunStep[];
	runDetail?: RunDetail | null;
	values?: Record<string, unknown>;
	stepNames?: Record<string, string>;
}

export interface ConditionEvalResult {
	matched: boolean;
	explanation: string;
}

let ruleCounter = 0;
function nextRuleId(): string {
	ruleCounter += 1;
	return `rule_${ruleCounter}`;
}

export function normalizeConditionOp(op: string): string {
	switch (op) {
		case '==':
		case 'is':
			return 'eq';
		case '!=':
		case 'ne':
		case 'is_not':
			return 'neq';
		case '>=':
			return 'gte';
		case '>':
			return 'gt';
		case '<=':
			return 'lte';
		case '<':
			return 'lt';
		case 'startsWith':
			return 'starts_with';
		case 'is_one_of':
			return 'in';
		case 'similar_to':
		case 'is_similar_to':
			return 'similar';
		case 'is_defined':
		case 'isDefined':
			return 'exists';
		default:
			return op || 'eq';
	}
}

export function getOperatorMeta(op: string): ConditionOperatorDef {
	const norm = normalizeConditionOp(op);
	return (
		CONDITION_OPERATORS.find((o) => o.op === norm) ?? {
			op: norm,
			label: norm,
			shortLabel: norm,
			rhsKind: 'value'
		}
	);
}

export function isConditionGroup(item: ConditionRule | ConditionExpr): item is ConditionExpr {
	return 'logic' in item && Array.isArray(item.rules);
}

export function createConditionRule(partial?: Partial<ConditionRule>): ConditionRule {
	return {
		id: partial?.id ?? nextRuleId(),
		fact: partial?.fact ?? { type: 'reference', stepId: '__input', path: '' },
		op: partial?.op ? normalizeConditionOp(partial.op) : 'eq',
		value: partial?.value
	};
}

export function createConditionGroup(
	logic: 'and' | 'or' = 'and',
	rules: (ConditionRule | ConditionExpr)[] = [createConditionRule()]
): ConditionExpr {
	return { logic, rules };
}

export function isBareBooleanRule(rule: ConditionRule, scope?: AvailableValueScope): boolean {
	const op = normalizeConditionOp(rule.op);
	if (op === 'is_true') return true;
	if (op !== 'eq') return false;
	if (!rule.value || rule.value.type !== 'immediate' || typeof rule.value.value !== 'boolean') {
		return false;
	}
	const fact = rule.fact;
	if (!fact || fact.type !== 'reference') return false;
	if (!scope) return false;
	const norm = normalizeBuiltinStepId(fact.stepId);
	const entry = scope.entries.find(
		(e) => normalizeBuiltinStepId(e.stepId) === norm && e.path === fact.path
	);
	return entry?.type === 'boolean';
}

function normalizeRule(r: ConditionRule): ConditionRule {
	const op = normalizeConditionOp(r.op);
	return {
		id: r.id ?? nextRuleId(),
		...(r.fact ? { fact: clonePlain(r.fact) } : {}),
		op,
		...(r.value !== undefined ? { value: clonePlain(r.value) } : {})
	};
}

export function normalizeConditionExpr(expr?: ConditionExpr): ConditionExpr {
	if (!expr) return createConditionGroup('and', []);
	return {
		logic: expr.logic === 'or' ? 'or' : 'and',
		...(expr.not ? { not: true } : {}),
		rules: (expr.rules ?? []).map((item) =>
			isConditionGroup(item) ? normalizeConditionExpr(item) : normalizeRule(item)
		)
	};
}

function serializeRule(r: ConditionRule): ConditionRule {
	const op = normalizeConditionOp(r.op);
	if (op === 'is_true') {
		return {
			...(r.fact ? { fact: clonePlain(r.fact) } : {}),
			op: 'eq',
			value: { type: 'immediate', value: true }
		};
	}
	if (op === 'exists') {
		return {
			...(r.fact ? { fact: clonePlain(r.fact) } : {}),
			op: 'exists'
		};
	}
	return {
		...(r.fact ? { fact: clonePlain(r.fact) } : {}),
		op,
		...(r.value !== undefined ? { value: clonePlain(r.value) } : {})
	};
}

export function serializeConditionExpr(expr?: ConditionExpr): ConditionExpr | undefined {
	if (!expr || !expr.rules || expr.rules.length === 0) return undefined;
	const rules = expr.rules
		.map((item) => (isConditionGroup(item) ? serializeConditionExpr(item) : serializeRule(item)))
		.filter((item): item is ConditionRule | ConditionExpr => Boolean(item));
	if (rules.length === 0) return undefined;
	return {
		logic: expr.logic === 'or' ? 'or' : 'and',
		...(expr.not ? { not: true } : {}),
		rules
	};
}

function factLabel(fact: MappingValue | undefined, stepNames?: Record<string, string>): string {
	if (!fact) return 'value';
	if (fact.type === 'reference') {
		if (!fact.path) return 'value';
		const parts = fact.path.split('.');
		return parts[parts.length - 1] || fact.path;
	}
	return formatMappingValueWords(fact, stepNames) || 'value';
}

function unknownToString(v: unknown): string {
	if (typeof v === 'string') return v;
	if (typeof v === 'number' || typeof v === 'boolean') return String(v);
	if (v === null || v === undefined) return '';
	return JSON.stringify(v);
}

export function parseSimilarityValue(v?: MappingValue): { text: string; threshold: number } {
	if (
		v?.type === 'immediate' &&
		v.value &&
		typeof v.value === 'object' &&
		!Array.isArray(v.value)
	) {
		const obj = v.value as { value?: unknown; text?: unknown; threshold?: unknown };
		return {
			text: unknownToString(obj.value ?? obj.text ?? ''),
			threshold: typeof obj.threshold === 'number' ? obj.threshold : 0.7
		};
	}
	if (v?.type === 'immediate') {
		return { text: unknownToString(v.value ?? ''), threshold: 0.7 };
	}
	return { text: '', threshold: 0.7 };
}

export function parseListValue(v?: MappingValue): unknown[] {
	if (!v) return [];
	if (v.type === 'immediate') {
		if (Array.isArray(v.value)) return v.value;
		if (typeof v.value === 'string') {
			return v.value
				.split(',')
				.map((s) => s.trim())
				.filter(Boolean);
		}
		if (v.value !== undefined && v.value !== null) return [v.value];
	}
	return [];
}

export function formatConditionRuleWords(
	rule: ConditionRule,
	stepNames?: Record<string, string>,
	scope?: AvailableValueScope
): string {
	const lhs = factLabel(rule.fact, stepNames);
	const op = normalizeConditionOp(rule.op);
	if (op === 'is_true' || isBareBooleanRule(rule, scope)) {
		const boolVal =
			op === 'is_true' ? true : rule.value?.type === 'immediate' ? Boolean(rule.value.value) : true;
		return `${lhs} ${boolVal ? 'is true' : 'is false'}`;
	}
	const meta = getOperatorMeta(op);
	if (meta.rhsKind === 'none') {
		return `${lhs} ${meta.label}`;
	}
	if (meta.rhsKind === 'list') {
		const list = parseListValue(rule.value);
		return `${lhs} ${meta.label} ${list.join(', ') || '…'}`;
	}
	if (meta.rhsKind === 'similarity') {
		const { text, threshold } = parseSimilarityValue(rule.value);
		return `${lhs} ${meta.label} "${text}" (${Math.round(threshold * 100)}%)`;
	}
	const rhs = formatMappingValueWords(rule.value, stepNames) || '…';
	return `${lhs} ${meta.label} ${rhs}`;
}

export function formatConditionExprWords(
	expr?: ConditionExpr,
	stepNames?: Record<string, string>,
	scope?: AvailableValueScope
): string {
	if (!expr || !expr.rules || expr.rules.length === 0) return 'No rules set';
	const joiner = expr.logic === 'or' ? ' OR ' : ' AND ';
	const parts = expr.rules.map((item) => {
		if (isConditionGroup(item)) {
			const inner = formatConditionExprWords(item, stepNames, scope);
			return `(${inner})`;
		}
		return formatConditionRuleWords(item, stepNames, scope);
	});
	const body = parts.join(joiner);
	return expr.not ? `NOT (${body})` : body;
}

const CURRENCY_NUMBER_RE = /^(?:[+-]\s*[€$£]?|[€$£]\s*[+-]?)?\s*[\d,.]+$/;

function toFiniteNumber(v: unknown): number | null {
	if (typeof v === 'number') return Number.isFinite(v) ? v : null;
	if (typeof v === 'string') {
		const trimmed = v.trim();
		if (!trimmed || !CURRENCY_NUMBER_RE.test(trimmed)) return null;
		const cleaned = trimmed.replace(/[€$£,\s]/g, '');
		if (/^[+-]?(?:\d+(?:\.\d+)?|\.\d+)$/.test(cleaned)) {
			const n = Number(cleaned);
			return Number.isFinite(n) ? n : null;
		}
	}
	return null;
}

function valuesEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	const na = toFiniteNumber(a);
	const nb = toFiniteNumber(b);
	if (na !== null && nb !== null) return na === nb;
	if (typeof a === 'boolean' || typeof b === 'boolean') {
		return String(a).toLowerCase() === String(b).toLowerCase();
	}
	if (a !== null && a !== undefined && b !== null && b !== undefined) {
		return unknownToString(a).trim() === unknownToString(b).trim();
	}
	return false;
}

function computeSimilarity(aStr: string, bStr: string): number {
	const a = aStr.trim().toLowerCase();
	const b = bStr.trim().toLowerCase();
	if (!a && !b) return 1;
	if (!a || !b) return 0;
	if (a === b) return 1;

	const tokensA = new Set(a.split(/\s+/).filter(Boolean));
	const tokensB = new Set(b.split(/\s+/).filter(Boolean));
	let tokenInter = 0;
	for (const t of tokensA) {
		if (tokensB.has(t)) tokenInter += 1;
	}
	const tokenUnion = tokensA.size + tokensB.size - tokenInter;
	const jaccard = tokenUnion > 0 ? tokenInter / tokenUnion : 0;

	const bigrams = (s: string) => {
		const set: string[] = [];
		for (let i = 0; i < s.length - 1; i++) set.push(s.slice(i, i + 2));
		return set;
	};
	const bgA = bigrams(a);
	const bgB = bigrams(b);
	if (bgA.length === 0 || bgB.length === 0) return jaccard;
	const poolB = [...bgB];
	let bgMatches = 0;
	for (const bg of bgA) {
		const idx = poolB.indexOf(bg);
		if (idx !== -1) {
			bgMatches += 1;
			poolB.splice(idx, 1);
		}
	}
	const dice = (2 * bgMatches) / (bgA.length + bgB.length);
	return Math.max(jaccard, dice);
}

function fmtEvalVal(v: unknown): string {
	if (v === undefined || v === null) return 'missing';
	if (typeof v === 'string') return v === '' ? '""' : v;
	if (typeof v === 'number' || typeof v === 'boolean') return String(v);
	return formatPreviewValue(v);
}

function resolveRuleFact(
	fact: MappingValue | undefined,
	ctx: ConditionEvalContext
): { found: boolean; value: unknown } {
	if (!fact) return { found: false, value: undefined };
	if (fact.type === 'reference') {
		if (ctx.values && fact.path) {
			if (fact.path in ctx.values) {
				return { found: ctx.values[fact.path] !== undefined, value: ctx.values[fact.path] };
			}
			const walked = walkJsonPath(ctx.values, fact.path);
			if (walked.found) return walked;
		}
		if (ctx.scope || ctx.previewSteps || ctx.runDetail) {
			const res = resolveReference(fact, ctx);
			if (res.previewValue !== undefined && res.previewValue !== null) {
				return { found: true, value: res.previewValue };
			}
		}
		if (fact.default !== undefined) {
			return { found: true, value: fact.default };
		}
		return { found: false, value: undefined };
	}
	return lookupPreviewValue(fact, ctx);
}

function evaluateRule(
	rule: ConditionRule,
	ctx: ConditionEvalContext
): { matched: boolean; clause: string } {
	const op = normalizeConditionOp(rule.op);
	const meta = getOperatorMeta(op);
	const name = factLabel(rule.fact, ctx.stepNames);
	const lhsRes = resolveRuleFact(rule.fact, ctx);
	const lhs = lhsRes.value;
	const lhsMissing = !lhsRes.found || lhs === undefined || lhs === null;

	if (op === 'exists') {
		const matched = !lhsMissing && !(typeof lhs === 'string' && lhs === '');
		return {
			matched,
			clause: matched ? `${name} is ${fmtEvalVal(lhs)}` : `${name} is missing`
		};
	}

	if (op === 'is_true') {
		const matched = lhs === true || unknownToString(lhs).toLowerCase() === 'true';
		return {
			matched,
			clause: matched ? `${name} is true` : `${name} is ${fmtEvalVal(lhs)}, not true`
		};
	}

	if (op === 'in') {
		const list = parseListValue(rule.value);
		const matched = !lhsMissing && list.some((item) => valuesEqual(lhs, item));
		const listStr = list.join(', ');
		return {
			matched,
			clause: matched
				? `${name} is ${fmtEvalVal(lhs)}, one of ${listStr}`
				: `${name} is ${fmtEvalVal(lhs)}, not one of ${listStr}`
		};
	}

	if (op === 'similar') {
		const { text, threshold } = parseSimilarityValue(rule.value);
		const score = lhsMissing ? 0 : computeSimilarity(unknownToString(lhs), text);
		const matched = !lhsMissing && score >= threshold;
		const pct = Math.round(score * 100);
		const reqPct = Math.round(threshold * 100);
		return {
			matched,
			clause: matched
				? `${name} is ${fmtEvalVal(lhs)} (${pct}% match), at least ${reqPct}%`
				: `${name} is ${fmtEvalVal(lhs)} (${pct}% match), below ${reqPct}%`
		};
	}

	const rhsRes = rule.value
		? lookupPreviewValue(rule.value, ctx)
		: { found: false, value: undefined };
	const rhs = rhsRes.value;

	let matched = false;
	switch (op) {
		case 'eq':
			matched = !lhsMissing && valuesEqual(lhs, rhs);
			break;
		case 'neq':
			matched = lhsMissing ? rhs !== undefined && rhs !== null : !valuesEqual(lhs, rhs);
			break;
		case 'gt':
		case 'gte':
		case 'lt':
		case 'lte': {
			if (!lhsMissing && rhs !== undefined && rhs !== null) {
				const na = toFiniteNumber(lhs);
				const nb = toFiniteNumber(rhs);
				if (na !== null && nb !== null) {
					if (op === 'gt') matched = na > nb;
					else if (op === 'gte') matched = na >= nb;
					else if (op === 'lt') matched = na < nb;
					else matched = na <= nb;
				}
			}
			break;
		}
		case 'contains': {
			if (!lhsMissing && rhs !== undefined && rhs !== null) {
				if (Array.isArray(lhs)) {
					matched = lhs.some((it) => valuesEqual(it, rhs));
				} else {
					matched = unknownToString(lhs).toLowerCase().includes(unknownToString(rhs).toLowerCase());
				}
			}
			break;
		}
		case 'starts_with': {
			if (!lhsMissing && rhs !== undefined && rhs !== null) {
				matched = unknownToString(lhs).toLowerCase().startsWith(unknownToString(rhs).toLowerCase());
			}
			break;
		}
		default:
			matched = !lhsMissing && valuesEqual(lhs, rhs);
	}

	const rhsText = fmtEvalVal(rhs);
	let phrase: string;
	if (op === 'eq') {
		phrase = matched ? `equals ${rhsText}` : `does not equal ${rhsText}`;
	} else if (op === 'neq') {
		phrase = matched ? `does not equal ${rhsText}` : `equals ${rhsText}`;
	} else if (op === 'contains') {
		phrase = matched ? `contains ${rhsText}` : `does not contain ${rhsText}`;
	} else if (op === 'starts_with') {
		phrase = matched ? `starts with ${rhsText}` : `does not start with ${rhsText}`;
	} else {
		const stripped = meta.label.replace(/^is /, '');
		phrase = matched ? `${stripped} ${rhsText}` : `not ${stripped} ${rhsText}`;
	}
	const clause = `${name} is ${fmtEvalVal(lhs)}, ${phrase}`;
	return { matched, clause };
}

function evaluateGroup(
	expr: ConditionExpr,
	ctx: ConditionEvalContext
): { matched: boolean; clause: string } {
	const items = expr.rules ?? [];
	if (items.length === 0) {
		const matched = !expr.not;
		return { matched, clause: 'No rules set' };
	}

	const results = items.map((item) =>
		isConditionGroup(item) ? evaluateGroup(item, ctx) : evaluateRule(item, ctx)
	);
	const baseMatched =
		expr.logic === 'or' ? results.some((r) => r.matched) : results.every((r) => r.matched);

	const innerClause = results.map((r) => r.clause).join('; ');
	if (expr.not) {
		return {
			matched: !baseMatched,
			clause: `NOT (${innerClause})`
		};
	}
	return {
		matched: baseMatched,
		clause: innerClause
	};
}

export function evaluateCondition(
	expr: ConditionExpr | undefined,
	ctx: ConditionEvalContext
): ConditionEvalResult {
	if (!expr || !expr.rules || expr.rules.length === 0) {
		return {
			matched: !expr?.not,
			explanation: `No rules set → ${expr?.not ? 'No' : 'Yes'}`
		};
	}
	const res = evaluateGroup(expr, ctx);
	return {
		matched: res.matched,
		explanation: `${res.clause} → ${res.matched ? 'Yes' : 'No'}`
	};
}
