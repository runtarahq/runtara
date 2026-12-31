import '../../../routes/layout.css';
import '../studio-workspace.css';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import {
	agentCapabilitiesPage,
	capabilitySchemas,
	findAgent,
	searchCapabilities
} from '../test-helpers/catalog-fixture';
import { resetStudioCatalog } from '../catalog';
import type { FlowGraphView, InsertAnchor, UiEdit, WasmAgentInfo } from '../types';
import { PICKER_ACTIONS_PER_APP, PICKER_APPS_PAGE } from './picker-catalog';
import StepPickerDialog from './StepPickerDialog.svelte';

const ANCHOR: InsertAnchor = { kind: 'afterNode', afterNodeId: 'log-1' };

const FLOW_GRAPH = {
	workflowName: 'Spec',
	config: { requires: [{ namespace: 'runtara.core', alias: 'wf' }] },
	nodes: [{ id: 'log-1', kind: 'Log', label: 'log-1', writes: [] }],
	edges: []
} as unknown as FlowGraphView;

function cap(id: string, name: string, extra: Record<string, unknown> = {}) {
	return {
		id,
		name,
		inputType: 'object',
		inputs: [],
		output: { type: 'object' },
		hasSideEffects: true,
		isIdempotent: false,
		rateLimited: false,
		trusted: true,
		...extra
	};
}

const AGENTS = [
	{
		id: 'slack',
		name: 'Slack',
		description: 'Team chat',
		hasSideEffects: true,
		supportsConnections: true,
		integrationIds: ['slack'],
		capabilities: [
			cap('post-message', 'post-message', {
				displayName: 'Send a message',
				description: 'Post a message to a channel'
			})
		]
	},
	{
		id: 'http',
		name: 'http',
		description: 'Calls web services',
		hasSideEffects: true,
		supportsConnections: false,
		integrationIds: [],
		capabilities: [cap('http-request', 'http-request', { description: 'Send an HTTP request' })]
	}
] as unknown as WasmAgentInfo[];

/** More apps than a page, one with more invoice actions than are shown at first. */
const BIG_CATALOG = [
	{
		id: 'xero',
		name: 'Xero',
		description: 'Accounting',
		hasSideEffects: true,
		supportsConnections: true,
		integrationIds: ['xero'],
		capabilities: [
			'create-invoice',
			'get-invoice',
			'list-invoices',
			'void-invoice',
			'email-invoice',
			'update-invoice',
			'pay-invoice'
		].map((id) => cap(id, id))
	},
	...Array.from({ length: PICKER_APPS_PAGE + 5 }, (_, i) => ({
		id: `app-${String(i).padStart(2, '0')}`,
		name: `App${i}`,
		description: 'Another app',
		hasSideEffects: false,
		supportsConnections: false,
		integrationIds: [],
		capabilities: [cap('ping', 'ping')]
	}))
] as unknown as WasmAgentInfo[];

const DSL_NAMES = /\(wf\/|\(let\)|wf\/log|http\/http-request|defn|Pure binding|Checkpoint/;

/** Answers the picker's catalog calls from `catalog`, as runtara-server would. */
function serveCatalog(catalog: WasmAgentInfo[]) {
	return {
		search: vi
			.spyOn(core, 'searchCapabilities')
			.mockImplementation((q = {}) => Promise.resolve(searchCapabilities(catalog, q))),
		more: vi.spyOn(core, 'agentCapabilities').mockImplementation((id, q = {}) => {
			const agent = findAgent(catalog, id);
			return agent
				? Promise.resolve(agentCapabilitiesPage(agent, q))
				: Promise.reject(new Error('no such agent'));
		}),
		schemas: vi
			.spyOn(core, 'capabilitySchemas')
			.mockImplementation((refs) => Promise.resolve(capabilitySchemas(catalog, refs)))
	};
}

async function mountPicker(props: Record<string, unknown> = {}, catalog: WasmAgentInfo[] = AGENTS) {
	resetStudioCatalog();
	const served = serveCatalog(catalog);
	const edits: UiEdit[] = [];
	const onApplyEdit = vi.fn((edit: UiEdit) => {
		edits.push(edit);
		return Promise.resolve(true);
	});
	const screen = await render(StepPickerDialog, {
		props: {
			open: true,
			anchor: ANCHOR,
			flowGraph: FLOW_GRAPH,
			onApplyEdit,
			...props
		}
	});
	const dialog = page.getByRole('dialog', { name: 'Add step' });
	await expect.element(dialog).toBeVisible();
	// The catalog's first answer is in.
	await expect.poll(() => served.search.mock.calls.length).toBeGreaterThan(0);
	await expect.poll(() => results().getAttribute('aria-busy')).toBe('false');
	return { screen, dialog, edits, onApplyEdit, ...served };
}

function results(): HTMLElement {
	return page.getByTestId('studio-step-picker-results').element() as HTMLElement;
}

function optionLabels(): string[] {
	return Array.from(document.querySelectorAll('[role="option"]')).map(
		(el) => el.textContent?.replace(/\s+/g, ' ').trim() ?? ''
	);
}

function groupNames(): string[] {
	return Array.from(document.querySelectorAll('[role="listbox"] [role="group"]')).map(
		(el) => el.getAttribute('aria-label') ?? ''
	);
}

afterEach(() => {
	vi.restoreAllMocks();
	document.body.innerHTML = '';
});

describe('StepPickerDialog', () => {
	it('groups steps in words: Apps, Paths, Waiting, Other, with no DSL names', async () => {
		const { dialog } = await mountPicker();
		expect(groupNames()).toEqual(['Paths', 'Waiting', 'Other', 'Apps']);

		const labels = optionLabels();
		expect(labels).toContain('S Send a message Slack');
		expect(labels).toContain('H HTTP request HTTP');
		for (const words of [
			'Yes / no',
			'Route by value',
			'At the same time',
			'For each',
			'Repeat',
			'If it fails',
			'Wait for a while',
			'Wait for a signal',
			'Wait for runs it started',
			'Value',
			'Remember values',
			'Read remembered values',
			'Write to the log',
			'Run another workflow',
			'Stop with an error'
		]) {
			expect(labels).toContain(words);
		}
		expect(dialog.element().textContent ?? '').not.toMatch(DSL_NAMES);
	});

	it('focuses the search first and filters across groups by words and app descriptions', async () => {
		await mountPicker();
		const search = page.getByRole('combobox', { name: /Search steps/i });
		await expect.element(search).toHaveFocus();

		await userEvent.type(search, 'wait');
		await expect.poll(groupNames).toEqual(['Waiting']);
		expect(optionLabels()).toEqual([
			'Wait for a while',
			'Wait for a signal',
			'Wait for runs it started'
		]);

		await userEvent.clear(search);
		await userEvent.type(search, 'channel');
		// Matched by the catalog's search, in the action's description.
		await expect.poll(optionLabels).toEqual(['S Send a message Slack']);

		await userEvent.clear(search);
		await userEvent.type(search, 'loop');
		await expect.poll(groupNames).toEqual(['Paths']);
		expect(optionLabels()).toEqual(['For each', 'Repeat']);

		await userEvent.clear(search);
		await userEvent.type(search, 'zzzz');
		await expect.element(page.getByText('Nothing matches “zzzz”.')).toBeVisible();
	});

	it('moves through results across groups with the arrows and inserts with Enter', async () => {
		const { edits, onApplyEdit } = await mountPicker();
		const search = page.getByRole('combobox', { name: /Search steps/i });
		const active = () => document.querySelector('[role="option"][aria-selected="true"]');

		// The workflow's own steps come first; app actions after them, by app.
		expect(active()?.textContent).toContain('Yes / no');
		expect(search.element().getAttribute('aria-activedescendant')).toBe(active()?.id);
		await userEvent.keyboard('{ArrowUp}');
		// Wrapped around to the last result: an app's action.
		expect(active()?.textContent).toContain('Send a message');
		await userEvent.keyboard('{ArrowUp}');
		expect(active()?.textContent).toContain('HTTP request');

		await userEvent.type(search, 'remembered');
		expect(active()?.textContent).toContain('Read remembered values');
		await userEvent.keyboard('{Enter}');

		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(1);
		expect(edits[0]).toEqual({
			op: 'insertAt',
			anchor: ANCHOR,
			bindingName: 'state-val',
			exprSource: '(wf/get-state)',
			ensureRequires: [{ namespace: 'runtara.core', alias: 'wf' }]
		});
		await expect.element(page.getByRole('dialog', { name: 'Add step' })).not.toBeInTheDocument();
	});

	it('adds an app action at once, named in words but called by its id', async () => {
		const { edits, schemas } = await mountPicker();
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'send a message');
		await userEvent.keyboard('{Enter}');
		await expect.poll(() => edits.length).toBe(1);
		// Its schema was loaded first, so the new step is checked and its panel shows its values.
		expect(schemas).toHaveBeenCalledWith([{ agentId: 'slack', capabilityId: 'post-message' }]);
		expect(edits[0]).toEqual({
			op: 'insertAt',
			anchor: ANCHOR,
			bindingName: 'res',
			exprSource: '(slack/post-message {})',
			ensureRequires: [{ namespace: 'slack', alias: 'slack' }]
		});
	});

	it('starts Write to the log with an empty message and a placeholder, not "Checkpoint"', async () => {
		const { dialog, edits } = await mountPicker();
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'log');
		await userEvent.keyboard('{Enter}');

		const message = dialog.getByLabelText('Message');
		await expect.element(message).toHaveValue('');
		await expect.element(message).toHaveFocus();
		expect(message.element().getAttribute('placeholder')).toMatch(/^e\.g\./);
		await expect.element(dialog.getByRole('button', { name: 'Add step' })).toBeDisabled();

		await userEvent.type(message, 'Order received');
		await userEvent.keyboard('{Enter}');
		await expect.poll(() => edits.length).toBe(1);
		expect(edits[0]).toEqual({
			op: 'insertAt',
			anchor: ANCHOR,
			exprSource: '^{:id "log-2"} (wf/log :info "Order received")',
			ensureRequires: [{ namespace: 'runtara.core', alias: 'wf' }]
		});
	});

	it('gives Yes / no branch logs unique :id metadata so they never collide with existing logs (SYN-972)', async () => {
		const { dialog, edits } = await mountPicker();
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'yes');
		await userEvent.keyboard('{Enter}');

		const cond = dialog.getByLabelText('Yes when');
		await userEvent.type(cond, '(:ok data)');
		await userEvent.keyboard('{Enter}');
		await expect.poll(() => edits.length).toBe(1);
		expect(edits[0]).toEqual({
			op: 'insertAt',
			anchor: ANCHOR,
			exprSource:
				'(if (:ok data) ^{:id "then-log-1"} (wf/log :info "then") ^{:id "else-log-1"} (wf/log :info "else"))',
			ensureRequires: [{ namespace: 'runtara.core', alias: 'wf' }]
		});
	});

	it('Escape goes back from settings to the list, then closes', async () => {
		const { dialog } = await mountPicker();
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'yes');
		await userEvent.keyboard('{Enter}');
		await expect.element(dialog.getByLabelText('Yes when')).toHaveValue('');
		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('combobox', { name: /Search steps/i })).toBeInTheDocument();
		await userEvent.keyboard('{Escape}');
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('closes on a click outside and returns focus to what opened it', async () => {
		const opener = document.createElement('button');
		opener.textContent = '+';
		document.body.appendChild(opener);
		opener.focus();
		const { dialog } = await mountPicker();
		await expect.element(page.getByRole('combobox', { name: /Search steps/i })).toHaveFocus();

		document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
		await expect.element(dialog).not.toBeInTheDocument();
		expect(document.activeElement).toBe(opener);
	});

	it('opens next to the clicked "+" and stays inside the viewport', async () => {
		const at = { x: 16, y: 48 };
		await mountPicker({ at });
		const el = page.getByTestId('studio-step-picker').element() as HTMLElement;
		expect(el.dataset.side).toBe('right');
		// To the right of the "+", its top edge just above it.
		await expect.poll(() => Math.round(el.getBoundingClientRect().left)).toBe(at.x + 12);
		expect(Math.round(el.getBoundingClientRect().top)).toBe(at.y - 16);
		expect(el.getBoundingClientRect().right).toBeLessThanOrEqual(window.innerWidth);
	});

	it('flips left and up when the "+" is near the bottom-right corner', async () => {
		const at = { x: window.innerWidth - 20, y: window.innerHeight - 20 };
		await mountPicker({ at });
		const el = page.getByTestId('studio-step-picker').element() as HTMLElement;
		await expect.poll(() => el.dataset.side).toBe('left');
		const rect = el.getBoundingClientRect();
		expect(rect.right).toBeLessThanOrEqual(window.innerWidth);
		expect(rect.bottom).toBeLessThanOrEqual(window.innerHeight);
		expect(rect.left).toBeGreaterThanOrEqual(0);
		expect(rect.top).toBeGreaterThanOrEqual(0);
	});

	it('is centred when no point is given', async () => {
		await mountPicker({ at: null });
		const el = page.getByTestId('studio-step-picker').element() as HTMLElement;
		expect(el.dataset.side).toBe('center');
		await expect
			.poll(() => {
				const r = el.getBoundingClientRect();
				return Math.abs(r.left + r.width / 2 - window.innerWidth / 2) < 2;
			})
			.toBe(true);
	});

	it('lists results in one scrolling column with nothing cut off sideways', async () => {
		await mountPicker();
		const list = page.getByTestId('studio-step-picker-results').element() as HTMLElement;
		expect(getComputedStyle(list).overflowY).toBe('auto');
		const listRect = list.getBoundingClientRect();
		const options = Array.from(list.querySelectorAll<HTMLElement>('[role="option"]'));
		const lefts = new Set(options.map((o) => Math.round(o.getBoundingClientRect().left)));
		expect(lefts.size).toBe(1);
		for (const o of options) {
			const r = o.getBoundingClientRect();
			expect(r.right).toBeLessThanOrEqual(listRect.right + 0.5);
		}
	});

	it('validates the name of a Value and keeps the picker open', async () => {
		const { dialog, onApplyEdit } = await mountPicker();
		await userEvent.click(dialog.getByRole('option', { name: 'Value', exact: true }));
		await userEvent.type(dialog.getByLabelText('Value'), '(:qty data)');
		await userEvent.type(dialog.getByLabelText(/Name/), '123 bad');
		await userEvent.click(dialog.getByRole('button', { name: 'Add step' }));
		await expect.element(dialog.getByRole('alert')).toBeVisible();
		expect(onApplyEdit).not.toHaveBeenCalled();
	});
	it('searches the catalog as the author types, once the typing pauses', async () => {
		const { search } = await mountPicker();
		expect(search).toHaveBeenCalledTimes(1);
		expect(search.mock.calls[0][0]).toMatchObject({
			limit: PICKER_APPS_PAGE,
			perAgent: PICKER_ACTIONS_PER_APP
		});
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'request');
		await expect.poll(() => search.mock.calls.at(-1)?.[0]?.q).toBe('request');
		// One search for what was typed, not one per key.
		expect(search).toHaveBeenCalledTimes(2);
		await expect.poll(optionLabels).toEqual(['H HTTP request HTTP']);
	});

	it('groups actions by app, a few each, and lists more of one app on "More from"', async () => {
		const { more } = await mountPicker({}, BIG_CATALOG);
		// An action shows its app's initial, its words and the app.
		const xero = () => optionLabels().filter((l) => /^X .* Xero$/.test(l));
		await userEvent.type(page.getByRole('combobox', { name: /Search steps/i }), 'invoice');
		await expect.poll(xero).toHaveLength(PICKER_ACTIONS_PER_APP);
		const labels = optionLabels();
		// An app's actions are together, its "More from" after them.
		const at = labels.indexOf('More from Xero');
		expect(labels.slice(at - PICKER_ACTIONS_PER_APP, at)).toEqual(xero());

		await userEvent.click(page.getByRole('option', { name: 'More from Xero' }));
		await expect.poll(xero).toHaveLength(7);
		expect(more).toHaveBeenCalledWith('xero', expect.objectContaining({ q: 'invoice' }));
		expect(optionLabels()).not.toContain('More from Xero');
	});

	it('loads the next page of apps when the list is scrolled to its end', async () => {
		const { search } = await mountPicker({}, BIG_CATALOG);
		const apps = () => new Set(optionLabels().map((l) => l.split(' ').at(-1))).size;
		await expect.poll(() => optionLabels()).toContain('More apps');
		const before = search.mock.calls.length;
		const list = results();
		list.scrollTop = list.scrollHeight;
		list.dispatchEvent(new Event('scroll'));
		await expect.poll(() => search.mock.calls.length).toBe(before + 1);
		expect(search.mock.calls.at(-1)?.[0]?.cursor).toBeTruthy();
		await expect.poll(() => optionLabels()).not.toContain('More apps');
		expect(apps()).toBeGreaterThan(PICKER_APPS_PAGE);
	});

	it('says so when app actions cannot be loaded, and still offers its own steps', async () => {
		vi.spyOn(core, 'searchCapabilities').mockRejectedValue(new Error('offline'));
		await render(StepPickerDialog, {
			props: { open: true, anchor: ANCHOR, flowGraph: FLOW_GRAPH, onApplyEdit: vi.fn() }
		});
		await expect.element(page.getByTestId('studio-step-picker-apps-failed')).toBeVisible();
		expect(groupNames()).toEqual(['Paths', 'Waiting', 'Other']);
	});

	it('accepts human-friendly duration units for Wait for a while (SYN-975)', async () => {
		const { edits } = await mountPicker();
		await userEvent.click(page.getByRole('option', { name: 'Wait for a while' }));
		const amount = page.getByLabelText('How long', { exact: true });
		const unit = page.getByLabelText('How long unit');
		await expect.element(amount).toHaveFocus();
		await userEvent.type(amount, '5');
		await unit.selectOptions('minutes');
		await userEvent.click(page.getByRole('button', { name: 'Add step' }));
		await expect.poll(() => edits.length).toBe(1);
		expect(edits[0]).toMatchObject({
			op: 'insertAt',
			exprSource: '^{:id "delay-1"} (wf/delay 300000)'
		});
	});
});
