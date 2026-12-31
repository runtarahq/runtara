import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import Figure from './Figure.svelte';

describe('Figure', () => {
	it('a number with a list behind it is a link, its hint on hover', async () => {
		const screen = await render(Figure, {
			label: 'Runs today',
			value: 3,
			href: '/activity',
			hint: 'Every run today',
			testid: 'n'
		});
		const el = screen.getByTestId('n');
		await expect.element(el).toHaveAttribute('href', '/activity');
		await expect.element(el).toHaveAttribute('title', 'Every run today');
		await screen.unmount();
	});

	it('a number that leads nowhere says what it counts in words (SYN-970)', async () => {
		const screen = await render(Figure, {
			label: 'Hand-offs',
			value: 0,
			hint: 'One workflow passing work to another',
			testid: 'n'
		});
		const el = screen.getByTestId('n');
		expect(el.element().tagName).toBe('DIV');
		await expect.element(screen.getByText('One workflow passing work to another')).toBeVisible();
		await screen.unmount();
	});
});
