import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import Figure from './Figure.svelte';
import Status from './Status.svelte';

describe('status and numbers', () => {
	it('a status is a dot plus words, never colour alone', async () => {
		const { container } = await render(Status, { tone: 'failed', text: '1 failing' });
		await expect.element(page.getByText('1 failing')).toBeInTheDocument();
		const root = container.querySelector('[data-tone="failed"]')!;
		expect(root.className).toContain('text-failed-text');
		expect(root.querySelector('[aria-hidden="true"]')?.className).toContain('bg-failed');
	});

	it('zero is never coloured', async () => {
		const zero = await render(Figure, { label: 'Failing', value: 0, tone: 'failed' });
		await expect.element(zero.getByText('0')).toHaveClass(/text-ink/);
		await zero.unmount();
		const one = await render(Figure, { label: 'Failing', value: 2, tone: 'failed' });
		await expect.element(one.getByText('2')).toHaveClass(/text-failed-text/);
	});

	it('a figure with somewhere to go is a link, with what it counts as its title', async () => {
		const f = await render(Figure, {
			label: 'Waiting on people',
			value: 4,
			href: '/waiting?everyone=1',
			hint: 'Questions waiting for someone to answer'
		});
		const link = f.getByRole('link');
		await expect.element(link).toHaveAttribute('href', '/waiting?everyone=1');
		await expect.element(link).toHaveAttribute('title', 'Questions waiting for someone to answer');
	});
});
