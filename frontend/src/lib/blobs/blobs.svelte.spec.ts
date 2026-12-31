import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core, management, onboarding } from '#lib/api/client.js';
import type { BlobRef, DryRunResponse, SchemaField } from '#lib/api/types.js';
import { app } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import SettingsView from '#lib/settings/SettingsView.svelte';
import DecisionForm from '#lib/waiting/DecisionForm.svelte';
import BlobPreviewList from './BlobPreviewList.svelte';
import BlobUploadField from './BlobUploadField.svelte';
import DryRunDialog from './DryRunDialog.svelte';

const PDF_BLOB: BlobRef = {
	$runtaraBlob: 'blob_0123456789abcdef0123456789abcdef',
	filename: 'invoice-42.pdf',
	contentType: 'application/pdf',
	sizeBytes: 24_576
};

const SVG_BLOB: BlobRef = {
	$runtaraBlob: 'blob_fedcba9876543210fedcba9876543210',
	filename: 'vector.svg',
	contentType: 'image/svg+xml',
	sizeBytes: 1_024
};

describe('Blob UI components', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	afterEach(() => {
		delete window.__RUNTARA_CONFIG__;
	});

	it('BlobUploadField uploads selected file via core.uploadBlob and allows removal', async () => {
		const uploadSpy = vi.spyOn(core, 'uploadBlob').mockResolvedValue(PDF_BLOB);
		const box = $state<{ value: unknown }>({ value: null });

		const screen = await render(BlobUploadField, {
			get value() {
				return box.value;
			},
			set value(v: unknown) {
				box.value = v;
			}
		});

		const fileInput = screen.getByTestId('blob-file-input').element() as HTMLInputElement;
		const dt = new DataTransfer();
		dt.items.add(new File(['%PDF-1.4'], 'invoice-42.pdf', { type: 'application/pdf' }));
		fileInput.files = dt.files;
		fileInput.dispatchEvent(new Event('change', { bubbles: true }));

		await expect.element(screen.getByTestId('blob-upload-selected')).toBeVisible();
		await expect.element(screen.getByText('invoice-42.pdf')).toBeVisible();
		expect(uploadSpy).toHaveBeenCalledTimes(1);
		expect(box.value).toEqual(PDF_BLOB);

		await screen.getByTestId('blob-clear-btn').click();
		await expect.element(screen.getByText('No file selected')).toBeVisible();
		expect(box.value).toBeNull();
		await screen.unmount();
	});

	it('BlobPreviewList embeds PDF in sandboxed iframe on RUNTARA_BLOB_PREVIEW_ORIGIN and never embeds SVG', async () => {
		window.__RUNTARA_CONFIG__ = {
			blobPreviewOrigin: 'https://blobs.example.com'
		};
		vi.spyOn(core, 'getBlobPreviewUrl').mockImplementation((blobId) => {
			if (blobId === PDF_BLOB.$runtaraBlob) {
				return Promise.resolve({
					url: '/blobs/preview/token_pdf',
					mode: 'engine_proxy',
					expiresAt: '2026-12-16T18:00:00Z',
					contentType: 'application/pdf',
					filename: 'invoice-42.pdf',
					activeMime: false
				});
			}
			return Promise.resolve({
				url: '/blobs/preview/token_svg',
				mode: 'engine_proxy',
				expiresAt: '2026-12-16T18:00:00Z',
				contentType: 'image/svg+xml',
				filename: 'vector.svg',
				activeMime: true
			});
		});
		const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null);

		const screen = await render(BlobPreviewList, {
			blobs: [PDF_BLOB, SVG_BLOB],
			heading: 'ATTACHMENTS'
		});

		// PDF gets a Preview button; SVG only gets Download (no inline Preview).
		const previewBtns = screen.getByTestId('blob-preview-btn');
		await expect.element(previewBtns).toBeVisible();
		await previewBtns.click();

		const iframe = screen.getByTestId('blob-preview-iframe');
		await expect.element(iframe).toBeVisible();
		await expect
			.element(iframe)
			.toHaveAttribute('src', 'https://blobs.example.com/blobs/preview/token_pdf');
		await expect.element(iframe).toHaveAttribute('sandbox', '');
		await expect.element(iframe).toHaveAttribute('referrerpolicy', 'no-referrer');

		// Close preview dialog and click Download on SVG -> opens in new tab, never inline.
		await screen.getByRole('button', { name: 'Close' }).click();
		await screen.getByRole('button', { name: 'Download' }).click();
		expect(openSpy).toHaveBeenCalledWith(
			'https://blobs.example.com/blobs/preview/token_svg',
			'_blank',
			'noopener,noreferrer'
		);
		await screen.unmount();
	});

	it('DryRunDialog adds blobFixtures, inserts BlobRef into data, and submits dryRunWorkflow', async () => {
		const drySpy = vi.spyOn(core, 'dryRunWorkflow').mockResolvedValue({
			status: 'completed',
			output: { extracted: 'Total $100' },
			trace: [{ key: 'step_1', kind: 'agent', mocked: 'fixture', input: {} }],
			warnings: ['Synthesized unmocked output for step_2'],
			clock: 1700000000000,
			compileMs: 12,
			execMs: 4
		});

		const screen = await render(DryRunDialog, {
			open: true,
			source: '(defworkflow w [] :ok)',
			initialData: {}
		});

		await screen.getByTestId('dry-run-add-fixture').click();
		await expect.element(screen.getByTestId('dry-run-fixture-row')).toBeVisible();

		await screen.getByTestId('dry-run-fixture-text').fill('Invoice #42 total $100');
		await screen.getByTestId('dry-run-fixture-insert').click();

		const dataTextarea = screen.getByTestId('dry-run-data').element() as HTMLTextAreaElement;
		expect(dataTextarea.value).toContain('$runtaraBlob');

		await screen.getByTestId('dry-run-submit-btn').click();
		await expect.element(screen.getByTestId('dry-run-result')).toBeVisible();
		await expect
			.element(screen.getByTestId('dry-run-status'))
			.toHaveTextContent('Status: completed');
		await expect
			.element(screen.getByTestId('dry-run-clock'))
			.toHaveTextContent('clock 2023-11-14T22:13:20.000Z');
		await expect.element(screen.getByTestId('dry-run-warnings')).toBeVisible();
		expect(screen.getByTestId('dry-run-warnings').element().textContent).toContain(
			'Synthesized unmocked output for step_2'
		);
		expect(drySpy).toHaveBeenCalledTimes(1);
		const call = drySpy.mock.calls[0][0];
		expect(call.blobFixtures).toBeDefined();
		expect(Object.keys(call.blobFixtures ?? {})).toHaveLength(1);
		await screen.unmount();
	});

	it('DryRunDialog renders failed status, error location (stepId/line/col), and guards missing trace/output', async () => {
		vi.spyOn(core, 'dryRunWorkflow').mockResolvedValue({
			status: 'failed',
			output: null,
			error: {
				code: 'STEP_FAILED',
				message: 'HTTP 502 from upstream',
				stepId: 'fetch-order',
				line: 12,
				col: 4
			},
			warnings: [],
			clock: 1700000000000,
			compileMs: 5,
			execMs: 9
		} as unknown as DryRunResponse);

		const screen = await render(DryRunDialog, {
			open: true,
			source: '(defworkflow w [] :ok)',
			initialData: {}
		});

		await screen.getByTestId('dry-run-submit-btn').click();
		await expect.element(screen.getByTestId('dry-run-result')).toBeVisible();
		await expect.element(screen.getByTestId('dry-run-status')).toHaveTextContent('Status: failed');
		await expect.element(screen.getByTestId('dry-run-result-error')).toBeVisible();
		const errText = screen.getByTestId('dry-run-result-error').element().textContent ?? '';
		expect(errText).toContain('STEP_FAILED: HTTP 502 from upstream');
		expect(errText).toContain('step fetch-order · line 12:4');
		await expect.element(screen.getByTestId('dry-run-warnings')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('DryRunDialog lists the steps that call apps, each with its own answer, and sends only the ticked ones (SYN-978)', async () => {
		vi.spyOn(core, 'dryRunPrepare').mockResolvedValue({
			effects: [
				{ key: 'fetch-order', kind: 'agent', capability: 'http/http-request', line: 4 },
				{ key: 'notify', kind: 'agent', capability: 'slack/post-message', line: 9 }
			],
			mocks: { 'fetch-order': { status: 200, body: { id: 'ord-1' } }, notify: { ok: true } }
		});
		const drySpy = vi.spyOn(core, 'dryRunWorkflow').mockResolvedValue({
			status: 'completed',
			output: {},
			trace: [],
			warnings: [],
			clock: 1700000000000,
			compileMs: 1,
			execMs: 1
		});
		const screen = await render(DryRunDialog, {
			open: true,
			source: '(defworkflow w [] :ok)',
			initialData: {}
		});
		await screen.getByTestId('dry-run-prepare-btn').click();
		const rows = screen.getByTestId('dry-run-mock-row');
		await expect.element(rows.nth(1)).toBeVisible();
		expect(rows.elements()).toHaveLength(2);
		const firstRow = rows.nth(0).element().textContent?.replace(/\s+/g, ' ') ?? '';
		expect(firstRow).toContain('fetch-order');
		expect(firstRow).toContain('http request · http');

		// Edit the first answer, leave the second step to "Unmocked effects".
		await rows.nth(0).getByTestId('dry-run-mock-answer').fill('{"status": 404}');
		await rows.nth(1).getByTestId('dry-run-mock-use').click();
		await screen.getByTestId('dry-run-submit-btn').click();
		await expect.poll(() => drySpy.mock.calls.length).toBe(1);
		expect(drySpy.mock.calls[0][0].mocks).toEqual({ 'fetch-order': { status: 404 } });
		await screen.unmount();
	});

	it('DryRunDialog names the step whose answer is not valid JSON', async () => {
		vi.spyOn(core, 'dryRunPrepare').mockResolvedValue({
			effects: [{ key: 'fetch-order', kind: 'agent', capability: 'http/http-request' }],
			mocks: { 'fetch-order': {} }
		});
		const drySpy = vi.spyOn(core, 'dryRunWorkflow');
		const screen = await render(DryRunDialog, { open: true, source: '(defworkflow w [] :ok)' });
		await screen.getByTestId('dry-run-prepare-btn').click();
		await screen.getByTestId('dry-run-mock-answer').fill('{oops');
		await screen.getByTestId('dry-run-submit-btn').click();
		await expect
			.element(screen.getByTestId('dry-run-error'))
			.toHaveTextContent('The answer for fetch-order must be valid JSON.');
		expect(drySpy).not.toHaveBeenCalled();
		await screen.unmount();
	});

	it('DryRunDialog handles empty dryRunPrepare response without TypeError', async () => {
		vi.spyOn(core, 'dryRunPrepare').mockResolvedValue({});
		const screen = await render(DryRunDialog, { open: true, source: '(defworkflow w [] :ok)' });
		await screen.getByTestId('dry-run-prepare-btn').click();
		await expect.element(screen.getByTestId('dry-run-mocks-none')).toBeVisible();
		await screen.unmount();
	});

	it('DryRunDialog sends clock, variables, state, and timeoutSecs and renders trace iteration/line and inputCheck/outputCheck (R2-8)', async () => {
		const drySpy = vi.spyOn(core, 'dryRunWorkflow').mockResolvedValue({
			status: 'completed',
			output: { ok: true },
			trace: [
				{
					key: 'step_loop',
					kind: 'agent',
					iteration: 2,
					line: 14,
					input: {},
					inputCheck: ['Missing optional header'],
					output: {},
					outputCheck: ['Extra field ignored'],
					mocked: 'synthesized'
				}
			],
			warnings: [],
			clock: 1700000000000,
			compileMs: 2,
			execMs: 3
		});

		const screen = await render(DryRunDialog, {
			open: true,
			source: '(defworkflow w [] :ok)',
			initialData: { orderId: 'o1' }
		});

		await screen.getByTestId('dry-run-advanced').getByText('ADVANCED OPTIONS').click();
		await screen.getByTestId('dry-run-clock-input').fill('1700000000000');
		await screen.getByTestId('dry-run-timeout').fill('45');
		await screen.getByTestId('dry-run-variables').fill('{"env":"staging"}');
		await screen.getByTestId('dry-run-state').fill('{"stepCount":3}');
		await screen.getByTestId('dry-run-submit-btn').click();

		await expect.poll(() => drySpy.mock.calls.length).toBe(1);
		expect(drySpy.mock.calls[0][0]).toMatchObject({
			clock: 1700000000000,
			timeoutSecs: 45,
			variables: { env: 'staging' },
			state: { stepCount: 3 }
		});

		const traceRow = screen.getByTestId('dry-run-trace-row');
		await expect.element(traceRow).toMatchTextContent(/step_loop.*iter 2.*line 14/);
		await expect
			.element(screen.getByTestId('dry-run-trace-input-check'))
			.toHaveTextContent('input check: Missing optional header');
		await expect
			.element(screen.getByTestId('dry-run-trace-output-check'))
			.toHaveTextContent('output check: Extra field ignored');

		await screen.unmount();
	});

	it('DecisionForm renders BlobUploadField for schema fields of type file', async () => {
		const schema: Record<string, SchemaField> = {
			signedDoc: { type: 'file', label: 'Signed contract', required: true }
		};
		const values: Record<string, unknown> = $state({});
		const screen = await render(DecisionForm, {
			schema,
			get values() {
				return values;
			}
		});

		await expect.element(screen.getByText('Signed contract')).toBeVisible();
		await expect.element(screen.getByTestId('blob-upload-field')).toBeVisible();
		await screen.unmount();
	});

	it('SettingsView saves BYO workspace blob storage configuration', async () => {
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'owner@acme.example',
			name: 'Owner',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 't1',
			name: 'Acme',
			description: 'Outdoor gear.',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'https://acme.runtara.com',
			me: { id: 'u1', name: 'Owner', initials: 'OW', teamIds: [] }
		};
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [] });
		vi.spyOn(management, 'apiKeys').mockResolvedValue([]);
		vi.spyOn(onboarding, 'aiTool').mockResolvedValue({
			data: {
				tool: null,
				status: 'none',
				mcpAddress: 'https://acme.runtara.com/mcp',
				connectedAt: null
			},
			cursor: '1'
		});
		vi.spyOn(core, 'getTenantBlobConfig').mockResolvedValue({
			storageMode: 'platform_scratch',
			connectionId: null,
			bucket: null,
			prefix: null,
			ttlPolicy: 'retain'
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'conn_s3_prod',
						title: 'Acme S3 Archive',
						app: 's3_compatible',
						spaceId: 'sp_top',
						spacePath: 'Acme',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 0,
						credentials: 'sealed',
						health: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				],
				number: 0,
				size: 200,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});
		const putSpy = vi.spyOn(core, 'putTenantBlobConfig').mockResolvedValue({
			storageMode: 'byo_connection',
			connectionId: 'conn_s3_prod',
			bucket: 'acme-documents',
			prefix: 'runtara/blobs',
			ttlPolicy: 'retain'
		});

		const screen = await render(SettingsView);
		await expect.element(screen.getByTestId('settings-blob-storage')).toBeVisible();

		await screen.getByTestId('blob-storage-mode').selectOptions('byo_connection');
		await screen.getByTestId('blob-storage-connection').selectOptions('conn_s3_prod');
		await screen.getByTestId('blob-storage-bucket').fill('acme-documents');
		await screen.getByTestId('blob-storage-prefix').fill('runtara/blobs');
		await screen.getByTestId('blob-storage-ttl').selectOptions('retain');
		await screen.getByTestId('save-blob-storage').click();

		expect(putSpy).toHaveBeenCalledWith({
			storageMode: 'byo_connection',
			connectionId: 'conn_s3_prod',
			bucket: 'acme-documents',
			prefix: 'runtara/blobs',
			ttlPolicy: 'retain'
		});
		await expect.element(screen.getByTestId('blob-storage-saved')).toBeVisible();
		await screen.unmount();
	});
});
