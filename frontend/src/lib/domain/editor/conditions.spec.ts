import { describe, expect, it } from 'vitest';
import type { ConditionExpr, ExecutionPlan, RunStep } from '#lib/api/types.js';
import {
	CONDITION_OPERATORS,
	createConditionGroup,
	createConditionRule,
	evaluateCondition,
	formatConditionExprWords,
	isBareBooleanRule,
	normalizeConditionExpr,
	normalizeConditionOp,
	serializeConditionExpr
} from './conditions.js';
import { availableValuesAt } from './graph.js';

function makePlan(): ExecutionPlan {
	return {
		entryPoint: 'score_step',
		inputSchema: {
			is_fit: { type: 'boolean', label: 'Is fit', default: true },
			country: { type: 'string', label: 'Country', default: 'DE' },
			notes: { type: 'string', label: 'Notes', default: 'Urgent order for lamp' }
		},
		steps: {
			score_step: {
				id: 'score_step',
				name: 'Score job',
				stepType: 'Http',
				outputSchema: {
					fit_score: { type: 'number', label: 'Fit score' },
					is_fit: { type: 'boolean', label: 'Is fit' },
					summary: { type: 'string', label: 'Summary' }
				},
				next: 'check'
			},
			check: {
				id: 'check',
				name: 'Qualified?',
				stepType: 'Condition',
				onTrue: 'done',
				onFalse: 'done'
			},
			done: {
				id: 'done',
				name: 'Done',
				stepType: 'Finish'
			}
		}
	};
}

function makeSteps(): RunStep[] {
	return [
		{
			stepId: 'score_step',
			number: 1,
			stepName: 'Score job',
			stepType: 'Http',
			kindLabel: 'App step',
			named: true,
			status: 'completed',
			startedAt: '2026-11-27T10:00:00Z',
			durationMs: 100,
			inputs: null,
			outputs: {
				fit_score: 8,
				is_fit: true,
				summary: 'Senior Svelte workflow engineer'
			},
			error: null,
			connection: null,
			attempts: []
		}
	];
}

describe('editor conditions domain', () => {
	it('exposes plain-word operator registry and normalizes aliases', () => {
		expect(CONDITION_OPERATORS.map((o) => o.label)).toEqual([
			'equals',
			'does not equal',
			'is at least',
			'is greater than',
			'is at most',
			'is less than',
			'contains',
			'starts with',
			'exists',
			'is one of',
			'is similar to',
			'is true'
		]);
		expect(normalizeConditionOp('==')).toBe('eq');
		expect(normalizeConditionOp('>=')).toBe('gte');
		expect(normalizeConditionOp('startsWith')).toBe('starts_with');
	});

	it('evaluates Try it explanations matching Spec 15 format across operators', () => {
		const plan = makePlan();
		const previewSteps = makeSteps();
		const scope = availableValuesAt(plan, 'check', previewSteps);
		const ctx = { plan, scope, previewSteps };

		// Spec 15 exact example: "fit_score is 8, not at least 9 → No"
		const gteFail = evaluateCondition(
			{
				logic: 'and',
				rules: [
					{
						fact: { type: 'reference', stepId: 'score_step', path: 'fit_score' },
						op: 'gte',
						value: { type: 'immediate', value: 9 }
					}
				]
			},
			ctx
		);
		expect(gteFail.matched).toBe(false);
		expect(gteFail.explanation).toBe('fit_score is 8, not at least 9 → No');

		const gtePass = evaluateCondition(
			{
				logic: 'and',
				rules: [
					{
						fact: { type: 'reference', stepId: 'score_step', path: 'fit_score' },
						op: 'gte',
						value: { type: 'immediate', value: 8 }
					}
				]
			},
			ctx
		);
		expect(gtePass.matched).toBe(true);
		expect(gtePass.explanation).toBe('fit_score is 8, at least 8 → Yes');

		// Bare boolean "is_fit is true"
		const bareRule = {
			fact: { type: 'reference' as const, stepId: 'score_step', path: 'is_fit' },
			op: 'eq',
			value: { type: 'immediate' as const, value: true }
		};
		expect(isBareBooleanRule(bareRule, scope)).toBe(true);
		expect(formatConditionExprWords({ logic: 'and', rules: [bareRule] }, undefined, scope)).toBe(
			'is_fit is true'
		);

		const isTrueRes = evaluateCondition(
			{
				logic: 'and',
				rules: [
					{ fact: { type: 'reference', stepId: 'score_step', path: 'is_fit' }, op: 'is_true' }
				]
			},
			ctx
		);
		expect(isTrueRes).toEqual({ matched: true, explanation: 'is_fit is true → Yes' });

		// starts_with, contains, exists, in, similar
		expect(
			evaluateCondition(
				{
					logic: 'and',
					rules: [
						{
							fact: { type: 'reference', stepId: 'score_step', path: 'summary' },
							op: 'starts_with',
							value: { type: 'immediate', value: 'senior' }
						}
					]
				},
				ctx
			).matched
		).toBe(true);

		expect(
			evaluateCondition(
				{
					logic: 'and',
					rules: [
						{
							fact: { type: 'reference', stepId: '__input', path: 'country' },
							op: 'in',
							value: { type: 'immediate', value: ['DE', 'AT', 'CH'] }
						}
					]
				},
				{ ...ctx, values: { country: 'AT' } }
			).matched
		).toBe(true);

		const simRes = evaluateCondition(
			{
				logic: 'and',
				rules: [
					{
						fact: { type: 'reference', stepId: 'score_step', path: 'summary' },
						op: 'similar',
						value: {
							type: 'immediate',
							value: { value: 'Senior Svelte engineer', threshold: 0.7 }
						}
					}
				]
			},
			ctx
		);
		expect(simRes.matched).toBe(true);
		expect(simRes.explanation).toContain('→ Yes');

		expect(
			evaluateCondition(
				{
					logic: 'and',
					rules: [
						{ fact: { type: 'reference', stepId: 'score_step', path: 'missing_key' }, op: 'exists' }
					]
				},
				ctx
			)
		).toEqual({ matched: false, explanation: 'missing_key is missing → No' });
	});

	it('evaluates AND/OR nested groups and NOT, and omits UI ids/defaults on serialize', () => {
		const plan = makePlan();
		const previewSteps = makeSteps();
		const scope = availableValuesAt(plan, 'check', previewSteps);

		const nested: ConditionExpr = normalizeConditionExpr({
			logic: 'or',
			not: true,
			rules: [
				createConditionGroup('and', [
					createConditionRule({
						fact: { type: 'reference', stepId: 'score_step', path: 'fit_score' },
						op: 'gt',
						value: { type: 'immediate', value: 9 }
					})
				]),
				createConditionRule({
					fact: { type: 'reference', stepId: 'score_step', path: 'is_fit' },
					op: 'is_true'
				})
			]
		});

		const res = evaluateCondition(nested, { plan, scope, previewSteps });
		// gt 9 is false, is_true is true -> OR is true -> NOT makes it false
		expect(res.matched).toBe(false);
		expect(res.explanation).toContain('NOT (');
		expect(res.explanation).toContain('→ No');

		const serialized = serializeConditionExpr(nested);
		expect(serialized?.not).toBe(true);
		const firstLeaf = (serialized?.rules[0] as ConditionExpr).rules[0];
		expect('id' in firstLeaf).toBe(false);
		const secondLeaf = serialized?.rules[1] as { op: string; value?: unknown };
		expect(secondLeaf.op).toBe('eq');
		expect(secondLeaf.value).toEqual({ type: 'immediate', value: true });

		// Empty group serializes to undefined
		expect(serializeConditionExpr({ logic: 'and', not: false, rules: [] })).toBeUndefined();
	});

	it('parses signed currency values and refuses UTF-16 lexicographic fallback on unit-suffixed strings', () => {
		const plan = makePlan();
		const previewSteps = makeSteps();
		const scope = availableValuesAt(plan, 'check', previewSteps);

		const evalOp = (lhsVal: unknown, op: string, rhsVal: unknown) =>
			evaluateCondition(
				{
					logic: 'and',
					rules: [
						{
							fact: { type: 'reference', stepId: '__input', path: 'amount' },
							op,
							value: { type: 'immediate', value: rhsVal }
						}
					]
				},
				{ plan, scope, previewSteps, values: { amount: lhsVal } }
			);

		expect(evalOp('-€50.00', 'lt', '10').matched).toBe(true);
		expect(evalOp('-€50.00', 'gt', '10').matched).toBe(false);
		expect(evalOp('+$10.00', 'gt', '5').matched).toBe(true);
		expect(evalOp('€-50.00', 'lt', '-10').matched).toBe(true);

		// Unit-suffixed / non-numeric strings must never match relational numeric ops via UTF-16 order
		const unitGt = evalOp('9 USD', 'gt', '100');
		expect(unitGt.matched).toBe(false);
		expect(unitGt.explanation).toContain('→ No');
		expect(evalOp('9 USD', 'lt', '100').matched).toBe(false);
		expect(evalOp('1€00', 'gt', '50').matched).toBe(false);
		expect(evalOp('NaN', 'gt', '0').matched).toBe(false);
	});
});
