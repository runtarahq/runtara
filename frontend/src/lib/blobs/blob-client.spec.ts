import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, configureRequests, core, setApiBase } from '#lib/api/client.js';
import type { BlobRef, SchemaField } from '#lib/api/types.js';
import { isBlobStorageConnectionApp } from '#lib/domain/blob-ref.js';
import { buildFormPayload, validateFormValues } from '#lib/domain/decisions.js';

const SAMPLE_BLOB: BlobRef = {
	$runtaraBlob: 'blob_0123456789abcdef0123456789abcdef',
	filename: 'invoice.pdf',
	contentType: 'application/pdf',
	sizeBytes: 12_345,
	sha256: 'deadbeef'
};

describe('Blob & dry-run API client', () => {
	beforeEach(() => {
		setApiBase('https://api.example.com');
		configureRequests({
			tenant: 'org_acme',
			strip: false,
			token: () => Promise.resolve('tok_test'),
			onUnauthorized: undefined,
			onUnavailable: undefined,
			onLimit: undefined
		});
	});

	afterEach(() => {
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('executes 3-step engine_proxy upload (upload-init -> PUT content -> commit)', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						blobId: SAMPLE_BLOB.$runtaraBlob,
						uploadMode: 'engine_proxy',
						uploadUrl: `/api/runtime/blobs/${SAMPLE_BLOB.$runtaraBlob}/content`,
						maxBytes: 10_000_000,
						expiresAt: '2026-12-16T18:00:00Z'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(new Response(null, { status: 200 }))
			.mockResolvedValueOnce(new Response(JSON.stringify(SAMPLE_BLOB), { status: 200 }));
		vi.stubGlobal('fetch', fetchMock);

		const file = new File(['%PDF-1.4 sample'], 'invoice.pdf', { type: 'application/pdf' });
		const ref = await core.uploadBlob(file);

		expect(ref).toEqual(SAMPLE_BLOB);
		expect(fetchMock).toHaveBeenCalledTimes(3);

		// Step 1: upload-init
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/blobs/upload-init'
		);
		// Step 2: engine_proxy content PUT carries Bearer auth
		expect(fetchMock.mock.calls[1][0]).toBe(
			`https://api.example.com/api/runtime/org_acme/blobs/${SAMPLE_BLOB.$runtaraBlob}/content`
		);
		expect((fetchMock.mock.calls[1][1] as RequestInit).method).toBe('PUT');
		expect((fetchMock.mock.calls[1][1] as RequestInit).headers).toMatchObject({
			Authorization: 'Bearer tok_test',
			'Content-Type': 'application/pdf'
		});
		// Step 3: commit
		expect(fetchMock.mock.calls[2][0]).toBe(
			`https://api.example.com/api/runtime/org_acme/blobs/${SAMPLE_BLOB.$runtaraBlob}/commit`
		);
	});

	it('executes presigned_put upload directly to object store without Authorization header', async () => {
		const presignedUrl = 'https://bucket.s3.eu-central-1.amazonaws.com/key?X-Amz-Signature=abc';
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						blobId: SAMPLE_BLOB.$runtaraBlob,
						uploadMode: 'presigned_put',
						uploadUrl: presignedUrl,
						maxBytes: 10_000_000,
						expiresAt: '2026-12-16T18:00:00Z'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(new Response(null, { status: 200 }))
			.mockResolvedValueOnce(new Response(JSON.stringify(SAMPLE_BLOB), { status: 200 }));
		vi.stubGlobal('fetch', fetchMock);

		const file = new File(['%PDF-1.4 sample'], 'invoice.pdf', { type: 'application/pdf' });
		const ref = await core.uploadBlob(file);

		expect(ref).toEqual(SAMPLE_BLOB);
		expect(fetchMock.mock.calls[1][0]).toBe(presignedUrl);
		const putHeaders = (fetchMock.mock.calls[1][1] as RequestInit).headers as Record<
			string,
			string
		>;
		expect(putHeaders.Authorization).toBeUndefined();
		expect(putHeaders['Content-Type']).toBe('application/pdf');
	});

	it('calls getBlobPreviewUrl, getTenantBlobConfig, putTenantBlobConfig, and dryRunWorkflow', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						url: 'https://preview.example.com/blobs/preview/tok',
						mode: 'engine_proxy',
						expiresAt: '2026-12-16T18:00:00Z',
						contentType: 'application/pdf',
						filename: 'invoice.pdf',
						activeMime: false
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						storageMode: 'platform_scratch',
						connectionId: null,
						bucket: null,
						prefix: null,
						ttlPolicy: 'retain'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						storageMode: 'byo_connection',
						connectionId: 'conn_s3_1',
						bucket: 'acme-docs',
						prefix: 'runtara',
						ttlPolicy: 'retain'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: {
							status: 'completed',
							output: { ok: true },
							trace: [],
							warnings: [],
							clock: 1700000000000,
							compileMs: 1,
							execMs: 1
						}
					}),
					{ status: 200 }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		const preview = await core.getBlobPreviewUrl(SAMPLE_BLOB.$runtaraBlob);
		expect(preview.activeMime).toBe(false);
		expect(fetchMock.mock.calls[0][0]).toBe(
			`https://api.example.com/api/runtime/org_acme/blobs/${SAMPLE_BLOB.$runtaraBlob}/preview-url`
		);

		const cfg = await core.getTenantBlobConfig();
		expect(cfg.storageMode).toBe('platform_scratch');
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workspace/blob-storage'
		);

		const updated = await core.putTenantBlobConfig({
			storageMode: 'byo_connection',
			connectionId: 'conn_s3_1',
			bucket: 'acme-docs',
			prefix: 'runtara',
			ttlPolicy: 'retain'
		});
		expect(updated.bucket).toBe('acme-docs');
		expect((fetchMock.mock.calls[2][1] as RequestInit).method).toBe('PUT');

		const dry = await core.dryRunWorkflow({
			source: '(defworkflow t [] {:ok true})',
			data: { doc: SAMPLE_BLOB },
			blobFixtures: {
				[SAMPLE_BLOB.$runtaraBlob]: {
					filename: 'invoice.pdf',
					contentType: 'application/pdf',
					sizeBytes: 42,
					contentText: 'Invoice #1'
				}
			}
		});
		expect(dry.status).toBe('completed');
		expect(dry.clock).toBe(1700000000000);
		expect(dry.warnings).toEqual([]);
		expect(fetchMock.mock.calls[3][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/dry-run'
		);
		const rawBody = (fetchMock.mock.calls[3][1] as RequestInit).body;
		const body = JSON.parse(typeof rawBody === 'string' ? rawBody : '') as {
			blobFixtures?: Record<string, unknown>;
		};
		expect(body.blobFixtures?.[SAMPLE_BLOB.$runtaraBlob]).toBeDefined();
	});

	it('unwraps { success: true, data } for dryRunPrepare and throws ApiRequestError on error envelopes', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: {
							input: {},
							output: {},
							variables: {},
							effects: [
								{
									key: 'fetch-order',
									kind: 'agent',
									capability: 'http/http-request',
									line: 4,
									col: 2,
									inLoop: [],
									inChild: null
								}
							],
							mocks: { 'fetch-order': { status: 200 } }
						}
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: false,
						error: 'COMPILE_ERROR',
						code: 'COMPILE_ERROR',
						message: 'Syntax error in workflow'
					}),
					{ status: 400 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: false,
						error: 'DRY_RUN_FAILED',
						code: 'DRY_RUN_FAILED',
						message: 'Execution timed out'
					}),
					{ status: 422 }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		const prep = await core.dryRunPrepare({ source: '(defworkflow w [] :ok)' });
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/dry-run/prepare'
		);
		expect(prep.effects).toHaveLength(1);
		expect(prep.effects?.[0].key).toBe('fetch-order');
		expect(prep.mocks).toEqual({ 'fetch-order': { status: 200 } });

		await expect(core.dryRunPrepare({ source: '(broken' })).rejects.toSatisfy(
			(err: unknown) =>
				err instanceof ApiRequestError &&
				err.status === 400 &&
				err.code === 'COMPILE_ERROR' &&
				err.message === 'Syntax error in workflow'
		);

		await expect(core.dryRunWorkflow({ source: '(defworkflow w [] :ok)' })).rejects.toSatisfy(
			(err: unknown) =>
				err instanceof ApiRequestError &&
				err.status === 422 &&
				err.code === 'DRY_RUN_FAILED' &&
				err.message === 'Execution timed out'
		);
	});

	it('validates decision file fields against canonical BlobRef shape', () => {
		const schema: Record<string, SchemaField> = {
			attachment: { type: 'file', label: 'Signed contract', required: true }
		};
		expect(validateFormValues(schema, {})).toEqual({
			attachment: 'Signed contract is required.'
		});
		expect(validateFormValues(schema, { attachment: 'not-a-blob' })).toEqual({
			attachment: 'Signed contract must be an uploaded file.'
		});
		expect(validateFormValues(schema, { attachment: SAMPLE_BLOB })).toEqual({});
		expect(buildFormPayload(schema, { attachment: SAMPLE_BLOB })).toEqual({
			attachment: SAMPLE_BLOB
		});
	});

	it('recognizes storage connection app identifiers and display names', () => {
		expect(isBlobStorageConnectionApp('s3_compatible')).toBe(true);
		expect(isBlobStorageConnectionApp('S3-Compatible Storage')).toBe(true);
		expect(isBlobStorageConnectionApp('azure_blob_storage')).toBe(true);
		expect(isBlobStorageConnectionApp('Google Cloud Storage')).toBe(true);
		expect(isBlobStorageConnectionApp('slack')).toBe(false);
	});
});
