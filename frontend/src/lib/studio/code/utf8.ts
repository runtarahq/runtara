import type { Text } from '@codemirror/state';
import type { SourceSpanView } from '../types';

const utf8Encoder = new TextEncoder();

/**
 * Converts a UTF-8 byte offset (used by Rust `runtara-dsl`) into a UTF-16 code-unit
 * offset (used by JavaScript strings and CodeMirror 6).
 */
export function utf8ByteOffsetToUtf16(text: string, byteOffset: number): number {
	if (byteOffset <= 0 || text.length === 0) return 0;

	let bytes = 0;
	let i = 0;
	while (i < text.length) {
		const code = text.charCodeAt(i);
		let unitLen = 1;
		let charBytes: number;

		if (code <= 0x7f) {
			charBytes = 1;
		} else if (code <= 0x7ff) {
			charBytes = 2;
		} else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
			const next = text.charCodeAt(i + 1);
			if (next >= 0xdc00 && next <= 0xdfff) {
				unitLen = 2;
				charBytes = 4;
			} else {
				charBytes = 3;
			}
		} else {
			charBytes = 3;
		}

		if (bytes + charBytes > byteOffset) {
			return i;
		}
		bytes += charBytes;
		i += unitLen;
		if (bytes >= byteOffset) {
			return i;
		}
	}
	return text.length;
}

/**
 * Converts a UTF-16 code-unit offset (CodeMirror 6 cursor/selection position)
 * into a UTF-8 byte offset for Rust WASM calls (`findLispNodeAtOffset`).
 */
export function utf16OffsetToUtf8Byte(text: string, utf16Offset: number): number {
	if (utf16Offset <= 0 || text.length === 0) return 0;
	let clamped = Math.min(utf16Offset, text.length);

	// Avoid splitting a surrogate pair
	if (clamped > 0 && clamped < text.length) {
		const prev = text.charCodeAt(clamped - 1);
		const curr = text.charCodeAt(clamped);
		if (prev >= 0xd800 && prev <= 0xdbff && curr >= 0xdc00 && curr <= 0xdfff) {
			clamped -= 1;
		}
	}

	return utf8Encoder.encode(text.slice(0, clamped)).length;
}

/**
 * Maps a Rust UTF-8 byte span onto a clamped CodeMirror 6 UTF-16 document range.
 * Returns `null` when the span is synthetic / zeroed.
 */
export function clampSpanToDoc(
	doc: Text,
	span: SourceSpanView | null | undefined
): { from: number; to: number } | null {
	if (!span) return null;
	// A span with no byte range is a position the sender could not place in the document
	// (the server's validation errors give a line and column only): nothing to underline.
	if (span.start === 0 && span.end === 0) {
		return null;
	}
	const docText = doc.toString();
	const rawFrom = utf8ByteOffsetToUtf16(docText, span.start);
	const rawTo = utf8ByteOffsetToUtf16(docText, span.end);
	const from = Math.max(0, Math.min(rawFrom, doc.length));
	const to = Math.max(from, Math.min(rawTo, doc.length));
	return { from, to };
}
