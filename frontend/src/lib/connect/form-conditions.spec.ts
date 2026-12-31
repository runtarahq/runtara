import { describe, expect, it } from 'vitest';
import type { ConditionExpression, FormConditionExpr } from '#lib/api/types.js';
import { evalCondition, primitiveStr, strVal } from './form-conditions';

const ref = (value: string, extra?: { default?: unknown; type?: string }) => ({
	valueType: 'reference' as const,
	value,
	...extra
});

const imm = (value: unknown) => ({
	valueType: 'immediate' as const,
	value
});

const op = (
	name: Extract<ConditionExpression, { op: unknown }>['op'],
	...args: Extract<ConditionExpression, { op: unknown }>['arguments']
): ConditionExpression => ({
	type: 'operation',
	op: name,
	arguments: args
});

describe('primitiveStr and strVal', () => {
	it('formats strings, numbers, and booleans and returns empty string for everything else', () => {
		expect(primitiveStr('hello')).toBe('hello');
		expect(primitiveStr(42)).toBe('42');
		expect(primitiveStr(0)).toBe('0');
		expect(primitiveStr(true)).toBe('true');
		expect(primitiveStr(false)).toBe('false');
		expect(primitiveStr(null)).toBe('');
		expect(primitiveStr(undefined)).toBe('');
		expect(primitiveStr(['a'])).toBe('');
		expect(primitiveStr({ a: 1 })).toBe('');
		expect(strVal).toBe(primitiveStr);
	});
});

describe('evalCondition — ConditionExpression AST', () => {
	it('returns true when condition is null or undefined', () => {
		expect(evalCondition(null, {})).toBe(true);
		expect(evalCondition(undefined, { a: 1 })).toBe(true);
	});

	describe('logical operators (AND, OR, NOT)', () => {
		it('evaluates AND with empty, all-truthy, and falsy arguments', () => {
			expect(evalCondition(op('AND'), {})).toBe(true);
			expect(evalCondition(op('AND', imm(true), imm(1), imm('ok')), {})).toBe(true);
			expect(evalCondition(op('AND', imm(true), imm(0), imm('ok')), {})).toBe(false);
		});

		it('evaluates OR with empty, matching, and non-matching arguments', () => {
			expect(evalCondition(op('OR'), {})).toBe(false);
			expect(evalCondition(op('OR', imm(false), imm(0), imm(''), imm([])), {})).toBe(false);
			expect(evalCondition(op('OR', imm(false), imm('yes'), imm(0)), {})).toBe(true);
		});

		it('evaluates NOT with missing and present arguments', () => {
			expect(evalCondition(op('NOT'), {})).toBe(true);
			expect(evalCondition(op('NOT', imm(true)), {})).toBe(false);
			expect(evalCondition(op('NOT', imm(false)), {})).toBe(true);
			expect(evalCondition(op('NOT', imm('')), {})).toBe(true);
			expect(evalCondition(op('NOT', imm('x')), {})).toBe(false);
		});
	});

	describe('equality and numeric-string semantics (EQ, NE)', () => {
		it('handles primitives, arrays, objects, and null/undefined', () => {
			expect(evalCondition(op('EQ', imm('a'), imm('a')), {})).toBe(true);
			expect(evalCondition(op('EQ', imm(null), ref('missing')), {})).toBe(true);
			expect(evalCondition(op('EQ', imm(true), imm(true)), {})).toBe(true);
			expect(evalCondition(op('EQ', imm(true), imm(1)), {})).toBe(false);
			expect(evalCondition(op('EQ', imm([1, '2']), imm(['1', 2])), {})).toBe(true);
			expect(evalCondition(op('EQ', imm({ a: 1, b: '2' }), imm({ b: 2, a: '1' })), {})).toBe(true);
			expect(evalCondition(op('EQ', imm({ a: null }), imm({ b: null })), {})).toBe(false);
			expect(evalCondition(op('NE', imm('a'), imm('b')), {})).toBe(true);
			expect(evalCondition(op('NE', imm('a'), imm('a')), {})).toBe(false);
		});

		it('coerces strict numeric strings with numbers and rejects "" == 0', () => {
			expect(evalCondition(op('EQ', imm('42'), imm(42)), {})).toBe(true);
			expect(evalCondition(op('EQ', imm(3.5), imm('3.5')), {})).toBe(true);
			expect(evalCondition(op('EQ', imm('.5'), imm(0.5)), {})).toBe(true);
			expect(evalCondition(op('EQ', imm('1e2'), imm(100)), {})).toBe(true);

			// Critical JS vs Rust parity checks: "" != 0, whitespace != 0, hex != number
			expect(evalCondition(op('EQ', imm(''), imm(0)), {})).toBe(false);
			expect(evalCondition(op('NE', imm(''), imm(0)), {})).toBe(true);
			expect(evalCondition(op('EQ', imm('   '), imm(0)), {})).toBe(false);
			expect(evalCondition(op('EQ', imm(' 42 '), imm(42)), {})).toBe(false);
			expect(evalCondition(op('EQ', imm('0x10'), imm(16)), {})).toBe(false);
			expect(evalCondition(op('EQ', imm('NaN'), imm(0)), {})).toBe(false);
			expect(evalCondition(op('EQ', imm('Infinity'), imm(0)), {})).toBe(false);
		});
	});

	describe('ordering operators (GT, GTE, LT, LTE)', () => {
		it('orders numbers, numeric strings, booleans, and strings', () => {
			expect(evalCondition(op('GT', imm(10), imm(2)), {})).toBe(true);
			expect(evalCondition(op('GT', imm('10'), imm(2)), {})).toBe(true);
			expect(evalCondition(op('GT', imm('10'), imm('2')), {})).toBe(true);
			expect(evalCondition(op('GTE', imm(5), imm('5')), {})).toBe(true);
			expect(evalCondition(op('LT', imm(2), imm(10)), {})).toBe(true);
			expect(evalCondition(op('LTE', imm(2), imm(2)), {})).toBe(true);
			expect(evalCondition(op('GT', imm(true), imm(false)), {})).toBe(true);
			expect(evalCondition(op('GTE', imm(true), imm(1)), {})).toBe(true);
			expect(evalCondition(op('LT', imm('alpha'), imm('beta')), {})).toBe(true);
			expect(evalCondition(op('GT', imm('😀'), imm('\uFFFF')), {})).toBe(true);
		});

		it('returns false for all ordering operators when values are incomparable', () => {
			for (const operator of ['GT', 'GTE', 'LT', 'LTE'] as const) {
				expect(evalCondition(op(operator, imm('abc'), imm(1)), {})).toBe(false);
				expect(evalCondition(op(operator, imm(null), imm(0)), {})).toBe(false);
				expect(evalCondition(op(operator, imm([1]), imm([2])), {})).toBe(false);
				expect(evalCondition(op(operator, imm(''), imm(0)), {})).toBe(false);
			}
		});
	});

	describe('string and collection operators (STARTS_WITH, ENDS_WITH, CONTAINS, IN, NOT_IN)', () => {
		it('evaluates STARTS_WITH and ENDS_WITH on strings only', () => {
			expect(evalCondition(op('STARTS_WITH', imm('https://mcp.local'), imm('https://')), {})).toBe(
				true
			);
			expect(evalCondition(op('STARTS_WITH', imm('http://mcp.local'), imm('https://')), {})).toBe(
				false
			);
			expect(evalCondition(op('ENDS_WITH', imm('key.pem'), imm('.pem')), {})).toBe(true);
			expect(evalCondition(op('ENDS_WITH', imm('key.pub'), imm('.pem')), {})).toBe(false);
			expect(evalCondition(op('STARTS_WITH', imm(123), imm('1')), {})).toBe(false);
			expect(evalCondition(op('ENDS_WITH', imm(['a']), imm('a')), {})).toBe(false);
		});

		it('evaluates CONTAINS on strings and arrays with valuesEqual semantics', () => {
			expect(evalCondition(op('CONTAINS', imm('hello world'), imm('world')), {})).toBe(true);
			expect(evalCondition(op('CONTAINS', imm('hello'), imm('xyz')), {})).toBe(false);
			expect(evalCondition(op('CONTAINS', imm(['a', 'b']), imm('b')), {})).toBe(true);
			expect(evalCondition(op('CONTAINS', imm([1, 2, 3]), imm('2')), {})).toBe(true);
			expect(evalCondition(op('CONTAINS', imm(123), imm('2')), {})).toBe(false);
		});

		it('evaluates IN and NOT_IN with valuesEqual semantics', () => {
			expect(evalCondition(op('IN', imm('bearer'), imm(['none', 'bearer', 'api_key'])), {})).toBe(
				true
			);
			expect(evalCondition(op('IN', imm('2'), imm([1, 2, 3])), {})).toBe(true);
			expect(evalCondition(op('IN', imm('oauth'), imm(['none', 'bearer'])), {})).toBe(false);
			expect(evalCondition(op('IN', imm('a'), imm('abc')), {})).toBe(false);

			expect(evalCondition(op('NOT_IN', imm('oauth'), imm(['none', 'bearer'])), {})).toBe(true);
			expect(evalCondition(op('NOT_IN', imm('bearer'), imm(['none', 'bearer'])), {})).toBe(false);
			expect(evalCondition(op('NOT_IN', imm('a'), imm(null)), {})).toBe(true);
		});
	});

	describe('utility operators (LENGTH, IS_DEFINED, IS_EMPTY, IS_NOT_EMPTY)', () => {
		it('evaluates LENGTH with Unicode scalar count and truthiness', () => {
			expect(evalCondition(op('EQ', op('LENGTH', imm('😀')), imm(1)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH', imm('a😀b')), imm(3)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH', imm([10, 20])), imm(2)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH', imm({ a: 1, b: 2 })), imm(2)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH', imm(null)), imm(0)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH', imm(0)), imm(1)), {})).toBe(true);
			expect(evalCondition(op('EQ', op('LENGTH'), imm(0)), {})).toBe(true);

			// Direct truthiness of LENGTH
			expect(evalCondition(op('LENGTH', imm('')), {})).toBe(false);
			expect(evalCondition(op('LENGTH', imm('x')), {})).toBe(true);
			expect(evalCondition(op('LENGTH', imm([])), {})).toBe(false);
			expect(evalCondition(op('LENGTH', imm([1])), {})).toBe(true);
		});

		it('evaluates IS_DEFINED, IS_EMPTY, and IS_NOT_EMPTY', () => {
			expect(evalCondition(op('IS_DEFINED', ref('x')), { x: '' })).toBe(true);
			expect(evalCondition(op('IS_DEFINED', ref('x')), { x: 0 })).toBe(true);
			expect(evalCondition(op('IS_DEFINED', ref('x')), { x: false })).toBe(true);
			expect(evalCondition(op('IS_DEFINED', ref('x')), { x: null })).toBe(false);
			expect(evalCondition(op('IS_DEFINED', ref('x')), {})).toBe(false);

			expect(evalCondition(op('IS_EMPTY', imm(null)), {})).toBe(true);
			expect(evalCondition(op('IS_EMPTY', imm('')), {})).toBe(true);
			expect(evalCondition(op('IS_EMPTY', imm([])), {})).toBe(true);
			expect(evalCondition(op('IS_EMPTY', imm({})), {})).toBe(true);
			expect(evalCondition(op('IS_EMPTY', imm(0)), {})).toBe(false);
			expect(evalCondition(op('IS_EMPTY', imm(false)), {})).toBe(false);
			expect(evalCondition(op('IS_EMPTY', imm('a')), {})).toBe(false);

			expect(evalCondition(op('IS_NOT_EMPTY', imm('a')), {})).toBe(true);
			expect(evalCondition(op('IS_NOT_EMPTY', imm(0)), {})).toBe(true);
			expect(evalCondition(op('IS_NOT_EMPTY', imm('')), {})).toBe(false);
			expect(evalCondition(op('IS_NOT_EMPTY', imm([])), {})).toBe(false);
		});
	});

	describe('value nodes, dot-path references, defaults, and type hints', () => {
		it('evaluates direct immediate and reference value nodes by truthiness', () => {
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: true }, {})).toBe(true);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: false }, {})).toBe(
				false
			);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: 0 }, {})).toBe(false);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: 5 }, {})).toBe(true);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: '' }, {})).toBe(false);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: 'ok' }, {})).toBe(true);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: [] }, {})).toBe(false);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: {} }, {})).toBe(false);
			expect(evalCondition({ type: 'value', valueType: 'immediate', value: { k: 1 } }, {})).toBe(
				true
			);
		});

		it('detects hinted reference nodes via valueType even when type holds ValueType hint', () => {
			const hinted: ConditionExpression = {
				valueType: 'reference',
				value: 'data.count',
				type: 'integer'
			};
			expect(evalCondition(hinted, { data: { count: 3 } })).toBe(true);
			expect(evalCondition(hinted, { data: { count: 0 } })).toBe(false);
			expect(
				evalCondition(
					{
						op: 'GT',
						arguments: [
							{ valueType: 'reference', value: 'data.count', type: 'integer' },
							{ valueType: 'immediate', value: 1 }
						]
					},
					{ data: { count: 2 } }
				)
			).toBe(true);
		});

		it('resolves dot paths and honors defaults only when resolved is null or missing', () => {
			const expr = op('EQ', ref('auth.mode', { default: 'none' }), imm('none'));
			expect(evalCondition(expr, {})).toBe(true);
			expect(evalCondition(expr, { auth: {} })).toBe(true);
			expect(evalCondition(expr, { auth: { mode: null } })).toBe(true);
			expect(evalCondition(expr, { auth: 'not-an-object' })).toBe(true);
			expect(evalCondition(expr, { auth: { mode: 'bearer' } })).toBe(false);

			// Empty string is defined and non-null, so default must NOT override it
			expect(evalCondition(op('EQ', ref('mode', { default: 'none' }), imm('')), { mode: '' })).toBe(
				true
			);
			// Prototype keys must not resolve
			expect(evalCondition(op('IS_DEFINED', ref('toString')), {})).toBe(false);
			expect(evalCondition(op('IS_DEFINED', ref('')), { '': 'x' })).toBe(false);
		});

		it('evaluates deeply nested untagged operations', () => {
			const expr: ConditionExpression = {
				op: 'AND',
				arguments: [
					{
						op: 'EQ',
						arguments: [ref('auth.mode'), imm('api_key')]
					},
					{
						op: 'GT',
						arguments: [{ op: 'LENGTH', arguments: [ref('auth.scopes')] }, imm(1)]
					},
					{
						op: 'NOT',
						arguments: [{ op: 'IS_EMPTY', arguments: [ref('auth.header')] }]
					}
				]
			};

			expect(
				evalCondition(expr, {
					auth: { mode: 'api_key', scopes: ['read', 'write'], header: 'X-API-Key' }
				})
			).toBe(true);
			expect(
				evalCondition(expr, {
					auth: { mode: 'api_key', scopes: ['read'], header: 'X-API-Key' }
				})
			).toBe(false);
			expect(
				evalCondition(expr, {
					auth: { mode: 'api_key', scopes: ['read', 'write'], header: '' }
				})
			).toBe(false);
		});
	});

	describe('SFTP & MCP connection form payloads', () => {
		it('matches backend SFTP auth_method conditions', () => {
			const privateKeyCond: ConditionExpression = {
				type: 'operation',
				op: 'EQ',
				arguments: [
					{ valueType: 'reference', value: 'auth_method' },
					{ valueType: 'immediate', value: 'private_key' }
				]
			};
			const passwordCond: ConditionExpression = {
				type: 'operation',
				op: 'EQ',
				arguments: [
					{ valueType: 'reference', value: 'auth_method' },
					{ valueType: 'immediate', value: 'password' }
				]
			};

			expect(evalCondition(privateKeyCond, { auth_method: 'private_key' })).toBe(true);
			expect(evalCondition(passwordCond, { auth_method: 'private_key' })).toBe(false);

			expect(evalCondition(privateKeyCond, { auth_method: 'password' })).toBe(false);
			expect(evalCondition(passwordCond, { auth_method: 'password' })).toBe(true);
		});

		it('matches exact MCP connection_form_mcp.json conditions', () => {
			const mcpConditions = {
				api_key_header: {
					visible: {
						arguments: [
							{ value: 'auth_mode', valueType: 'reference' },
							{ value: 'api_key', valueType: 'immediate' }
						],
						op: 'EQ',
						type: 'operation'
					} satisfies ConditionExpression
				},
				api_key_value: {
					required: {
						arguments: [
							{ value: 'auth_mode', valueType: 'reference' },
							{ value: 'api_key', valueType: 'immediate' }
						],
						op: 'EQ',
						type: 'operation'
					} satisfies ConditionExpression,
					visible: {
						arguments: [
							{ value: 'auth_mode', valueType: 'reference' },
							{ value: 'api_key', valueType: 'immediate' }
						],
						op: 'EQ',
						type: 'operation'
					} satisfies ConditionExpression
				},
				bearer_token: {
					required: {
						arguments: [
							{ value: 'auth_mode', valueType: 'reference' },
							{ value: 'bearer', valueType: 'immediate' }
						],
						op: 'EQ',
						type: 'operation'
					} satisfies ConditionExpression,
					visible: {
						arguments: [
							{ value: 'auth_mode', valueType: 'reference' },
							{ value: 'bearer', valueType: 'immediate' }
						],
						op: 'EQ',
						type: 'operation'
					} satisfies ConditionExpression
				}
			};

			// auth_mode = "none"
			expect(evalCondition(mcpConditions.bearer_token.visible, { auth_mode: 'none' })).toBe(false);
			expect(evalCondition(mcpConditions.bearer_token.required, { auth_mode: 'none' })).toBe(false);
			expect(evalCondition(mcpConditions.api_key_header.visible, { auth_mode: 'none' })).toBe(
				false
			);
			expect(evalCondition(mcpConditions.api_key_value.visible, { auth_mode: 'none' })).toBe(false);
			expect(evalCondition(mcpConditions.api_key_value.required, { auth_mode: 'none' })).toBe(
				false
			);

			// auth_mode = "bearer"
			expect(evalCondition(mcpConditions.bearer_token.visible, { auth_mode: 'bearer' })).toBe(true);
			expect(evalCondition(mcpConditions.bearer_token.required, { auth_mode: 'bearer' })).toBe(
				true
			);
			expect(evalCondition(mcpConditions.api_key_header.visible, { auth_mode: 'bearer' })).toBe(
				false
			);
			expect(evalCondition(mcpConditions.api_key_value.visible, { auth_mode: 'bearer' })).toBe(
				false
			);

			// auth_mode = "api_key"
			expect(evalCondition(mcpConditions.bearer_token.visible, { auth_mode: 'api_key' })).toBe(
				false
			);
			expect(evalCondition(mcpConditions.api_key_header.visible, { auth_mode: 'api_key' })).toBe(
				true
			);
			expect(evalCondition(mcpConditions.api_key_value.visible, { auth_mode: 'api_key' })).toBe(
				true
			);
			expect(evalCondition(mcpConditions.api_key_value.required, { auth_mode: 'api_key' })).toBe(
				true
			);
		});
	});

	describe('legacy fallback and malformed AST safety', () => {
		it('evaluates legacy lowercase conditions when arguments is absent and legacy keys exist', () => {
			expect(
				evalCondition(
					{ op: 'eq', field: 'auth_method', value: 'private_key' },
					{ auth_method: 'private_key' }
				)
			).toBe(true);
			expect(
				evalCondition(
					{ op: 'ne', field: 'auth_method', value: 'private_key' },
					{ auth_method: 'private_key' }
				)
			).toBe(false);
			expect(evalCondition({ op: 'in', field: 'mode', values: ['a', 'b'] }, { mode: 'b' })).toBe(
				true
			);
			expect(
				evalCondition(
					{
						op: 'and',
						conditions: [
							{ op: 'eq', field: 'a', value: 1 },
							{
								op: 'or',
								conditions: [
									{ op: 'eq', field: 'b', value: 'x' },
									{ op: 'not', condition: { op: 'eq', field: 'c', value: 'y' } }
								]
							}
						]
					},
					{ a: 1, b: 'z', c: 'n' }
				)
			).toBe(true);
		});

		it('never falls through to true on unknown or malformed AST nodes', () => {
			const malformedCases: unknown[] = [
				{},
				[],
				'EQ',
				123,
				{ type: 'operation' },
				{ type: 'operation', op: 'EQ' },
				{ type: 'operation', op: 'UNKNOWN_OP', arguments: [] },
				{ type: 'value', op: 'EQ', arguments: [imm(1), imm(1)] },
				{ type: 'value', value: 'x' },
				{ valueType: 'bogus', value: 'x' },
				// Wrong arity
				{ type: 'operation', op: 'EQ', arguments: [imm(1)] },
				{ type: 'operation', op: 'EQ', arguments: [imm(1), imm(2), imm(3)] },
				{ type: 'operation', op: 'IS_DEFINED', arguments: [] },
				{ type: 'operation', op: 'IS_EMPTY', arguments: [imm('a'), imm('b')] },
				{ type: 'operation', op: 'STARTS_WITH', arguments: [imm('a')] },
				// Malformed inner node wrapped in NOT must still fail as false (matching Rust Err propagation)
				{ type: 'operation', op: 'NOT', arguments: [{ op: 'UNKNOWN_OP', arguments: [] }] },
				// Legacy-looking object with unknown op does not fall through to true
				{ op: 'unknown', field: 'a', value: '1' }
			];

			for (const testCase of malformedCases) {
				expect(evalCondition(testCase as FormConditionExpr, { a: '1' })).toBe(false);
			}
		});
	});
});
