import '../../../routes/layout.css';
import { describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import type { ConnectionSummary } from '#lib/api/types.js';
import ConnectionPicker from './ConnectionPicker.svelte';

const conn = (id: string, title: string, app: string) => ({ id, title, app }) as ConnectionSummary;
const exa = conn('exa-1', 'Exa (research)', 'exa_api_key');
const thulium = conn('thu-1', 'Thulium (support)', 'Thulium');
const noop = () => undefined;

describe('ConnectionPicker', () => {
	it("lists only the connections it is given, not other apps'", async () => {
		await render(ConnectionPicker, {
			id: 'c',
			value: '',
			connections: [exa],
			all: [exa, thulium],
			connect: { integrationId: 'exa_api_key', name: 'Exa' },
			oninput: noop,
			oncommit: noop
		});
		const select = page.getByLabelText('Connection');
		await expect.element(select).toBeInTheDocument();
		const options = Array.from((select.element() as HTMLSelectElement).options, (o) =>
			o.textContent?.trim()
		);
		expect(options).toEqual(['None', 'Exa (research)']);
		await expect.element(page.getByTestId('connection-none')).not.toBeInTheDocument();
	});

	it('offers to connect the app when it has no connection yet', async () => {
		await render(ConnectionPicker, {
			id: 'c',
			value: '',
			connections: [],
			all: [thulium],
			connect: { integrationId: 'exa_api_key', name: 'Exa' },
			oninput: noop,
			oncommit: noop
		});
		const none = page.getByTestId('connection-none');
		await expect.element(none).toBeInTheDocument();
		expect(none.element().textContent?.replace(/\s+/g, ' ')).toContain('No Exa connection yet.');
		const link = page.getByRole('link', { name: 'Connect Exa' });
		await expect.element(link).toHaveAttribute('href', '/connect?app=exa_api_key');
		await expect.element(link).toHaveAttribute('target', '_blank');
	});

	it("says so when the step already uses another app's connection", async () => {
		await render(ConnectionPicker, {
			id: 'c',
			value: '"thu-1"',
			connections: [exa],
			all: [exa, thulium],
			connect: { integrationId: 'exa_api_key', name: 'Exa' },
			oninput: noop,
			oncommit: noop
		});
		await expect.element(page.getByTestId('connection-other-app')).toBeInTheDocument();
	});
});
