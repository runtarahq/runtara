// Spans arrive either with real byte offsets (the in-browser validator, the graph) or as
// a position with no byte range at all (the server's validation errors, SYN-976). The
// second kind must not be underlined at the start of the document.
import { Text } from '@codemirror/state';
import { describe, expect, it } from 'vitest';
import { clampSpanToDoc } from './utf8';

const doc = Text.of(['(ns workflow.main', '  (:require [runtara.core :as wf]))']);

describe('clampSpanToDoc', () => {
	it('maps a real byte span onto the document', () => {
		expect(
			clampSpanToDoc(doc, {
				start: 0,
				end: 17,
				startLine: 1,
				startCol: 1,
				endLine: 1,
				endCol: 18
			})
		).toEqual({ from: 0, to: 17 });
		expect(
			clampSpanToDoc(doc, {
				start: 1,
				end: 3,
				startLine: 1,
				startCol: 2,
				endLine: 1,
				endCol: 4
			})
		).toEqual({ from: 1, to: 3 });
	});

	it('returns null for a span with no byte range, whatever line it names', () => {
		const lineOnly = {
			start: 0,
			end: 0,
			startLine: 12,
			startCol: 5,
			endLine: 12,
			endCol: 40
		};
		expect(clampSpanToDoc(doc, lineOnly)).toBeNull();
		expect(clampSpanToDoc(doc, { ...lineOnly, startLine: 0, startCol: 0 })).toBeNull();
		expect(clampSpanToDoc(doc, null)).toBeNull();
	});
});
