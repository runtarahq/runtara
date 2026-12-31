import { describe, expect, it } from 'vitest';
import { bindingStepIdProblem, isValidStepId, normalizeStepId, stepIdProblem } from './step-id';

describe('step ids (D1: [a-z0-9-], 1–64)', () => {
	it('takes lowercase letters, digits and dashes, 1 to 64 of them', () => {
		for (const id of ['charge', 'each-order', 'call-1', '7', 'a'.repeat(64)]) {
			expect(isValidStepId(id), id).toBe(true);
		}
		for (const id of [
			'',
			'step_1',
			'Charge',
			'Call:1',
			'b__2',
			'a.b',
			'a~1',
			'λ',
			'a'.repeat(65)
		]) {
			expect(isValidStepId(id), id).toBe(false);
		}
	});

	it('normalizes a name as the compiler does', () => {
		expect(normalizeStepId('valid?')).toBe('valid');
		expect(normalizeStepId('order_total')).toBe('order-total');
		expect(normalizeStepId('Fetch  Orders!')).toBe('fetch-orders');
		expect(normalizeStepId('***')).toBe('');
		expect(normalizeStepId('a'.repeat(70))).toHaveLength(64);
	});

	it('says why an explicit id is refused, with the nearest one that is not', () => {
		expect(stepIdProblem('order-2')).toBeNull();
		expect(stepIdProblem('Order_2')).toContain('like “order-2”');
		expect(stepIdProblem('Order_2')).toContain('1 to 64 lowercase letters, digits and dashes');
		expect(stepIdProblem('***')).not.toContain('like');
	});

	it('lets a binding be any name that leaves a step id', () => {
		expect(bindingStepIdProblem('valid?')).toBeNull();
		expect(bindingStepIdProblem('order_total')).toBeNull();
		expect(bindingStepIdProblem('_')).toBeNull();
		expect(bindingStepIdProblem('?!')).toContain('at least one letter or digit');
		expect(bindingStepIdProblem('a'.repeat(65))).toContain('too long');
	});
});
