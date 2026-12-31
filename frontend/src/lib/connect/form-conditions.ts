// A connection form's conditions (formDefinition `conditions.visible` / `conditions.required`),
// read against the values typed so far. Shared by Connect and by editing a connection.
//
// Evaluates the backend `ConditionExpression` AST (`crates/runtara-dsl/src/condition_eval.rs`
// & `schema_types.rs`) with a safe legacy fallback for old lowercase mock fixtures.
import type {
	ConditionExpression,
	ConditionMappingValue,
	FormConditionExpr,
	LegacyFormConditionExpr
} from '#lib/api/types.js';

/** A string, number or yes/no as text; anything else (nothing, a list, an object) as ''. */
export function primitiveStr(v: unknown): string {
	if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') return String(v);
	return '';
}

/** A typed value as text: '' when there is none. */
export const strVal = primitiveStr;

class ConditionEvalError extends Error {}

const STRICT_FLOAT_RE = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/;

function isPlainObject(v: unknown): v is Record<string, unknown> {
	return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function parseStrictFloat(text: string): number | null {
	if (!STRICT_FLOAT_RE.test(text)) return null;
	const n = Number(text);
	return Number.isFinite(n) ? n : null;
}

function valueByPath(context: unknown, path: string): unknown {
	if (!path) return null;
	let cursor: unknown = context;
	for (const segment of path.split('.')) {
		if (!isPlainObject(cursor)) return null;
		if (!Object.prototype.hasOwnProperty.call(cursor, segment)) return null;
		cursor = cursor[segment];
		if (cursor === undefined) return null;
	}
	return cursor;
}

function resolveMappingValue(node: Record<string, unknown>): (ctx: unknown) => unknown {
	return (context: unknown) => {
		const valueType = node.valueType;
		if (valueType === 'immediate') {
			return Object.prototype.hasOwnProperty.call(node, 'value') && node.value !== undefined
				? node.value
				: null;
		}
		if (valueType === 'reference') {
			const path = typeof node.value === 'string' ? node.value : '';
			const resolved = valueByPath(context, path);
			if (resolved === null || resolved === undefined) {
				return Object.prototype.hasOwnProperty.call(node, 'default') && node.default !== undefined
					? node.default
					: null;
			}
			return resolved;
		}
		throw new ConditionEvalError('Unsupported valueType');
	};
}

function isTruthy(v: unknown): boolean {
	if (v === null || v === undefined) return false;
	if (typeof v === 'boolean') return v;
	if (typeof v === 'number') return Number.isFinite(v) && v !== 0;
	if (typeof v === 'string') return v.length > 0;
	if (Array.isArray(v)) return v.length > 0;
	if (isPlainObject(v)) return Object.keys(v).length > 0;
	return false;
}

function valuesEqual(left: unknown, right: unknown): boolean {
	if ((left === null || left === undefined) && (right === null || right === undefined)) {
		return true;
	}
	if (typeof left === 'boolean' && typeof right === 'boolean') {
		return left === right;
	}
	if (typeof left === 'number' && typeof right === 'number') {
		return (
			Number.isFinite(left) && Number.isFinite(right) && Math.abs(left - right) < Number.EPSILON
		);
	}
	if (typeof left === 'string' && typeof right === 'string') {
		return left === right;
	}
	if (Array.isArray(left) && Array.isArray(right)) {
		return left.length === right.length && left.every((item, i) => valuesEqual(item, right[i]));
	}
	if (isPlainObject(left) && isPlainObject(right)) {
		const leftKeys = Object.keys(left);
		const rightKeys = Object.keys(right);
		return (
			leftKeys.length === rightKeys.length &&
			leftKeys.every(
				(k) => Object.prototype.hasOwnProperty.call(right, k) && valuesEqual(left[k], right[k])
			)
		);
	}
	if (typeof left === 'string' && typeof right === 'number') {
		const parsed = parseStrictFloat(left);
		return parsed !== null && Number.isFinite(right) && Math.abs(parsed - right) < Number.EPSILON;
	}
	if (typeof left === 'number' && typeof right === 'string') {
		const parsed = parseStrictFloat(right);
		return parsed !== null && Number.isFinite(left) && Math.abs(parsed - left) < Number.EPSILON;
	}
	return false;
}

function toNumber(v: unknown): number | null {
	if (typeof v === 'number') return Number.isFinite(v) ? v : null;
	if (typeof v === 'string') return parseStrictFloat(v);
	if (typeof v === 'boolean') return v ? 1 : 0;
	return null;
}

function compareStringsByCodePoint(left: string, right: string): -1 | 0 | 1 {
	const leftIter = left[Symbol.iterator]();
	const rightIter = right[Symbol.iterator]();
	for (;;) {
		const a = leftIter.next();
		const b = rightIter.next();
		if (a.done && b.done) return 0;
		if (a.done) return -1;
		if (b.done) return 1;
		const cpA = a.value.codePointAt(0)!;
		const cpB = b.value.codePointAt(0)!;
		if (cpA < cpB) return -1;
		if (cpA > cpB) return 1;
	}
}

function ordering(left: unknown, right: unknown): -1 | 0 | 1 | null {
	const ln = toNumber(left);
	const rn = toNumber(right);
	if (ln !== null && rn !== null) {
		if (ln < rn) return -1;
		if (ln > rn) return 1;
		return 0;
	}
	if (typeof left === 'string' && typeof right === 'string') {
		return compareStringsByCodePoint(left, right);
	}
	return null;
}

function valueLength(v: unknown): number {
	if (typeof v === 'string') return [...v].length;
	if (Array.isArray(v)) return v.length;
	if (isPlainObject(v)) return Object.keys(v).length;
	if (v === null || v === undefined) return 0;
	return 1;
}

function isEmpty(v: unknown): boolean {
	if (v === null || v === undefined) return true;
	if (typeof v === 'string') return v.length === 0;
	if (Array.isArray(v)) return v.length === 0;
	if (isPlainObject(v)) return Object.keys(v).length === 0;
	return false;
}

function contains(haystack: unknown, needle: unknown): boolean {
	if (typeof haystack === 'string' && typeof needle === 'string') {
		return haystack.includes(needle);
	}
	if (Array.isArray(haystack)) {
		return haystack.some((item) => valuesEqual(item, needle));
	}
	return false;
}

function valueIn(needle: unknown, haystack: unknown): boolean {
	if (!Array.isArray(haystack)) return false;
	return haystack.some((item) => valuesEqual(item, needle));
}

function isOperationNode(node: Record<string, unknown>): boolean {
	return Object.prototype.hasOwnProperty.call(node, 'op') || node.type === 'operation';
}

function requireArity(op: string, args: unknown[], expected: number): void {
	if (args.length !== expected) {
		throw new ConditionEvalError(
			`Operator ${op} requires ${expected} argument(s), got ${args.length}`
		);
	}
}

function evaluateNode(node: unknown, context: unknown): unknown {
	if (!isPlainObject(node)) {
		throw new ConditionEvalError('Condition node must be an object');
	}

	if (isOperationNode(node)) {
		if (node.type !== undefined && node.type !== 'operation') {
			throw new ConditionEvalError('Invalid operation type tag');
		}
		const op = node.op;
		const args = node.arguments;
		if (typeof op !== 'string' || !Array.isArray(args)) {
			throw new ConditionEvalError('Operation node requires string op and array arguments');
		}
		return evaluateOperation(op, args, context);
	}

	if (Object.prototype.hasOwnProperty.call(node, 'valueType')) {
		return resolveMappingValue(node)(context);
	}

	throw new ConditionEvalError('Condition node must specify op or valueType');
}

function evaluateOperation(op: string, args: unknown[], context: unknown): unknown {
	switch (op) {
		case 'AND': {
			for (const arg of args) {
				if (!isTruthy(evaluateNode(arg, context))) return false;
			}
			return true;
		}
		case 'OR': {
			for (const arg of args) {
				if (isTruthy(evaluateNode(arg, context))) return true;
			}
			return false;
		}
		case 'NOT': {
			if (args.length === 0) return true;
			return !isTruthy(evaluateNode(args[0], context));
		}
		case 'EQ': {
			requireArity(op, args, 2);
			return valuesEqual(evaluateNode(args[0], context), evaluateNode(args[1], context));
		}
		case 'NE': {
			requireArity(op, args, 2);
			return !valuesEqual(evaluateNode(args[0], context), evaluateNode(args[1], context));
		}
		case 'GT': {
			requireArity(op, args, 2);
			return ordering(evaluateNode(args[0], context), evaluateNode(args[1], context)) === 1;
		}
		case 'GTE': {
			requireArity(op, args, 2);
			const cmp = ordering(evaluateNode(args[0], context), evaluateNode(args[1], context));
			return cmp === 1 || cmp === 0;
		}
		case 'LT': {
			requireArity(op, args, 2);
			return ordering(evaluateNode(args[0], context), evaluateNode(args[1], context)) === -1;
		}
		case 'LTE': {
			requireArity(op, args, 2);
			const cmp = ordering(evaluateNode(args[0], context), evaluateNode(args[1], context));
			return cmp === -1 || cmp === 0;
		}
		case 'STARTS_WITH': {
			requireArity(op, args, 2);
			const left = evaluateNode(args[0], context);
			const right = evaluateNode(args[1], context);
			return typeof left === 'string' && typeof right === 'string' && left.startsWith(right);
		}
		case 'ENDS_WITH': {
			requireArity(op, args, 2);
			const left = evaluateNode(args[0], context);
			const right = evaluateNode(args[1], context);
			return typeof left === 'string' && typeof right === 'string' && left.endsWith(right);
		}
		case 'CONTAINS': {
			requireArity(op, args, 2);
			return contains(evaluateNode(args[0], context), evaluateNode(args[1], context));
		}
		case 'IN': {
			requireArity(op, args, 2);
			return valueIn(evaluateNode(args[0], context), evaluateNode(args[1], context));
		}
		case 'NOT_IN': {
			requireArity(op, args, 2);
			return !valueIn(evaluateNode(args[0], context), evaluateNode(args[1], context));
		}
		case 'LENGTH': {
			const val = args.length > 0 ? evaluateNode(args[0], context) : null;
			return valueLength(val);
		}
		case 'IS_DEFINED': {
			requireArity(op, args, 1);
			const val = evaluateNode(args[0], context);
			return val !== null && val !== undefined;
		}
		case 'IS_EMPTY': {
			requireArity(op, args, 1);
			return isEmpty(evaluateNode(args[0], context));
		}
		case 'IS_NOT_EMPTY': {
			requireArity(op, args, 1);
			return !isEmpty(evaluateNode(args[0], context));
		}
		default:
			throw new ConditionEvalError(`Unknown condition operator: ${op}`);
	}
}

function isLegacyCondition(
	expr: Record<string, unknown>
): expr is LegacyFormConditionExpr & Record<string, unknown> {
	return (
		!Object.prototype.hasOwnProperty.call(expr, 'arguments') &&
		(Object.prototype.hasOwnProperty.call(expr, 'field') ||
			Object.prototype.hasOwnProperty.call(expr, 'conditions') ||
			Object.prototype.hasOwnProperty.call(expr, 'condition'))
	);
}

function evalLegacyCondition(
	expr: LegacyFormConditionExpr,
	vals: Record<string, unknown>
): boolean {
	const op = expr.op ?? '';
	if (op === 'eq' && expr.field) return strVal(vals[expr.field]) === primitiveStr(expr.value);
	if (op === 'ne' && expr.field) return strVal(vals[expr.field]) !== primitiveStr(expr.value);
	if (op === 'in' && expr.field && Array.isArray(expr.values)) {
		const cur = strVal(vals[expr.field]);
		return expr.values.some((v) => primitiveStr(v) === cur);
	}
	if (op === 'and' && Array.isArray(expr.conditions)) {
		return expr.conditions.every((c) => evalCondition(c, vals));
	}
	if (op === 'or' && Array.isArray(expr.conditions)) {
		return expr.conditions.some((c) => evalCondition(c, vals));
	}
	if (op === 'not' && expr.condition) return !evalCondition(expr.condition, vals);
	return false;
}

/** Whether `expr` holds for `vals`; no condition always holds. */
export function evalCondition(
	expr: FormConditionExpr | ConditionExpression | ConditionMappingValue | null | undefined,
	vals: Record<string, unknown>
): boolean {
	if (expr === null || expr === undefined) return true;
	if (!isPlainObject(expr)) return false;

	if (isLegacyCondition(expr)) {
		return evalLegacyCondition(expr, vals);
	}

	try {
		return isTruthy(evaluateNode(expr, vals));
	} catch (err) {
		if (err instanceof ConditionEvalError) return false;
		throw err;
	}
}
