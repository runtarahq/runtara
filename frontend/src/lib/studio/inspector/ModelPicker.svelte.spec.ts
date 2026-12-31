import '../../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { LlmModelsCatalogResponse } from '#lib/api/types.js';
import { clearLlmModelsCache } from '#lib/domain/llm-models.js';
import ModelPicker from './ModelPicker.svelte';

const ANTHROPIC_CATALOG: LlmModelsCatalogResponse = {
	source: 'Anthropic curated catalog',
	models: [
		{
			provider: 'anthropic',
			modelName: 'Claude Sonnet 4.6',
			modelId: 'claude-sonnet-4-6',
			recommendedForAiAgent: true,
			supportsToolUse: true,
			supportsStructuredOutput: true,
			supportsSystemPrompt: true,
			inputModalities: ['TEXT', 'IMAGE']
		},
		{
			provider: 'anthropic',
			modelName: 'Claude Haiku 4.5',
			modelId: 'claude-haiku-4-5',
			recommendedForAiAgent: false,
			supportsToolUse: true,
			supportsSystemPrompt: true
		}
	]
};

describe('ModelPicker', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		clearLlmModelsCache();
	});

	it('loads catalog for provider, partitions recommended models first, displays capability summary, and supports keyboard selection', async () => {
		const spy = vi.spyOn(core, 'llmModels').mockResolvedValue(ANTHROPIC_CATALOG);
		const onchange = vi.fn();

		const screen = await render(ModelPicker, {
			id: 'mp-test',
			value: '',
			provider: 'anthropic',
			lispExpr: true,
			onchange
		});

		await expect.poll(() => spy.mock.calls.length).toBe(1);
		expect(spy).toHaveBeenCalledWith('anthropic');
		await expect
			.element(page.getByTestId('model-catalog-label'))
			.toHaveTextContent('Anthropic catalog');

		const input = page.getByTestId('model-picker-input');
		await input.click();
		await expect.element(page.getByTestId('model-picker-listbox')).toBeVisible();
		await expect.element(page.getByText('RECOMMENDED')).toBeVisible();
		await expect.element(page.getByText('OTHER MODELS')).toBeVisible();

		const options = page.getByTestId('model-option');
		await expect.poll(() => options.elements().length).toBe(2);
		expect(options.nth(0).element().getAttribute('data-model-id')).toBe('claude-sonnet-4-6');

		// Keyboard navigation selects first recommended model
		await userEvent.keyboard('{ArrowDown}{Enter}');
		expect(onchange).toHaveBeenLastCalledWith('"claude-sonnet-4-6"');
		await expect.element(input).toHaveValue('claude-sonnet-4-6');
		await expect
			.element(page.getByTestId('model-capabilities'))
			.toHaveTextContent('tools · structured output · system prompt · vision');

		await screen.unmount();
	});

	it('warns when a literal model belongs to a different provider than the selected connection', async () => {
		vi.spyOn(core, 'llmModels').mockResolvedValue(ANTHROPIC_CATALOG);

		const screen = await render(ModelPicker, {
			id: 'mp-mismatch',
			value: '"gpt-4.1"',
			provider: 'anthropic',
			lispExpr: true
		});

		await expect
			.element(page.getByTestId('model-provider-mismatch'))
			.toHaveTextContent('This model belongs to OpenAI — pick a Anthropic model.');
		await screen.unmount();
	});

	it('shows endpoint hint and skips catalog dropdown for openai_compatible providers', async () => {
		const spy = vi.spyOn(core, 'llmModels');
		const onchange = vi.fn();

		const screen = await render(ModelPicker, {
			id: 'mp-compat',
			value: '',
			provider: 'openai_compatible',
			lispExpr: false,
			onchange
		});

		expect(spy).not.toHaveBeenCalled();
		await expect
			.element(page.getByTestId('model-compatible-hint'))
			.toHaveTextContent('Enter the model identifier served by your endpoint.');
		await page.getByTestId('model-picker-input').fill('Qwen/Qwen3-32B');
		expect(onchange).toHaveBeenLastCalledWith('Qwen/Qwen3-32B');
		await screen.unmount();
	});

	it('preserves Lisp expression inputs without quoting them', async () => {
		vi.spyOn(core, 'llmModels').mockResolvedValue(ANTHROPIC_CATALOG);

		const screen = await render(ModelPicker, {
			id: 'mp-expr',
			value: '(:model data)',
			provider: 'anthropic',
			lispExpr: true
		});

		await expect.element(page.getByTestId('model-picker-input')).toHaveValue('(:model data)');
		await expect
			.element(page.getByTestId('model-expression-hint'))
			.toHaveTextContent('Chosen from an expression when the step runs.');
		await expect.element(page.getByTestId('model-provider-mismatch')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('renders a concise provider catalog label with full source in title when provider is unset', async () => {
		vi.spyOn(core, 'llmModels').mockResolvedValue({
			source: "Bedrock's ListFoundationModels and ListInferenceProfiles (region us-east-1)",
			models: [
				{
					provider: 'bedrock',
					modelName: 'Claude Sonnet 4',
					modelId: 'us.anthropic.claude-sonnet-4-v1:0',
					recommendedForAiAgent: true
				}
			]
		});

		const screen = await render(ModelPicker, {
			id: 'mp-unset',
			value: '',
			provider: null,
			lispExpr: true
		});

		const label = page.getByTestId('model-catalog-label');
		await expect.element(label).toHaveTextContent('Amazon Bedrock catalog');
		await expect
			.element(label)
			.toHaveAttribute(
				'title',
				"Bedrock's ListFoundationModels and ListInferenceProfiles (region us-east-1)"
			);
		await screen.unmount();
	});
});
