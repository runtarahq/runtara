import '../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { UpgradeCheck } from '#lib/api/types.js';
import UpgradeRunDialog from './UpgradeRunDialog.svelte';

function makeCheck(over: Partial<UpgradeCheck> = {}): UpgradeCheck {
	return {
		decisions: [],
		fingerprint: 'fp_abc123',
		fromImageId: 'img_1',
		fromImageName: 'wf_1:1',
		instanceId: 'run_1',
		orphaned: [],
		paused: true,
		reasons: [],
		toImageId: 'img_3',
		toImageName: 'wf_1:3',
		verdict: 'pass',
		target: { ended: 'parked', steps: ['fetch-order', 'approval-wait'], wakes: [] },
		...over
	};
}

describe('UpgradeRunDialog', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('checks compatibility on open and upgrades when verdict is pass', async () => {
		const checkSpy = vi.spyOn(core, 'checkInstanceUpgrade').mockResolvedValue(makeCheck());
		const upgradeSpy = vi.spyOn(core, 'upgradeInstance').mockResolvedValue({
			fromImageId: 'img_1',
			instanceId: 'run_1',
			rebindId: 42,
			toImageId: 'img_3',
			woken: false
		});
		const onupgraded = vi.fn();

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3,
			workflowName: 'AI agent',
			onupgraded
		});

		await expect.poll(() => checkSpy.mock.calls.length).toBe(1);
		expect(checkSpy).toHaveBeenCalledWith('run_1', { version: 3 });

		await expect
			.element(page.getByTestId('upgrade-check-summary'))
			.toMatchTextContent(/Compatible with v3/);
		await expect
			.element(page.getByTestId('upgrade-check-summary'))
			.toMatchTextContent(/Stays paused after upgrade/);

		const btn = page.getByTestId('confirm-upgrade-run');
		await expect.element(btn).toBeEnabled();
		await btn.click();

		await expect.poll(() => upgradeSpy.mock.calls.length).toBe(1);
		expect(upgradeSpy).toHaveBeenCalledWith('run_1', {
			fingerprint: 'fp_abc123',
			version: 3
		});
		expect(onupgraded).toHaveBeenCalledTimes(1);
		await screen.unmount();
	});

	it('disables upgrade and displays incompatibility reasons when verdict is fail', async () => {
		vi.spyOn(core, 'checkInstanceUpgrade').mockResolvedValue(
			makeCheck({
				verdict: 'fail',
				reasons: ['Step approval-wait changed its response schema incompatibly.'],
				target: null
			})
		);

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3
		});

		await expect
			.element(page.getByTestId('upgrade-check-summary'))
			.toMatchTextContent(/Incompatible with v3/);
		await expect
			.element(page.getByTestId('upgrade-reasons'))
			.toMatchTextContent(/Step approval-wait changed its response schema incompatibly\./);
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeDisabled();
		await screen.unmount();
	});

	it('lets operator resolve a NeededDecision and re-check compatibility', async () => {
		const checkSpy = vi
			.spyOn(core, 'checkInstanceUpgrade')
			.mockResolvedValueOnce(
				makeCheck({
					verdict: 'decision',
					decisions: [
						{
							key: 'rec_new_audit',
							stepId: 'audit-log',
							stepName: 'Write audit log',
							capability: 'postgres/query',
							choices: ['run', 'skip', 'stay'],
							input: {}
						}
					]
				})
			)
			.mockResolvedValueOnce(
				makeCheck({
					verdict: 'pass',
					fingerprint: 'fp_resolved'
				})
			);
		const upgradeSpy = vi.spyOn(core, 'upgradeInstance').mockResolvedValue({
			fromImageId: 'img_1',
			instanceId: 'run_1',
			rebindId: 43,
			toImageId: 'img_3',
			woken: false
		});

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3
		});

		await expect.element(page.getByTestId('upgrade-decisions')).toBeVisible();
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeDisabled();

		await page.getByRole('radio', { name: 'Skip this step' }).click();
		await page.getByTestId('upgrade-recheck').click();

		await expect.poll(() => checkSpy.mock.calls.length).toBe(2);
		expect(checkSpy.mock.calls[1][1]).toEqual({
			version: 3,
			decisions: { rec_new_audit: { action: 'skip' } }
		});

		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeEnabled();
		await page.getByTestId('confirm-upgrade-run').click();
		await expect.poll(() => upgradeSpy.mock.calls.length).toBe(1);
		expect(upgradeSpy).toHaveBeenCalledWith('run_1', {
			fingerprint: 'fp_resolved',
			version: 3,
			decisions: { rec_new_audit: { action: 'skip' } }
		});
		await screen.unmount();
	});

	it('disables confirm and surfaces Re-check when applyUpgrade fails with 409 stale fingerprint (P1-13)', async () => {
		const checkSpy = vi
			.spyOn(core, 'checkInstanceUpgrade')
			.mockResolvedValueOnce(makeCheck({ fingerprint: 'fp_stale' }))
			.mockResolvedValueOnce(makeCheck({ fingerprint: 'fp_fresh' }));
		const upgradeSpy = vi
			.spyOn(core, 'upgradeInstance')
			.mockRejectedValueOnce(new ApiRequestError(409, 'conflict', 'Fingerprint changed'))
			.mockResolvedValueOnce({
				fromImageId: 'img_1',
				instanceId: 'run_1',
				rebindId: 44,
				toImageId: 'img_3',
				woken: false
			});
		const onupgraded = vi.fn();

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3,
			onupgraded
		});

		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeEnabled();
		await page.getByTestId('confirm-upgrade-run').click();

		await expect
			.element(page.getByTestId('upgrade-run-error'))
			.toHaveTextContent('Fingerprint changed');
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeDisabled();
		const recheckBtn = page.getByTestId('upgrade-retry-check');
		await expect.element(recheckBtn).toBeVisible();
		await expect.element(recheckBtn).toBeEnabled();

		await recheckBtn.click();
		await expect.poll(() => checkSpy.mock.calls.length).toBe(2);
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeEnabled();
		await page.getByTestId('confirm-upgrade-run').click();

		await expect.poll(() => upgradeSpy.mock.calls.length).toBe(2);
		expect(upgradeSpy.mock.calls[1][1]).toEqual({ fingerprint: 'fp_fresh', version: 3 });
		expect(onupgraded).toHaveBeenCalledTimes(1);
		await screen.unmount();
	});

	it('classifies verdict === refused as transient warning and offers Re-check (P1-13)', async () => {
		const checkSpy = vi
			.spyOn(core, 'checkInstanceUpgrade')
			.mockResolvedValueOnce(
				makeCheck({
					verdict: 'refused',
					reasons: ['Run is waking soon.'],
					target: null
				})
			)
			.mockResolvedValueOnce(makeCheck({ verdict: 'pass', fingerprint: 'fp_ok' }));

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3
		});

		const summary = page.getByTestId('upgrade-check-summary');
		await expect.element(summary).toMatchTextContent(/Could not check compatibility right now/);
		expect(summary.element().textContent).not.toContain('Incompatible with v3');
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeDisabled();

		const recheckBtn = page.getByTestId('upgrade-retry-check');
		await expect.element(recheckBtn).toBeVisible();
		await recheckBtn.click();

		await expect.poll(() => checkSpy.mock.calls.length).toBe(2);
		await expect.element(summary).toMatchTextContent(/Compatible with v3/);
		await expect.element(page.getByTestId('confirm-upgrade-run')).toBeEnabled();
		await screen.unmount();
	});

	it('renders NeededDecision input preview and baseline/target replay diagnostics (R3-5)', async () => {
		vi.spyOn(core, 'checkInstanceUpgrade').mockResolvedValue(
			makeCheck({
				verdict: 'decision',
				baseline: {
					ended: 'parked',
					wakes: [{ kind: 'signal', signalId: 'sig_old' }],
					newWaits: [],
					error: null
				},
				target: {
					ended: 'failed',
					wakes: [{ kind: 'call', key: 'rec_new' }, { kind: 'resume' }],
					newWaits: ['approval-2'],
					error: 'Missing required input',
					steps: ['fetch-order']
				},
				decisions: [
					{
						key: 'rec_new',
						stepId: 'send-mail',
						stepName: 'Send confirmation',
						capability: 'email/send',
						choices: ['run', 'skip'],
						input: { to: 'ops@acme.example', subject: 'Order 42' }
					},
					{
						key: 'rec_empty',
						stepId: 'noop',
						stepName: 'Empty input step',
						capability: 'utils/uuid',
						choices: ['run', 'skip'],
						input: {}
					}
				]
			})
		);

		const screen = await render(UpgradeRunDialog, {
			open: true,
			runId: 'run_1',
			currentVersion: 1,
			targetVersion: 3
		});

		const baseline = page.getByTestId('upgrade-baseline-diagnostics');
		await expect.element(baseline).toBeVisible();
		await expect
			.element(baseline)
			.toMatchTextContent(/Baseline \(v1\).*Parked.*signal \(sig_old\)/s);

		const target = page.getByTestId('upgrade-target-diagnostics');
		await expect.element(target).toBeVisible();
		await expect
			.element(target)
			.toMatchTextContent(/Target \(v3\).*Failed.*call \(rec_new\), manual resume/s);
		await expect.element(target).toMatchTextContent(/New waits:\s*approval-2/);
		await expect
			.element(page.getByTestId('upgrade-target-diagnostics-error'))
			.toHaveTextContent('Error: Missing required input');

		// Non-empty input is shown, empty {} input is omitted
		const inputPreviews = page.getByTestId('upgrade-decision-input');
		await expect.poll(() => inputPreviews.elements().length).toBe(1);
		await inputPreviews.getByText('Step input').click();
		await expect.element(inputPreviews).toMatchTextContent(/"to":\s*"ops@acme\.example"/);
		await screen.unmount();
	});
});
