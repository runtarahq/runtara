import '../../routes/layout.css';
import { page as browserPage } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi } from '#lib/api/client.js';
import type { BlobRef, Decision } from '#lib/api/types.js';
import { app } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import DecisionView from './DecisionView.svelte';
import WaitingView from './WaitingView.svelte';

vi.mock('$app/state', () => ({
	page: {
		url: new URL('http://localhost/waiting'),
		params: {}
	}
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn().mockResolvedValue(undefined)
}));

const PDF_BLOB: BlobRef = {
	$runtaraBlob: 'blob_po58213pdf01abcdef0123456789',
	filename: 'PO-58213-Acme-Supply.pdf',
	contentType: 'application/pdf',
	sizeBytes: 184_320
};

const IMG_BLOB: BlobRef = {
	$runtaraBlob: 'blob_po58213img02abcdef0123456789',
	filename: 'packing-slip.png',
	contentType: 'image/png',
	sizeBytes: 48_120
};

function makeAttachmentDecision(blobs: BlobRef[] = [PDF_BLOB]): Decision {
	return {
		id: 'dec_pdf',
		requestId: 'req_pdf',
		runId: 'run_pdf',
		workflowId: 'wf_pdf',
		workflowName: 'Email attachments to RustFS',
		spaceId: 'sp_top',
		spacePath: 'Runtara Demo',
		question: 'Approve purchase order PO-58213 with $540.00 variance?',
		why: 'AI extraction flagged a +3.8% price variance between vendor invoice PDF and ERP PO total.',
		facts: [
			{ label: 'Vendor', value: 'Acme Industrial Supply' },
			...blobs.map((b, i) => ({
				label: i === 0 ? 'Source Invoice PDF' : `Attachment ${i + 1}`,
				value: JSON.stringify(b)
			}))
		],
		questionKey: 'wf_pdf/approve_po',
		factValues: { vendor: 'Acme Industrial Supply' },
		warning: 'Variance exceeds auto-approve threshold ($250).',
		answer: {
			kind: 'choice',
			field: 'decision',
			options: [
				{ value: 'approve', label: 'Approve invoice', effect: 'Posts invoice to ERP.' },
				{ value: 'reject', label: 'Reject invoice', effect: 'Marks PO disputed.' }
			],
			default: 'approve'
		},
		bulk: false,
		assignee: { kind: 'person', personId: 'u1', name: 'Local User' },
		deadline: null,
		askedAt: '2026-12-19T11:00:00Z',
		status: 'open',
		answered: null
	};
}

describe('F12 Side-by-side HITL document preview', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		await browserPage.viewport(1360, 900);
		vi.restoreAllMocks();
		delete window.__RUNTARA_CONFIG__;
		session.me = {
			org_id: 'org_1',
			user_id: 'u1',
			email: 'u1@example.com',
			name: 'Local User',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 'org_1',
			name: 'Runtara Demo',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'UTC',
			host: 'http://localhost',
			me: { id: 'u1', name: 'Local User', initials: 'LU', teamIds: [] }
		};
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(() => {
		liveClient.stop();
		delete window.__RUNTARA_CONFIG__;
	});

	it('pins sandboxed iframe on RUNTARA_BLOB_PREVIEW_ORIGIN, switches attachments, and toggles side-by-side mode', async () => {
		window.__RUNTARA_CONFIG__ = { blobPreviewOrigin: 'https://blobs.example.com' };
		vi.spyOn(core, 'getBlobPreviewUrl').mockImplementation((blobId) =>
			Promise.resolve({
				url: `/blobs/preview/${blobId}`,
				mode: 'engine_proxy',
				expiresAt: '2026-12-20T12:00:00Z',
				contentType: blobId === PDF_BLOB.$runtaraBlob ? 'application/pdf' : 'image/png',
				filename: blobId === PDF_BLOB.$runtaraBlob ? PDF_BLOB.filename : IMG_BLOB.filename,
				activeMime: false
			})
		);

		const screen = await render(DecisionView, {
			decision: makeAttachmentDecision([PDF_BLOB, IMG_BLOB]),
			onsubmit: vi.fn()
		});

		await expect.element(screen.getByTestId('decision-split')).toBeVisible();
		const iframe = screen.getByTestId('hitl-side-preview-iframe');
		await expect.element(iframe).toBeVisible();
		await expect
			.element(iframe)
			.toHaveAttribute('src', `https://blobs.example.com/blobs/preview/${PDF_BLOB.$runtaraBlob}`);
		await expect.element(iframe).toHaveAttribute('sandbox', '');
		await expect.element(iframe).toHaveAttribute('referrerpolicy', 'no-referrer');

		// Switcher changes active previewed attachment
		await screen.getByTestId('hitl-preview-switcher').selectOptions(IMG_BLOB.$runtaraBlob);
		await expect
			.element(iframe)
			.toHaveAttribute('src', `https://blobs.example.com/blobs/preview/${IMG_BLOB.$runtaraBlob}`);

		// Toggle hides and restores side-by-side preview
		await screen.getByTestId('hide-side-preview').click();
		await expect.element(screen.getByTestId('hitl-side-preview')).not.toBeInTheDocument();

		await screen.getByTestId('toggle-side-preview').click();
		await expect.element(screen.getByTestId('hitl-side-preview-iframe')).toBeVisible();

		await screen.unmount();
	});

	it('refuses unsafe preview URL schemes in side-by-side preview', async () => {
		vi.spyOn(core, 'getBlobPreviewUrl').mockResolvedValue({
			url: 'javascript:alert(1)',
			mode: 'engine_proxy',
			expiresAt: '2026-12-20T12:00:00Z',
			contentType: 'application/pdf',
			filename: PDF_BLOB.filename,
			activeMime: false
		});

		const screen = await render(DecisionView, {
			decision: makeAttachmentDecision([PDF_BLOB]),
			onsubmit: vi.fn()
		});

		await expect
			.element(screen.getByTestId('hitl-side-preview-error'))
			.toHaveTextContent('Refused unsafe preview URL scheme.');
		expect(screen.getByTestId('hitl-side-preview-iframe').query()).toBeNull();
		await screen.unmount();
	});

	it('widens WaitingView shell and narrows inbox rail when side-by-side preview is active at 1360x900', async () => {
		vi.spyOn(core, 'getBlobPreviewUrl').mockResolvedValue({
			url: '/blobs/preview/tok',
			mode: 'engine_proxy',
			expiresAt: '2026-12-20T12:00:00Z',
			contentType: 'application/pdf',
			filename: PDF_BLOB.filename,
			activeMime: false
		});
		vi.spyOn(core, 'decisions').mockResolvedValue({
			data: { items: [makeAttachmentDecision([PDF_BLOB])], counts: { me: 1, team: 0 } },
			cursor: '1'
		});

		const screen = await render(WaitingView);
		await expect.element(screen.getByTestId('hitl-side-preview')).toBeVisible();
		const shell = screen.getByTestId('waiting-shell').element();
		expect(shell.className).toContain('max-w-360');
		await screen.unmount();
	});
});
