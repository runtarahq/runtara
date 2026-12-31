import '../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { core, management } from '#lib/api/client.js';
import type { UpgradeJob, UpgradeJobView } from '#lib/api/types.js';
import UpgradeParkedRunsDialog from './UpgradeParkedRunsDialog.svelte';

function makeJob(over: Partial<UpgradeJob> = {}): UpgradeJob {
	return {
		id: 'job_2',
		workflowId: 'wf_1',
		toImageId: 'img_3',
		toVersion: 3,
		state: 'done',
		checked: 3,
		moved: 2,
		woken: 1,
		stayed: 1,
		onUpgrade: 'skip',
		askedBy: 'u_ada',
		createdAt: '2026-12-10T10:00:00Z',
		finishedAt: '2026-12-10T10:00:05Z',
		...over
	};
}

function makeView(over: Partial<UpgradeJobView> = {}): UpgradeJobView {
	return {
		...makeJob(),
		nextAfter: null,
		runs: [
			{
				instanceId: 'run_1',
				runLabel: 'order-1',
				moved: true,
				verdict: 'pass',
				workedAt: '2026-12-10T10:00:01Z',
				reasons: []
			}
		],
		...over
	};
}

describe('UpgradeParkedRunsDialog (R3-5)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('renders job history switcher, onUpgrade/askedBy metadata, moved filter, and Load more pagination', async () => {
		const job2 = makeJob({ id: 'job_2', toVersion: 3, createdAt: '2026-12-10T10:00:00Z' });
		const job1 = makeJob({
			id: 'job_1',
			toVersion: 2,
			onUpgrade: 'run',
			askedBy: 'u_unknown',
			createdAt: '2026-12-09T10:00:00Z'
		});

		vi.spyOn(core, 'listUpgradeRuns').mockResolvedValue([job1, job2]);
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u_ada',
					name: 'Ada Lovelace',
					email: 'ada@acme.example',
					role: 'owner',
					joinedAt: '2026-01-01T00:00:00Z',
					you: true
				}
			],
			invitations: []
		});

		const getJobSpy = vi.spyOn(core, 'getUpgradeRunJob').mockImplementation((_wfId, jobId, q) => {
			if (jobId === 'job_1') {
				return Promise.resolve(
					makeView({
						...job1,
						runs: [
							{
								instanceId: 'run_old',
								runLabel: 'old-1',
								moved: false,
								verdict: 'fail',
								workedAt: '2026-12-09T10:00:01Z',
								reasons: ['Schema changed']
							}
						]
					})
				);
			}
			if (q?.after === 'cursor_page_2') {
				return Promise.resolve(
					makeView({
						...job2,
						nextAfter: null,
						runs: [
							{
								instanceId: 'run_2',
								runLabel: 'order-2',
								moved: false,
								verdict: 'fail',
								workedAt: '2026-12-10T10:00:02Z',
								reasons: ['Wait conflict']
							}
						]
					})
				);
			}
			if (q?.moved === false) {
				return Promise.resolve(
					makeView({
						...job2,
						nextAfter: null,
						runs: [
							{
								instanceId: 'run_2',
								runLabel: 'order-2',
								moved: false,
								verdict: 'fail',
								workedAt: '2026-12-10T10:00:02Z',
								reasons: ['Wait conflict']
							}
						]
					})
				);
			}
			return Promise.resolve(
				makeView({
					...job2,
					nextAfter: 'cursor_page_2'
				})
			);
		});

		const screen = await render(UpgradeParkedRunsDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Order Flow',
			liveVersion: 3
		});

		// Job switcher and resolved metadata
		const switcher = page.getByTestId('upgrade-job-select');
		await expect.element(switcher).toBeVisible();
		await expect.element(switcher).toHaveValue('job_2');
		await expect
			.element(page.getByTestId('upgrade-job-meta'))
			.toMatchTextContent(/Policy:\s*Skip new side-effect steps/);
		await expect
			.element(page.getByTestId('upgrade-job-meta'))
			.toMatchTextContent(/Asked by:\s*Ada Lovelace/);

		// Load more appends next page via nextAfter
		await expect.element(page.getByTestId('upgrade-load-more')).toBeVisible();
		await page.getByTestId('upgrade-load-more').click();
		await expect.poll(() => getJobSpy.mock.calls.length).toBe(2);
		expect(getJobSpy.mock.calls[1][2]).toEqual({ limit: 50, after: 'cursor_page_2' });
		await expect.element(page.getByText('order-1')).toBeVisible();
		await expect.element(page.getByText('order-2')).toBeVisible();
		expect(screen.container.querySelector('[data-testid="upgrade-load-more"]')).toBeNull();

		// Moved filter queries server with moved: false
		await page.getByRole('radio', { name: 'Stayed' }).click();
		await expect.poll(() => getJobSpy.mock.calls.length).toBe(3);
		expect(getJobSpy.mock.calls[2][2]).toEqual({ limit: 50, moved: false });
		await expect.element(page.getByText('order-2')).toBeVisible();
		expect(screen.container.textContent).not.toContain('order-1');

		// Switching job history loads job_1 and shows raw userId fallback when unmapped
		await switcher.selectOptions('job_1');
		await expect.poll(() => getJobSpy.mock.calls.length).toBe(4);
		await expect
			.element(page.getByTestId('upgrade-job-meta'))
			.toMatchTextContent(/Policy:\s*Run new side-effect steps/);
		await expect
			.element(page.getByTestId('upgrade-job-meta'))
			.toMatchTextContent(/Asked by:\s*u_unknown/);
		await screen.unmount();
	});
});
