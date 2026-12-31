// Canonical opaque BlobRef detection, formatting, and safety helpers matching
// crates/runtara-dsl/src/blob_ref.rs and crates/runtara-server/src/api/services/blob_host.rs.
import type { BlobRef } from '#lib/api/types.js';

export const BLOB_REF_SENTINEL_KEY = '$runtaraBlob' as const;

const BLOB_ID_RE = /^blob_[0-9a-zA-Z_-]{8,128}$/;

const ACTIVE_MIME_TYPES = new Set([
	'text/html',
	'image/svg+xml',
	'application/xhtml+xml',
	'application/javascript',
	'text/javascript',
	'application/x-javascript',
	'text/xml',
	'application/xml'
]);

const SAFE_INLINE_PREVIEW_MIMES = new Set([
	'application/pdf',
	'image/png',
	'image/jpeg',
	'image/webp',
	'image/gif',
	'text/plain'
]);

/** Storage integration IDs supported for Tier 2 BYO workspace blob storage. */
export const BLOB_STORAGE_INTEGRATION_IDS = new Set([
	's3_compatible',
	'aws_credentials',
	'azure_blob_storage',
	'gcs'
]);

const BLOB_STORAGE_APP_NAMES = new Set([
	's3_compatible',
	's3-compatible storage',
	's3 compatible',
	's3',
	'aws_credentials',
	'aws credentials',
	'aws',
	'azure_blob_storage',
	'azure blob storage',
	'gcs',
	'google cloud storage'
]);

/** Whether a connection summary's `app` (integration ID or display name) can back Tier 2 blob storage. */
export function isBlobStorageConnectionApp(app: string): boolean {
	const normalized = app.trim().toLowerCase();
	return BLOB_STORAGE_INTEGRATION_IDS.has(normalized) || BLOB_STORAGE_APP_NAMES.has(normalized);
}

export function baseMediaType(contentType: string): string {
	return contentType.split(';', 1)[0]?.trim().toLowerCase() ?? '';
}

/** Whether a MIME type is active/executable and must NEVER be rendered inline in an iframe. */
export function isActiveMimeType(contentType: string): boolean {
	return ACTIVE_MIME_TYPES.has(baseMediaType(contentType));
}

/** Whether a MIME type can be safely previewed in a sandboxed iframe on RUNTARA_BLOB_PREVIEW_ORIGIN. */
export function isInlinePreviewableMime(contentType: string): boolean {
	const media = baseMediaType(contentType);
	return !ACTIVE_MIME_TYPES.has(media) && SAFE_INLINE_PREVIEW_MIMES.has(media);
}

/** Type guard for a canonical `{ "$runtaraBlob": "blob_...", ... }` handle. */
export function isBlobRef(value: unknown): value is BlobRef {
	if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
	const rec = value as Record<string, unknown>;
	const id = rec[BLOB_REF_SENTINEL_KEY];
	if (typeof id !== 'string' || !BLOB_ID_RE.test(id)) return false;
	if (typeof rec.contentType !== 'string' || !rec.contentType.trim()) return false;
	if (typeof rec.sizeBytes !== 'number' || !Number.isFinite(rec.sizeBytes) || rec.sizeBytes < 0)
		return false;
	if (rec.filename !== undefined && rec.filename !== null && typeof rec.filename !== 'string')
		return false;
	if (rec.sha256 !== undefined && rec.sha256 !== null && typeof rec.sha256 !== 'string')
		return false;
	return true;
}

/** Parse a JSON string that may represent a canonical BlobRef (e.g. a serialized fact value). */
export function tryParseBlobRefString(value: string): BlobRef | null {
	const trimmed = value.trim();
	if (!trimmed.startsWith('{') || !trimmed.includes(BLOB_REF_SENTINEL_KEY)) return null;
	try {
		const parsed: unknown = JSON.parse(trimmed);
		return isBlobRef(parsed) ? parsed : null;
	} catch {
		return null;
	}
}

/**
 * Recursively collect all unique canonical BlobRef objects inside an arbitrary JSON value
 * (inputs, step outputs, run output, or decision facts), preserving first-seen order.
 */
export function collectBlobRefs(value: unknown, maxDepth = 16): BlobRef[] {
	const out: BlobRef[] = [];
	const seen = new Set<string>();

	const visit = (v: unknown, depth: number) => {
		if (depth > maxDepth || v === null || v === undefined) return;
		if (typeof v === 'string') {
			const parsed = tryParseBlobRefString(v);
			if (parsed && !seen.has(parsed.$runtaraBlob)) {
				seen.add(parsed.$runtaraBlob);
				out.push(parsed);
			}
			return;
		}
		if (Array.isArray(v)) {
			for (const item of v) visit(item, depth + 1);
			return;
		}
		if (typeof v === 'object') {
			if (isBlobRef(v)) {
				if (!seen.has(v.$runtaraBlob)) {
					seen.add(v.$runtaraBlob);
					out.push(v);
				}
				return;
			}
			for (const child of Object.values(v as Record<string, unknown>)) {
				visit(child, depth + 1);
			}
		}
	};

	visit(value, 0);
	return out;
}

/** Human-readable byte size ("0 B", "14.2 KB", "12.5 MB", "1.1 GB"). */
export function formatBytes(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes < 0) return '0 B';
	if (bytes < 1024) return `${Math.round(bytes)} B`;
	const units = ['KB', 'MB', 'GB', 'TB'];
	let val = bytes / 1024;
	let i = 0;
	while (val >= 1024 && i < units.length - 1) {
		val /= 1024;
		i++;
	}
	return `${val >= 10 ? val.toFixed(0) : val.toFixed(1)} ${units[i]}`;
}

/** Resolve a server preview URL against an API base URL when it is path-relative (`/blobs/preview/...`). */
export function resolvePreviewUrl(
	rawUrl: string,
	apiBase: string,
	previewOrigin?: string | null
): string {
	if (/^https?:\/\//i.test(rawUrl)) return rawUrl;
	const base = (previewOrigin || apiBase || '').replace(/\/$/, '');
	if (!base) return rawUrl;
	return rawUrl.startsWith('/') ? `${base}${rawUrl}` : `${base}/${rawUrl}`;
}

/** Validate that a preview URL uses http(s) (never javascript: or data:). */
export function isSafeHttpPreviewUrl(rawUrl: string): boolean {
	if (rawUrl.startsWith('/')) return true;
	try {
		const parsed = new URL(rawUrl);
		return parsed.protocol === 'https:' || parsed.protocol === 'http:';
	} catch {
		return false;
	}
}
