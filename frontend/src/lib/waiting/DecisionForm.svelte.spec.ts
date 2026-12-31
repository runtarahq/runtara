import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { userEvent } from 'vitest/browser';
import '../../routes/layout.css';
import { core } from '#lib/api/client.js';
import type { JsonObjectSchema, SchemaField } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { buildFormPayload, validateFormValues } from '#lib/domain/decisions.js';
import DecisionForm from './DecisionForm.svelte';

describe('DecisionForm', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});
	it('marks a reason required, and says it is missing, once the answer is to reject', async () => {
		const schema: Record<string, SchemaField> = {
			decision: { type: 'string', enum: ['approve', 'reject'], required: true },
			reason: { type: 'string', requiredWhen: { field: 'decision', equals: 'reject' } }
		};
		const values: Record<string, unknown> = $state({});
		const errors = $derived(validateFormValues(schema, values));
		const screen = await render(DecisionForm, {
			get schema() {
				return schema;
			},
			get values() {
				return values;
			},
			get errors() {
				return errors;
			}
		});
		await expect.element(screen.getByText('Reason (optional)')).toBeVisible();
		await userEvent.selectOptions(screen.getByRole('combobox'), 'reject');
		await expect.element(screen.getByText('Reason', { exact: true })).toBeVisible();
		await expect.element(screen.getByText('Reason is required.')).toBeVisible();
		await screen.unmount();
	});

	it('unwraps JSON Schema objects and renders connection, object, and array editors (P1-17)', async () => {
		const schema: JsonObjectSchema = {
			type: 'object',
			properties: {
				amount: { type: 'number', label: 'Amount' },
				conn: { type: 'connection', label: 'Slack channel', integration: 'slack' },
				tags: { type: 'array', label: 'Tags', items: { type: 'string', label: 'Tag' } },
				meta: { type: 'object', label: 'Metadata' },
				shipping: {
					type: 'object',
					label: 'Shipping',
					properties: {
						city: { type: 'string', label: 'City', required: true }
					}
				}
			},
			required: ['amount', 'conn']
		};
		const values: Record<string, unknown> = $state({});
		const errors = $derived(validateFormValues(schema, values));
		const connections = [
			{ id: 'c_slack', title: 'Ops Slack', app: 'Slack', integrationId: 'slack' },
			{ id: 'c_gh', title: 'GitHub', app: 'GitHub', integrationId: 'github' }
		];

		const screen = await render(DecisionForm, {
			get schema() {
				return schema;
			},
			get values() {
				return values;
			},
			get errors() {
				return errors;
			},
			showErrors: true,
			connections
		});

		// Must NOT render raw JSON Schema wrapper keys as form fields.
		expect(screen.container.textContent).not.toContain('Properties');
		expect(screen.container.textContent).not.toContain('Type (optional)');
		await expect.element(screen.getByText('Amount', { exact: true })).toBeVisible();
		await expect.element(screen.getByText('Amount is required.')).toBeVisible();

		// Connection select filters by integration: 'slack'.
		const connSelect = screen.getByTestId('decision-connection-conn');
		await expect.element(connSelect).toBeVisible();
		const optionTexts = Array.from(connSelect.element().querySelectorAll('option')).map((o) =>
			o.textContent?.trim()
		);
		expect(optionTexts).toContain('Ops Slack · Slack');
		expect(optionTexts).not.toContain('GitHub · GitHub');

		// Fill amount & connection.
		const amountInput = screen.getByRole('spinbutton', { name: 'Amount' });
		await userEvent.fill(amountInput, '42');
		await userEvent.selectOptions(connSelect, 'c_slack');

		// Structured array: add item & fill.
		await screen.getByTestId('decision-array-add-tags').click();
		const tagInput = screen.getByRole('textbox', { name: 'Tag 1' });
		await userEvent.fill(tagInput, 'priority');

		// Free-form object JSON textarea: invalid JSON shows error, valid JSON parses cleanly.
		const metaTextarea = screen.getByTestId('decision-json-object-meta');
		await userEvent.fill(metaTextarea, '{bad');
		await expect.element(screen.getByText('Metadata must be a valid JSON object.')).toBeVisible();
		await userEvent.clear(metaTextarea);
		await userEvent.fill(metaTextarea, '{"env":"prod"}');

		// Nested structured object field.
		const cityInput = screen.getByRole('textbox', { name: 'City' });
		await userEvent.fill(cityInput, 'Munich');

		expect(buildFormPayload(schema, values)).toEqual({
			amount: 42,
			conn: 'c_slack',
			tags: ['priority'],
			meta: { env: 'prod' },
			shipping: { city: 'Munich' }
		});
		await screen.unmount();
	});

	it('lazily loads connection options when hasTree() is true and connections prop is omitted (P1-17)', async () => {
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					{
						id: 'sp_top',
						name: 'Acme',
						slug: 'acme',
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
					{
						id: 'conn_lazy_1',
						title: 'Workspace Slack',
						app: 'Slack',
						spaceId: 'sp_top',
						spacePath: '',
						tags: [],
						shares: [],
						owner: null,
						status: 'ACTIVE',
						usedBy: 0,
						credentials: '',
						health: { tone: 'ok', text: 'Connected' },
						needsAttention: false,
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
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'slack',
					displayName: 'Slack',
					formDefinition: {}
				}
			],
			count: 1,
			success: true
		});

		const schema: Record<string, SchemaField> = {
			conn: { type: 'connection', integration: 'slack', required: true }
		};
		const values: Record<string, unknown> = $state({});
		const screen = await render(DecisionForm, {
			get schema() {
				return schema;
			},
			get values() {
				return values;
			}
		});

		const select = screen.getByTestId('decision-connection-conn');
		await expect.poll(() => select.element().tagName).toBe('SELECT');
		await expect
			.poll(() => select.element().textContent ?? '')
			.toContain('Workspace Slack · Slack');
		await screen.unmount();
	});
});
