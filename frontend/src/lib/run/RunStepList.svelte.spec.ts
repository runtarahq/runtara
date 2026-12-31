import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { RunStep } from '#lib/api/types.js';
import { timeline } from '#lib/domain/run.js';
import RunStepList from './RunStepList.svelte';

function makeStep(over: Partial<RunStep>): RunStep {
	return {
		stepId: 's',
		number: 1,
		stepName: 'Step',
		stepType: 'Agent',
		kindLabel: 'Ai Tools',
		status: 'completed',
		startedAt: '2026-12-01T10:00:00Z',
		durationMs: 200,
		inputs: null,
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		named: true,
		...over
	};
}

describe('RunStepList', () => {
	it('renders expanded AI turns and nested mcp-invoke tool steps for the selected turn', async () => {
		const steps: RunStep[] = [
			makeStep({
				stepId: 'turns',
				number: 3,
				stepName: 'turns',
				stepType: 'While',
				kindLabel: 'While',
				childScopeIds: ['turns~0', 'turns~1']
			}),
			makeStep({
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				effect: 'ai-tools/chat-turn',
				scopeId: 'turns~0',
				iterationIndex: 0,
				outputs: {
					action: 'tools',
					tool_calls: [
						{
							tool_call_id: 'tc_1',
							name: 'runtara_invoke',
							arguments: { tool_name: 'write_source' }
						}
					]
				}
			}),
			makeStep({
				stepId: 'dispatch',
				number: 5,
				stepName: 'dispatch',
				stepType: 'Split',
				kindLabel: 'Split',
				scopeId: 'turns~0',
				iterationIndex: 0,
				childScopeIds: ['turns~0.dispatch~0']
			}),
			makeStep({
				stepId: 'mcp-invoke',
				number: 6,
				stepName: 'mcp-invoke',
				effect: 'mcp/mcp-tool-invoke',
				scopeId: 'turns~0.dispatch~0',
				parentScopeId: 'turns~0',
				iterationIndex: 0,
				durationMs: 42,
				inputs: { tool_name: 'write_source' }
			}),
			makeStep({
				stepId: 'turn',
				number: 4,
				stepName: 'turn',
				effect: 'ai-tools/chat-turn',
				scopeId: 'turns~1',
				iterationIndex: 1,
				outputs: { action: 'complete', stop_reason: 'end', response: 'Done.' }
			})
		];

		const onSelect = vi.fn();
		const screen = await render(RunStepList, {
			steps,
			selectedKey: 'turn@turns~0',
			bars: timeline(steps),
			run: { status: 'completed', error: null, statusText: 'Finished' },
			onSelect
		});

		const stepRows = screen.getByTestId('step');
		await expect.poll(() => stepRows.elements().length).toBe(4);
		await expect.element(screen.getByTestId('turn-tool-steps')).toMatchTextContent(/mcp-invoke/);
		await expect.element(screen.getByTestId('turn-tool-steps')).toMatchTextContent(/write_source/);

		await stepRows.nth(3).click();
		expect(onSelect).toHaveBeenCalledWith('turn@turns~1');

		// No nested interactive controls inside buttons
		expect(screen.container.querySelectorAll('button button, button [role="button"]').length).toBe(
			0
		);

		// Loop toggle button collapses and expands iterations without triggering step selection
		const loopToggle = screen.getByTestId('toggle-loop-turns');
		await expect.element(loopToggle).toHaveAttribute('aria-expanded', 'true');
		await loopToggle.click();
		await expect.element(loopToggle).toHaveAttribute('aria-expanded', 'false');
		await expect.element(screen.getByTestId('loop-iterations')).not.toBeInTheDocument();
		await loopToggle.click();
		await expect.element(loopToggle).toHaveAttribute('aria-expanded', 'true');
		await expect.element(screen.getByTestId('loop-iterations')).toBeVisible();

		await screen.unmount();
	});
});
