import { describe, expect, it } from 'vitest';
import { formatReplResult } from './repl-helpers';

describe('formatReplResult', () => {
	it('writes values as Runtara Lisp does', () => {
		expect(formatReplResult(null)).toBe('nil');
		expect(formatReplResult(42)).toBe('42');
		expect(formatReplResult('hi')).toBe('"hi"');
		expect(formatReplResult([2, 3, 4])).toBe('[2 3 4]');
		expect(formatReplResult({ sku: 'A-1', qty: 2 })).toBe('{:sku "A-1", :qty 2}');
		expect(formatReplResult({ 'two words': true })).toBe('{"two words" true}');
		const long = formatReplResult(
			Array.from({ length: 8 }, (_, i) => ({ sku: `CBL-${i}`, qty: i }))
		);
		expect(long.split('\n').length).toBe(8);
		expect(long.startsWith('[{:sku "CBL-0", :qty 0}\n {:sku')).toBe(true);
	});
});
