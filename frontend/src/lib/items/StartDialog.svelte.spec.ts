import '../../routes/layout.css';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { ConnectionSummary, InvocationTrigger } from '#lib/api/types.js';
import StartDialog from './StartDialog.svelte';

const ok = <T>(data: T) => ({ data, cursor: '1' });

const CONN: ConnectionSummary = {
	id: 'cn_wh',
	title: 'Stripe Webhook Secret',
	app: 'Stripe',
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

describe('StartDialog', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('binds and clears webhook verification connection_id on HTTP request triggers (R4-3)', async () => {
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
		const httpTrigger: InvocationTrigger = {
			id: 'st_http',
			active: true,
			trigger_type: 'HTTP',
			workflow_id: 'wf_1',
			name: 'Webhook',
			address: 'https://acme.example/events/http/st_http/run',
			configuration: { synchronous: false },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const updateSpy = vi
			.spyOn(core, 'updateStart')
			.mockResolvedValueOnce(
				ok({ ...httpTrigger, configuration: { synchronous: false, connection_id: 'cn_wh' } })
			)
			.mockResolvedValueOnce(ok({ ...httpTrigger, configuration: { synchronous: false } }));
		const onsaved = vi.fn();

		const screen = await render(StartDialog, {
			open: true,
			trigger: httpTrigger,
			workflowName: 'Orders',
			zone: 'UTC',
			onsaved
		});

		const select = page.getByTestId('start-webhook-connection');
		await expect.poll(() => select.element().querySelectorAll('option').length).toBe(2);
		await select.selectOptions('cn_wh');
		await expect.element(page.getByTestId('start-checked')).toBeVisible();
		await page.getByTestId('save-start').click();

		await vi.waitFor(() => expect(updateSpy).toHaveBeenCalledTimes(1));
		expect(updateSpy.mock.calls[0][1]).toEqual({
			configuration: { synchronous: false, connection_id: 'cn_wh' }
		});
		await screen.unmount();

		// Now reopen with connection_id bound and clear it back to None.
		const boundTrigger: InvocationTrigger = {
			...httpTrigger,
			configuration: { synchronous: false, connection_id: 'cn_wh' }
		};
		const screen2 = await render(StartDialog, {
			open: true,
			trigger: boundTrigger,
			workflowName: 'Orders',
			zone: 'UTC',
			onsaved
		});
		const select2 = page.getByTestId('start-webhook-connection');
		await expect.poll(() => select2.element().querySelectorAll('option').length).toBe(2);
		await select2.selectOptions('');
		await page.getByTestId('save-start').click();

		await vi.waitFor(() => expect(updateSpy).toHaveBeenCalledTimes(2));
		expect(updateSpy.mock.calls[1][1]).toEqual({
			configuration: { synchronous: false }
		});
		await screen2.unmount();
	});

	it('shows copyable inbound address and edits sender/subject for EMAIL triggers (R4-4)', async () => {
		const emailTrigger: InvocationTrigger = {
			id: 'st_email',
			active: true,
			trigger_type: 'EMAIL',
			workflow_id: 'wf_1',
			name: 'Inbox',
			address: 'start+mail99@inbound.runtara.local',
			configuration: { sender: 'old@vendor.com', subject: 'Old' },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const updateSpy = vi.spyOn(core, 'updateStart').mockResolvedValue(
			ok({
				...emailTrigger,
				configuration: { sender: 'new@vendor.com' }
			})
		);

		const screen = await render(StartDialog, {
			open: true,
			trigger: emailTrigger,
			workflowName: 'Orders',
			zone: 'UTC',
			onsaved: vi.fn()
		});

		await expect
			.element(page.getByTestId('dialog-address'))
			.toHaveTextContent('start+mail99@inbound.runtara.local');
		await page.getByTestId('start-email-sender').fill('new@vendor.com');
		await page.getByTestId('start-email-subject').fill('');
		await page.getByTestId('save-start').click();

		await vi.waitFor(() => expect(updateSpy).toHaveBeenCalledTimes(1));
		expect(updateSpy.mock.calls[0][1]).toEqual({
			configuration: { sender: 'new@vendor.com' }
		});
		await screen.unmount();
	});

	it('edits top-level app and configuration.app/event for APPLICATION triggers (R4-4)', async () => {
		const appTrigger: InvocationTrigger = {
			id: 'st_app',
			active: true,
			trigger_type: 'APPLICATION',
			workflow_id: 'wf_1',
			app: 'Shopify',
			configuration: { app: 'Shopify', event: 'order.created' },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const updateSpy = vi.spyOn(core, 'updateStart').mockResolvedValue(
			ok({
				...appTrigger,
				app: 'Stripe',
				configuration: { app: 'Stripe', event: 'invoice.paid' }
			})
		);

		const screen = await render(StartDialog, {
			open: true,
			trigger: appTrigger,
			workflowName: 'Orders',
			zone: 'UTC',
			onsaved: vi.fn()
		});

		await page.getByTestId('start-app-name').fill('Stripe');
		await page.getByTestId('start-app-event').fill('invoice.paid');
		await page.getByTestId('save-start').click();

		await vi.waitFor(() => expect(updateSpy).toHaveBeenCalledTimes(1));
		expect(updateSpy.mock.calls[0][1]).toEqual({
			app: 'Stripe',
			configuration: { app: 'Stripe', event: 'invoice.paid' }
		});
		await screen.unmount();
	});

	it('accepts 6-part cron and mentions 5- or 6-part cron on invalid schedule (R4-5)', async () => {
		const cronTrigger: InvocationTrigger = {
			id: 'st_cron',
			active: true,
			trigger_type: 'CRON',
			workflow_id: 'wf_1',
			configuration: { expression: '0 6 * * *', timezone: 'UTC' },
			single_instance: false,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};
		const updateSpy = vi.spyOn(core, 'updateStart').mockResolvedValue(
			ok({
				...cronTrigger,
				configuration: { expression: '30 0 6 * * 7', timezone: 'UTC' }
			})
		);

		const screen = await render(StartDialog, {
			open: true,
			trigger: cronTrigger,
			workflowName: 'Orders',
			zone: 'UTC',
			onsaved: vi.fn()
		});

		await page.getByTestId('schedule-cron').fill('bad');
		await page.getByTestId('save-start').click();
		await expect
			.poll(() => page.getByRole('alert').element().textContent)
			.toContain('5- or 6-part cron');
		expect(updateSpy).not.toHaveBeenCalled();

		await page.getByTestId('schedule-cron').fill('30 0 6 * * 7');
		await page.getByTestId('save-start').click();
		await vi.waitFor(() => expect(updateSpy).toHaveBeenCalledTimes(1));
		expect(updateSpy.mock.calls[0][1]).toEqual({
			configuration: { expression: '30 0 6 * * 7', timezone: 'UTC' }
		});
		await screen.unmount();
	});
});
