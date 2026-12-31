import { describe, expect, it } from 'vitest';
import {
	collectBlobRefs,
	formatBytes,
	isActiveMimeType,
	isBlobRef,
	isInlinePreviewableMime,
	isSafeHttpPreviewUrl,
	resolvePreviewUrl,
	tryParseBlobRefString
} from './blob-ref';

const SAMPLE_BLOB = {
	$runtaraBlob: 'blob_01937c5a12347abc8000abcdef012345',
	filename: 'invoice-2026.pdf',
	contentType: 'application/pdf',
	sizeBytes: 148204,
	sha256: 'a'.repeat(64)
};

describe('blob-ref domain helpers', () => {
	it('recognizes canonical BlobRefs and rejects malformed shapes', () => {
		expect(isBlobRef(SAMPLE_BLOB)).toBe(true);
		expect(
			isBlobRef({ $runtaraBlob: 'not-a-blob', contentType: 'application/pdf', sizeBytes: 1 })
		).toBe(false);
		expect(isBlobRef({ $runtaraBlob: 'blob_01937c5a12347abc8000abcdef012345', sizeBytes: 1 })).toBe(
			false
		);
		expect(isBlobRef(null)).toBe(false);
		expect(isBlobRef('blob_01937c5a12347abc8000abcdef012345')).toBe(false);
	});

	it('recursively collects and deduplicates BlobRefs from nested payloads and JSON strings', () => {
		const second = {
			...SAMPLE_BLOB,
			$runtaraBlob: 'blob_01937c5a12347abc8000abcdef099999',
			filename: 'scan.png',
			contentType: 'image/png'
		};
		const found = collectBlobRefs({
			doc: SAMPLE_BLOB,
			nested: [SAMPLE_BLOB, { attachment: JSON.stringify(second) }],
			plain: 'hello'
		});
		expect(found.map((b) => b.$runtaraBlob)).toEqual([
			SAMPLE_BLOB.$runtaraBlob,
			second.$runtaraBlob
		]);
		expect(tryParseBlobRefString(JSON.stringify(SAMPLE_BLOB))).toEqual(SAMPLE_BLOB);
		expect(tryParseBlobRefString('not json')).toBeNull();
	});

	it('classifies active vs inline-previewable MIME types safely', () => {
		expect(isActiveMimeType('text/html; charset=utf-8')).toBe(true);
		expect(isActiveMimeType('image/svg+xml')).toBe(true);
		expect(isInlinePreviewableMime('text/html')).toBe(false);
		expect(isInlinePreviewableMime('image/svg+xml')).toBe(false);
		expect(isInlinePreviewableMime('application/pdf')).toBe(true);
		expect(isInlinePreviewableMime('image/png')).toBe(true);
		expect(isInlinePreviewableMime('application/octet-stream')).toBe(false);
	});

	it('formats byte counts and resolves safe preview URLs', () => {
		expect(formatBytes(0)).toBe('0 B');
		expect(formatBytes(512)).toBe('512 B');
		expect(formatBytes(1536)).toBe('1.5 KB');
		expect(formatBytes(15 * 1024 * 1024)).toBe('15 MB');
		expect(
			resolvePreviewUrl(
				'/blobs/preview/tok.sig',
				'https://api.example.com',
				'https://blobs.example.com'
			)
		).toBe('https://blobs.example.com/blobs/preview/tok.sig');
		expect(resolvePreviewUrl('https://s3.example.com/signed', 'https://api.example.com')).toBe(
			'https://s3.example.com/signed'
		);
		expect(isSafeHttpPreviewUrl('https://blobs.example.com/blobs/preview/tok')).toBe(true);
		expect(isSafeHttpPreviewUrl('data:text/html,<script>alert(1)</script>')).toBe(false);
		expect(isSafeHttpPreviewUrl('javascript:alert(1)')).toBe(false);
	});
});
