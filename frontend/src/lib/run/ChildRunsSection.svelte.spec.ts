import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { RunSummary } from '#lib/api/types.js';
import ChildRunsSection from './ChildRunsSection.svelte';

describe('ChildRunsSection', () => {
	it('renders child runs with waiting decision link and lazy deeper expansion', async () => {
		const child: RunSummary = {
			id: 'child_1',
			workflowId: 'wf_tool',
			workflowName: 'Refund tool',
			spaceId: 'sp_1',
			spacePath: '',
			startedBy: 'child_run',
			startedAt: '2026-12-01T10:00:00Z',
			durationMs: null,
			status: 'suspended',
			statusText: 'Waiting',
			decisionId: 'dec_11',
			runLabel: 'turn-2-tc_1'
		};

		const grandchild: RunSummary = {
			id: 'grandchild_1',
			workflowId: 'wf_sub',
			workflowName: 'Verify customer',
			spaceId: 'sp_1',
			spacePath: '',
			startedBy: 'child_run',
			startedAt: '2026-12-01T10:00:01Z',
			durationMs: 120,
			status: 'suspended',
			statusText: 'Waiting',
			decisionId: 'dec_22'
		};

		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [grandchild],
				number: 0,
				size: 50,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});

		const screen = await render(ChildRunsSection, { children: [child] });
		await expect
			.element(screen.getByTestId('child-run-pending-decision'))
			.toMatchTextContent(/Answer it →/);

		await screen.getByTestId('toggle-nested-children-child_1').click();
		expect(runsSpy).toHaveBeenCalledWith({
			parentInstanceId: 'child_1',
			range: 'custom',
			size: 50
		});
		await expect
			.element(screen.getByTestId('nested-children-list'))
			.toMatchTextContent(/Verify customer/);
		await expect
			.element(screen.getByTestId('nested-children-list'))
			.toMatchTextContent(/Waiting on a person · Answer it →/);
		await screen.unmount();
	});
});
