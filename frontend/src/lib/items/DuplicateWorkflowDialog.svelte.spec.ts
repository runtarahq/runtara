import { page, userEvent } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import DuplicateWorkflowDialog from './DuplicateWorkflowDialog.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

afterEach(() => {
	vi.restoreAllMocks();
	mockGoto.mockClear();
});

describe('DuplicateWorkflowDialog', () => {
	it('suggests "<name> (copy)", clones into the same space and opens the copy in the editor', async () => {
		const clone = vi
			.spyOn(core, 'cloneWorkflow')
			.mockResolvedValue({ workflowId: 'wf_copy', newWorkflowId: 'wf_copy' });
		const onclose = vi.fn();
		await render(DuplicateWorkflowDialog, {
			workflowId: 'wf_1',
			name: 'Pay bills',
			spaceId: 'sp_fin',
			onclose
		});
		const input = page.getByTestId('duplicate-workflow-name');
		await expect.element(input).toHaveValue('Pay bills (copy)');
		await userEvent.fill(input.element(), 'Pay bills v2');
		await userEvent.click(page.getByTestId('confirm-duplicate-workflow'));
		await expect.poll(() => clone.mock.calls.length).toBe(1);
		expect(clone).toHaveBeenCalledWith('wf_1', { name: 'Pay bills v2', spaceId: 'sp_fin' });
		await expect.poll(() => mockGoto.mock.calls[0]?.[0]).toBe('/workflows/wf_copy/edit');
		expect(onclose).toHaveBeenCalled();
	});

	it('keeps the dialog open with the server message when the clone fails', async () => {
		vi.spyOn(core, 'cloneWorkflow').mockRejectedValue(
			new ApiRequestError(409, 'conflict', 'A workflow with that name already exists.')
		);
		const onclose = vi.fn();
		await render(DuplicateWorkflowDialog, {
			workflowId: 'wf_1',
			name: 'Pay bills',
			spaceId: null,
			onclose
		});
		await userEvent.click(page.getByTestId('confirm-duplicate-workflow'));
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('A workflow with that name already exists.');
		expect(onclose).not.toHaveBeenCalled();
		expect(mockGoto).not.toHaveBeenCalled();
	});
});
