import '../../routes/layout.css';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { InvocationTrigger } from '#lib/api/types.js';
import StartRow from './StartRow.svelte';

describe('StartRow', () => {
	it('displays and copies the inbound email address for EMAIL triggers (R4-4)', async () => {
		const write = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText: write },
			configurable: true
		});
		const emailTrigger: InvocationTrigger = {
			id: 'st_email',
			active: true,
			trigger_type: 'EMAIL',
			workflow_id: 'wf_1',
			name: 'Invoice inbox',
			address: 'start+abc123@inbound.runtara.local',
			configuration: { sender: 'billing@vendor.example', subject: 'Invoice' },
			single_instance: false,
			last_run: null,
			created_at: '2026-12-01T00:00:00Z',
			updated_at: '2026-12-01T00:00:00Z'
		};

		const screen = await render(StartRow, {
			trigger: emailTrigger,
			zone: 'UTC',
			canChange: true,
			canRemove: true,
			onedit: vi.fn(),
			ontoggle: vi.fn(),
			onremove: vi.fn()
		});

		await expect
			.element(screen.getByTestId('start-value'))
			.toHaveTextContent('start+abc123@inbound.runtara.local');
		await screen.getByTestId('copy-start-value').click();
		expect(write).toHaveBeenCalledWith('start+abc123@inbound.runtara.local');
		await expect.element(screen.getByTestId('copy-start-value')).toHaveTextContent('Copied');
		await screen.unmount();
	});
});
