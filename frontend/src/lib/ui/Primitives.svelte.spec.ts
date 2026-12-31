import '../../routes/layout.css';
import { userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { createRawSnippet } from 'svelte';
import Dialog from './Dialog.svelte';
import IconPicker from './IconPicker.svelte';
import RunChart from './RunChart.svelte';
import Segmented from './Segmented.svelte';

describe('UI primitives accessibility and visual behavior', () => {
	it('Dialog closes via Escape, backdrop click, and × button and notifies onclose', async () => {
		const onclose = vi.fn();
		const children = createRawSnippet(() => ({
			render: () => '<input data-testid="dlg-input" />'
		}));
		const screen = await render(Dialog, {
			open: true,
			title: 'Test Dialog',
			children,
			onclose
		});

		const dialog = screen.container.querySelector('dialog')!;
		expect(dialog.open).toBe(true);

		const closeBtn = screen.getByRole('button', { name: 'Close' });
		await expect.element(closeBtn).toBeVisible();
		await closeBtn.click();
		expect(onclose).toHaveBeenCalledTimes(1);
		expect(dialog.open).toBe(false);

		await screen.rerender({ open: true, title: 'Test Dialog', children, onclose });
		expect(dialog.open).toBe(true);
		await userEvent.keyboard('{Escape}');
		expect(onclose).toHaveBeenCalledTimes(2);
		expect(dialog.open).toBe(false);

		await screen.rerender({ open: true, title: 'Test Dialog', children, onclose });
		expect(dialog.open).toBe(true);
		dialog.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
		dialog.dispatchEvent(new MouseEvent('click', { bubbles: true }));
		await expect.poll(() => onclose.mock.calls.length).toBe(3);
		expect(dialog.open).toBe(false);
	});

	it('Segmented implements roving tabindex and Arrow/Home/End keyboard navigation', async () => {
		const onchange = vi.fn();
		const screen = await render(Segmented, {
			label: 'View',
			value: 'all',
			options: [
				{ value: 'all', label: 'All' },
				{ value: 'attention', label: 'Needs attention' },
				{ value: 'other', label: 'Other' }
			],
			onchange
		});

		const first = screen.getByRole('radio', { name: 'All' });
		const second = screen.getByRole('radio', { name: 'Needs attention' });
		const third = screen.getByRole('radio', { name: 'Other' });

		await expect.element(first).toHaveAttribute('tabindex', '0');
		await expect.element(second).toHaveAttribute('tabindex', '-1');

		await first.click();
		await userEvent.keyboard('{ArrowRight}');
		expect(onchange).toHaveBeenCalledWith('attention');
		await expect.element(second).toHaveAttribute('aria-checked', 'true');
		await expect.element(second).toHaveAttribute('tabindex', '0');

		await userEvent.keyboard('{End}');
		expect(onchange).toHaveBeenCalledWith('other');
		await expect.element(third).toHaveAttribute('aria-checked', 'true');

		await userEvent.keyboard('{Home}');
		expect(onchange).toHaveBeenCalledWith('all');
	});

	it('IconPicker renders zero nested <form> elements and picks emoji on Enter', async () => {
		const onpick = vi.fn();
		const { container, getByTestId } = await render(IconPicker, {
			name: 'Marketing',
			icon: null,
			onpick
		});

		await getByTestId('icon-button').click();
		expect(container.querySelectorAll('form')).toHaveLength(0);
		await getByTestId('icon-input').fill('🚀');
		await userEvent.keyboard('{Enter}');
		expect(onpick).toHaveBeenCalledWith('🚀');
	});

	it('RunChart draws nothing for no runs, and a neutral bar for an empty current hour', async () => {
		const empty = await render(RunChart, {
			series: new Array<number>(24).fill(0),
			width: 220,
			height: 30
		});
		expect(empty.container.querySelector('svg')).toBeNull();
		expect(empty.container.querySelectorAll('rect')).toHaveLength(0);
		await empty.unmount();

		const series = new Array<number>(24).fill(0);
		series[3] = 2;
		const { container } = await render(RunChart, { series, width: 220, height: 30 });
		const svg = container.querySelector('svg')!;
		expect(svg.classList.contains('max-w-full')).toBe(true);
		expect(svg.getAttribute('aria-label')).toBe('2 runs in the last 24 hours');
		const rects = container.querySelectorAll('rect');
		expect(rects).toHaveLength(24);
		expect(rects[23].getAttribute('fill')).toBe('#E4E4E7');
		expect(rects[3].querySelector('title')?.textContent).toBe('2 runs, 20 hours ago');
	});

	it('Dialog align="top" anchors top edge when slotted content height grows dynamically', async () => {
		let growContent = false;
		const children = createRawSnippet(() => ({
			render: () =>
				`<div data-testid="dlg-body" style="height:${growContent ? '240px' : '48px'}">Body</div>`
		}));
		const screen = await render(Dialog, {
			open: true,
			title: 'Top Anchored',
			align: 'top',
			children
		});

		const dialog = screen.container.querySelector('dialog')!;
		expect(dialog.open).toBe(true);
		const topBefore = dialog.getBoundingClientRect().top;

		growContent = true;
		await screen.rerender({
			open: true,
			title: 'Top Anchored',
			align: 'top',
			children: createRawSnippet(() => ({
				render: () => '<div data-testid="dlg-body" style="height:240px">Body</div>'
			}))
		});
		const topAfter = dialog.getBoundingClientRect().top;
		expect(Math.abs(topAfter - topBefore)).toBeLessThanOrEqual(0.5);
	});
});
