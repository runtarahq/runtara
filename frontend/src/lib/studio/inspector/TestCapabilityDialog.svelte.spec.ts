import '../../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { BlobRef } from '#lib/api/types.js';
import TestCapabilityDialog from './TestCapabilityDialog.svelte';

const IMG_BLOB: BlobRef = {
	$runtaraBlob: 'blob_img1234567890abcdef1234567890',
	filename: 'chart.png',
	contentType: 'image/png',
	sizeBytes: 16_384
};

describe('TestCapabilityDialog (F13)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('submits capability test inputs, renders output & BlobPreviewList, and handles disabled testing 404', async () => {
		vi.spyOn(core, 'capabilitySchemas').mockResolvedValue({
			agents: [
				{
					id: 'ai-tools',
					name: 'AI Tools',
					description: 'AI capabilities',
					hasSideEffects: false,
					supportsConnections: true,
					integrationIds: ['openai_api_key'],
					capabilities: [
						{
							id: 'text-completion',
							name: 'Text Completion',
							displayName: 'Text Completion',
							description: 'Generate text',
							inputType: 'object',
							inputs: [
								{ name: 'prompt', type: 'string', required: true, displayName: 'Prompt' },
								{ name: 'temperature', type: 'number', required: false, displayName: 'Temperature' }
							],
							output: { type: 'object' },
							hasSideEffects: false,
							isIdempotent: false,
							rateLimited: false
						}
					]
				}
			],
			notFound: []
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_openai',
						title: 'OpenAI Key',
						app: 'OpenAI',
						spaceId: 'sp_top',
						spacePath: 'Acme',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 0,
						credentials: 'API key',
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

		const testSpy = vi
			.spyOn(core, 'testCapability')
			.mockResolvedValueOnce({
				success: true,
				executionTimeMs: 420,
				engine: 'executor',
				output: {
					text: 'Summary ready.',
					attachment: IMG_BLOB
				}
			})
			.mockRejectedValueOnce(new ApiRequestError(404, 'NOT_FOUND', 'Agent testing is not enabled'));

		const screen = await render(TestCapabilityDialog, {
			open: true,
			agentId: 'ai-tools',
			capabilityId: 'text-completion',
			connectionId: 'cn_openai',
			initialInputs: { prompt: 'Summarize Q4' }
		});

		await expect.element(screen.getByTestId('test-cap-input-prompt')).toHaveValue('Summarize Q4');
		await screen.getByTestId('test-capability-run').click();

		await expect.element(screen.getByTestId('test-capability-result')).toBeVisible();
		await expect
			.element(screen.getByTestId('test-capability-result'))
			.toMatchTextContent(/Summary ready\./);
		await expect.element(screen.getByTestId('blob-preview-list')).toBeVisible();
		expect(testSpy).toHaveBeenCalledWith('ai-tools', 'text-completion', {
			connectionId: 'cn_openai',
			input: { prompt: 'Summarize Q4' }
		});

		await screen.getByTestId('test-capability-run').click();
		await expect
			.element(screen.getByTestId('test-capability-error'))
			.toMatchTextContent(/Capability testing is disabled on this server/);

		await screen.unmount();
	});

	it('forwards narrowed RunPermissions when configured in TestCapabilityDialog (R2-8)', async () => {
		vi.spyOn(core, 'capabilitySchemas').mockResolvedValue({
			agents: [
				{
					id: 'http',
					name: 'HTTP',
					description: 'HTTP requests',
					hasSideEffects: false,
					supportsConnections: false,
					integrationIds: [],
					capabilities: [
						{
							id: 'request',
							name: 'Request',
							displayName: 'Request',
							description: 'Make HTTP call',
							inputType: 'object',
							inputs: [{ name: 'url', type: 'string', required: true, displayName: 'URL' }],
							output: { type: 'object' },
							hasSideEffects: false,
							isIdempotent: true,
							rateLimited: false
						}
					]
				}
			],
			notFound: []
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const testSpy = vi.spyOn(core, 'testCapability').mockResolvedValue({
			success: true,
			executionTimeMs: 25,
			output: { status: 200 }
		});

		const screen = await render(TestCapabilityDialog, {
			open: true,
			agentId: 'http',
			capabilityId: 'request',
			initialInputs: { url: 'https://example.com' }
		});

		await screen
			.getByTestId('test-capability-permissions')
			.getByText(/Run permissions/)
			.click();
		await screen.getByRole('radio', { name: 'Narrowed' }).click();
		await screen.getByTestId('permissions-preset').selectOptions('isolated_readonly');
		await screen.getByTestId('test-capability-run').click();

		await expect.poll(() => testSpy.mock.calls.length).toBe(1);
		expect(testSpy.mock.calls[0][2].permissions).toMatchObject({ publicHttp: 'none' });
		await screen.unmount();
	});
});
