import '../../routes/layout.css';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { ConnectionSummary, SchemaField } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import RunNowDialog from './RunNowDialog.svelte';
import type { RunPlan } from './run-plan';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

const noLabel = { asks: false, required: false, hint: '' };

function plan(inputs: Record<string, SchemaField>, label = noLabel): RunPlan {
	return { version: 4, inputs, label };
}

function conn(id: string, title: string, app: string): ConnectionSummary {
	return {
		id,
		title,
		app,
		spaceId: 'top',
		spacePath: '/',
		tags: [],
		shares: [],
		owner: null,
		usedBy: 0,
		credentials: 'Key sealed',
		health: { tone: 'ok', text: 'Healthy' },
		needsAttention: false,
		status: 'active' as ConnectionSummary['status'],
		validUntil: null
	};
}

const blob = {
	$runtaraBlob: 'blob_abcdefgh1234',
	contentType: 'application/pdf',
	sizeBytes: 2048,
	filename: 'invoice.pdf'
};

// One field of each kind runtara accepts.
const EVERY_KIND: Record<string, SchemaField> = {
	note: { type: 'string', format: 'textarea', required: true, order: 1 },
	amount: { type: 'number', format: 'currency', required: true, order: 2 },
	urgent: { type: 'boolean', required: true, order: 3 },
	priority: {
		type: 'string',
		required: true,
		order: 4,
		enum: ['low', 'high'],
		enumOptions: [
			{ value: 'low', label: 'Low' },
			{ value: 'high', label: 'High', description: 'Someone looks today.' }
		]
	},
	invoice: { type: 'file', required: true, order: 5 },
	store: { type: 'connection', integration: 's3_compatible', required: true, order: 6 },
	address: {
		type: 'object',
		required: true,
		order: 7,
		properties: { city: { type: 'string', required: true }, zip: { type: 'string' } }
	},
	lines: {
		type: 'array',
		required: true,
		order: 8,
		items: {
			type: 'object',
			label: 'Line',
			properties: {
				sku: { type: 'string', required: true },
				qty: { type: 'integer', required: true }
			}
		}
	},
	email: { type: 'string', format: 'email', order: 9 },
	due: { type: 'string', format: 'date', order: 10 },
	count: { type: 'integer', order: 11 },
	tags: { type: 'array', items: { type: 'string' }, order: 12 },
	extra: { type: 'object', order: 13 }
};

describe('RunNowDialog', () => {
	beforeEach(async () => {
		mockGoto.mockClear();
		vi.restoreAllMocks();
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					{
						id: 'top',
						name: 'Acme',
						slug: '',
						parentId: null,
						dimensionId: null,
						path: [],
						icon: null,
						createdAt: '2026-01-01T00:00:00Z'
					}
				],
				dimensions: []
			},
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					conn('c_s3', 'Archive bucket', 'S3-Compatible Storage'),
					conn('c_ai', 'Local model', 'OpenAI-compatible API')
				]
			},
			cursor: '1'
		} as Awaited<ReturnType<typeof core.connections>>);
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			success: true,
			count: 2,
			connectionTypes: [
				{
					integrationId: 's3_compatible',
					displayName: 'S3-Compatible Storage',
					formDefinition: {}
				},
				{
					integrationId: 'openai_compatible',
					displayName: 'OpenAI-compatible API',
					formDefinition: {}
				}
			]
		});
	});

	it('asks for every kind of input and sends each as its type', async () => {
		vi.spyOn(core, 'uploadBlob').mockResolvedValue(blob);
		const execute = vi
			.spyOn(core, 'executeWorkflow')
			.mockResolvedValue({ instanceId: 'run_1' } as Awaited<
				ReturnType<typeof core.executeWorkflow>
			>);
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Invoice intake',
			plan: plan(EVERY_KIND)
		});

		await page.getByLabelText('Note').fill('Check the totals');
		await page.getByLabelText('Amount').fill('12.5');
		await page.getByRole('switch', { name: 'Urgent' }).click();
		await page.getByLabelText('Priority').selectOptions('High');
		await expect.element(page.getByText('Someone looks today.')).toBeVisible();
		await page
			.getByTestId('blob-file-input')
			.upload(new File(['%PDF'], 'invoice.pdf', { type: 'application/pdf' }));
		await expect.element(page.getByTestId('blob-upload-selected')).toBeVisible();

		// Only connections of the app the input names are offered.
		const store = page.getByLabelText('Store');
		await expect.element(store).toBeVisible();
		const offered = [...(store.element() as HTMLSelectElement).options].map((o) => o.text);
		expect(offered).toEqual(['Pick a connection…', 'Archive bucket · S3-Compatible Storage']);
		await store.selectOptions('Archive bucket · S3-Compatible Storage');

		await page.getByLabelText('City').fill('Lviv');
		await page.getByLabelText('SKU').fill('A-1');
		await page.getByLabelText('Qty').fill('2');
		await page.getByRole('button', { name: '+ Add another line' }).click();
		await page.getByLabelText('SKU').nth(1).fill('B-2');
		await page.getByLabelText('Qty').nth(1).fill('5');

		await page.getByTestId('run-inputs-more').click();
		await page.getByLabelText('Email').fill('ap@acme.example');
		await page.getByLabelText('Due').fill('2026-12-31');
		await page.getByLabelText('Count').fill('3');
		await page.getByRole('button', { name: '+ Add an item' }).click();
		await page.getByLabelText('Tags 1').fill('rush');
		await page.getByLabelText('Extra').fill('{"source": "test"}');

		await page.getByRole('button', { name: 'Start the run' }).click();

		await vi.waitFor(() => expect(execute).toHaveBeenCalledTimes(1));
		expect(execute).toHaveBeenCalledWith(
			'wf_1',
			{
				inputs: {
					data: {
						note: 'Check the totals',
						amount: 12.5,
						urgent: true,
						priority: 'high',
						invoice: blob,
						store: 'c_s3',
						address: { city: 'Lviv' },
						lines: [
							{ sku: 'A-1', qty: 2 },
							{ sku: 'B-2', qty: 5 }
						],
						email: 'ap@acme.example',
						due: '2026-12-31',
						count: 3,
						tags: ['rush'],
						extra: { source: 'test' }
					},
					variables: {}
				}
			},
			4
		);
		await vi.waitFor(() => expect(mockGoto).toHaveBeenCalledWith('/runs/run_1'));
	});

	it('says what is missing, inside objects and lists too, and sends nothing', async () => {
		const execute = vi.spyOn(core, 'executeWorkflow');
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Invoice intake',
			plan: plan(EVERY_KIND)
		});
		await page.getByRole('button', { name: 'Start the run' }).click();

		await expect.element(page.getByText('Choose a file.')).toBeVisible();
		await expect.element(page.getByText('Pick a connection.')).toBeVisible();
		await expect.element(page.getByText('Pick one.')).toBeVisible();
		// The note, the amount, the city, and the first line's SKU and quantity.
		await expect.poll(() => page.getByText('Fill this in.').elements().length).toBe(5);
		expect(execute).not.toHaveBeenCalled();
	});

	it('shows optional inputs at once when nothing is required', async () => {
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Summary',
			plan: plan({ model: { type: 'string' }, cache: { type: 'boolean' } })
		});
		await expect.element(page.getByText(/Everything here is optional/)).toBeVisible();
		await expect.element(page.getByLabelText('Model')).toBeVisible();
		await expect.element(page.getByTestId('run-inputs-more')).not.toBeInTheDocument();
	});

	it('asks for a label when the workflow needs one, and sends it', async () => {
		const execute = vi
			.spyOn(core, 'executeWorkflow')
			.mockResolvedValue({ instanceId: 'run_2' } as Awaited<
				ReturnType<typeof core.executeWorkflow>
			>);
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Orders',
			plan: plan({}, { asks: true, required: true, hint: 'This workflow needs a label.' })
		});
		await page.getByRole('button', { name: 'Start the run' }).click();
		await expect.element(page.getByText('Give the run a label.')).toBeVisible();
		await page.getByLabelText('Label').fill('order-4711');
		await page.getByRole('button', { name: 'Start the run' }).click();
		await vi.waitFor(() =>
			expect(execute).toHaveBeenCalledWith(
				'wf_1',
				{ inputs: { data: {}, variables: {} }, runLabel: 'order-4711' },
				4
			)
		);
	});

	it('puts what the server refused in plain words', async () => {
		vi.spyOn(core, 'executeWorkflow').mockRejectedValue(
			new ApiRequestError(
				400,
				'validation_error',
				'Validation error: Input validation failed: text is too long'
			)
		);
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Text stats',
			plan: plan({ text: { type: 'string', required: true } })
		});
		await page.getByLabelText('Text').fill('hello');
		await page.getByRole('button', { name: 'Start the run' }).click();
		await expect
			.element(page.getByTestId('run-now-error'))
			.toHaveTextContent('Text stats did not accept these inputs. Text is too long.');
		expect(mockGoto).not.toHaveBeenCalled();
	});

	it('explains when a workflow did not build instead of blaming inputs (SYN-978)', async () => {
		vi.spyOn(core, 'executeWorkflow').mockRejectedValue(
			new ApiRequestError(
				422,
				'workflow_not_runnable',
				"Workflow 'wf_1' version 1 cannot run: Workflow 'wf_1' version 1 has no Lisp source"
			)
		);
		await render(RunNowDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Daily Order Check',
			plan: plan({ text: { type: 'string', required: true } })
		});
		await page.getByLabelText('Text').fill('hello');
		await page.getByRole('button', { name: 'Start the run' }).click();
		await expect
			.element(page.getByTestId('run-now-error'))
			.toHaveTextContent(
				'Daily Order Check did not build. Open it in the editor and fix its problems first.'
			);
	});
});
