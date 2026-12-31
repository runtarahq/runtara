import '../../routes/layout.css';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { ConnectionSummary, InvocationTrigger } from '#lib/api/types.js';
import AddStartDialog from './AddStartDialog.svelte';

const ok = <T>(data: T) => ({ data, cursor: '1' });

const CONN: ConnectionSummary = {
	id: 'cn_wh',
	title: 'GitHub Webhook',
	app: 'GitHub',
	spaceId: 'sp_top',
	spacePath: 'Acme',
	tags: [],
	shares: [],
	owner: null,
	usedBy: 0,
	credentials: 'Signing secret',
	health: { tone: 'ok', text: 'Working' },
	needsAttention: false,
	status: 'ACTIVE',
	validUntil: null
};

describe('AddStartDialog', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('preserves 1-click HTTP creation and supports optional webhook connection_id in options (R4-3)', async () => {
		vi.spyOn(core, 'connections').mockResolvedValue(
			ok({
				content: [CONN],
				number: 0,
				size: 200,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			})
		);
		const created: InvocationTrigger = {
			id: 'st_http',
			active: true,
			trigger_type: 'HTTP',
			workflow_id: 'wf_1',
			address: 'https://acme.example/events/http/st_http/run',
			configuration: { connection_id: 'cn_wh' },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const addSpy = vi.spyOn(core, 'addStart').mockResolvedValue(ok(created));
		const onadded = vi.fn();

		const screen = await render(AddStartDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Orders',
			zone: 'UTC',
			onadded
		});

		await page.getByText('Options for this start').click();
		const select = page.getByTestId('add-webhook-connection');
		await expect.poll(() => select.element().querySelectorAll('option').length).toBe(2);
		await select.selectOptions('cn_wh');

		await page.getByTestId('add-source-request').click();
		await vi.waitFor(() => expect(addSpy).toHaveBeenCalledTimes(1));
		expect(addSpy.mock.calls[0][0]).toMatchObject({
			workflow_id: 'wf_1',
			trigger_type: 'HTTP',
			configuration: { connection_id: 'cn_wh' }
		});
		await expect.element(page.getByTestId('added-address')).toHaveTextContent(created.address!);
		await expect.element(page.getByTestId('added-webhook-checked')).toBeVisible();
		await screen.unmount();
	});

	it('accepts 6-part cron and shows 5- or 6-part invalid-cron copy (R4-5)', async () => {
		vi.spyOn(core, 'connections').mockRejectedValue(new Error('not needed'));
		const created: InvocationTrigger = {
			id: 'st_cron',
			active: true,
			trigger_type: 'CRON',
			workflow_id: 'wf_1',
			configuration: { expression: '0 0 6 * * 0,6', timezone: 'UTC' },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const addSpy = vi.spyOn(core, 'addStart').mockResolvedValue(ok(created));

		const screen = await render(AddStartDialog, {
			open: true,
			workflowId: 'wf_1',
			workflowName: 'Orders',
			zone: 'UTC',
			onadded: vi.fn()
		});

		await page.getByTestId('add-source-schedule').click();
		await page.getByTestId('schedule-cron').fill('bad');
		await page.getByTestId('add-schedule').click();
		await expect
			.poll(() => page.getByRole('alert').element().textContent)
			.toContain('5- or 6-part cron');
		expect(addSpy).not.toHaveBeenCalled();

		await page.getByTestId('schedule-cron').fill('0 0 6 * * 0,6');
		await page.getByTestId('add-schedule').click();
		await vi.waitFor(() => expect(addSpy).toHaveBeenCalledTimes(1));
		expect(addSpy.mock.calls[0][0]).toMatchObject({
			trigger_type: 'CRON',
			configuration: { expression: '0 0 6 * * 0,6', timezone: 'UTC' }
		});
		await screen.unmount();
	});
});
