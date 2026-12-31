import { describe, expect, it } from 'vitest';
import {
	applySourceSpanEdit,
	diagnosticFieldName,
	diagnosticHeadline,
	quickFixFor
} from './diagnostic-words';
import type { DiagnosticView, SourceSpanView } from './types';

function span(start: number, end: number): SourceSpanView {
	return { start, end, startLine: 1, startCol: start + 1, endLine: 1, endCol: end + 1 };
}

function diag(partial: Partial<DiagnosticView> & { code: string }): DiagnosticView {
	return {
		severity: 'error',
		message: partial.message ?? 'raw compiler message',
		span: partial.span ?? span(0, 0),
		...partial
	};
}

describe('diagnostic-words', () => {
	it('formats plain-English headlines for E025-E035, W083, W088, and W101-W109', () => {
		expect(
			diagnosticHeadline(
				diag({
					code: 'E027',
					params: { option: 'timeout-ms' }
				})
			)
		).toContain(':timeout-ms');

		expect(
			diagnosticHeadline(
				diag({
					code: 'E028',
					params: { input: 'url', expected: 'string', found: 'integer' }
				})
			)
		).toBe('"url" expects string, but received integer.');

		expect(
			diagnosticHeadline(
				diag({
					code: 'E035',
					params: { op: '=', left: 'integer', right: 'string' }
				})
			)
		).toBe('Comparing integer with string is always false.');

		expect(
			diagnosticHeadline(
				diag({
					code: 'W088',
					severity: 'warning',
					params: { branch: 'then' }
				})
			)
		).toBe('The then branch can never run.');

		expect(
			diagnosticHeadline(
				diag({
					code: 'W108',
					severity: 'warning',
					params: { depth: 2, bufferCount: 2 }
				})
			)
		).toContain('depth 2, 2 live buffers');

		expect(
			diagnosticHeadline(
				diag({
					code: 'W109',
					severity: 'warning',
					params: { liveSlots: 14, threshold: 12 }
				})
			)
		).toContain('14 values are carried');
	});

	it('builds and applies rename-reference quick fixes preserving keyword/string syntax', () => {
		const kwSrc = '(let [x (:staus order)] x)';
		const kwStart = kwSrc.indexOf(':staus');
		const kwDiag = diag({
			code: 'E031',
			fix: 'rename-reference',
			span: span(kwStart, kwStart + ':staus'.length),
			params: { field: 'staus', didYouMean: 'status' }
		});
		const kwFix = quickFixFor(kwDiag, null, kwSrc);
		expect(kwFix?.label).toBe('Change to ":status"');
		expect(applySourceSpanEdit(kwSrc, kwFix!.sourceEdit!)).toBe('(let [x (:status order)] x)');

		const enumSrc = '(= (:method req) "POZT")';
		const enumStart = enumSrc.indexOf('"POZT"');
		const enumDiag = diag({
			code: 'E035',
			fix: 'rename-reference',
			span: span(enumStart, enumStart + '"POZT"'.length),
			params: { op: '=', didYouMean: ['POST'] }
		});
		const enumFix = quickFixFor(enumDiag, null, enumSrc);
		expect(enumFix?.label).toBe('Change to "POST"');
		expect(applySourceSpanEdit(enumSrc, enumFix!.sourceEdit!)).toBe('(= (:method req) "POST")');
	});

	it('builds close-form and move-to-metadata quick fixes and resolves field names', () => {
		const broken = '(+ 1 2';
		const closeDiag = diag({
			code: 'L005',
			fix: 'close-form',
			span: span(0, broken.length),
			params: { open: '(', close: ')' }
		});
		const closeFix = quickFixFor(closeDiag, null, broken);
		expect(applySourceSpanEdit(broken, closeFix!.sourceEdit!)).toBe('(+ 1 2)');

		const moveDiag = diag({
			code: 'E027',
			fix: 'move-to-metadata',
			nodeId: 'fetch',
			params: { option: 'timeout-ms' }
		});
		expect(quickFixFor(moveDiag, null)).toEqual({
			label: 'Move ":timeout-ms" to step settings',
			focusNodeId: 'fetch'
		});
		expect(diagnosticFieldName(moveDiag)).toBe('timeout-ms');
		expect(diagnosticFieldName(diag({ code: 'E028', params: { input: 'url' } }))).toBe('url');
	});

	it('builds remove-delimiter and complete-map quick fixes and guards zero spans', () => {
		const extra = '(+ 1 2))';
		const extraIdx = extra.lastIndexOf(')');
		const removeDiag = diag({
			code: 'L005',
			fix: 'remove-delimiter',
			span: span(extraIdx, extraIdx + 1),
			params: { found: ')' }
		});
		const removeFix = quickFixFor(removeDiag, null, extra);
		expect(removeFix?.label).toBe('Remove stray ")"');
		expect(applySourceSpanEdit(extra, removeFix!.sourceEdit!)).toBe('(+ 1 2)');
		expect(
			quickFixFor(
				diag({ code: 'L005', fix: 'remove-delimiter', span: span(0, 0), params: { found: ')' } }),
				null
			)
		).toBeNull();
		expect(
			quickFixFor(diag({ code: 'L005', fix: 'remove-delimiter', span: span(1, 2) }), null)?.label
		).toBe('Remove stray delimiter');

		const oddMap = '{:a 1 :b}';
		const keyStart = oddMap.indexOf(':b');
		const mapDiag = diag({
			code: 'L006',
			fix: 'complete-map',
			span: span(keyStart, keyStart + 2),
			params: { key: ':b' }
		});
		const mapFix = quickFixFor(mapDiag, null, oddMap);
		expect(mapFix?.label).toBe('Add nil value after ":b"');
		expect(applySourceSpanEdit(oddMap, mapFix!.sourceEdit!)).toBe('{:a 1 :b nil}');
		expect(
			quickFixFor(
				diag({ code: 'L006', fix: 'complete-map', span: span(0, 0), params: { key: ':b' } }),
				null
			)
		).toBeNull();
		expect(
			quickFixFor(diag({ code: 'L006', fix: 'complete-map', span: span(1, 3) }), null)?.label
		).toBe('Add nil value');
	});
});
