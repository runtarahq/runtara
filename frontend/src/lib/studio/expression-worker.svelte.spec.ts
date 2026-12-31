import { describe, expect, it } from 'vitest';
import { evaluateLispExpression } from './wasm';

// In the browser, expressions run in a worker that is stopped past its time limit.
describe('expression worker (Chromium browser)', () => {
	it('answers each of several evaluations started at once with its own value', async () => {
		const results = await Promise.all(
			[1, 2, 3, 4, 5].map((n) =>
				evaluateLispExpression('(* base 2)', { data: {}, bindings: { base: n } })
			)
		);
		expect(results).toEqual([2, 4, 6, 8, 10].map((value) => ({ success: true, value })));
	});
});
