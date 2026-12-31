import '../../../routes/layout.css';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import type { FlowGraphView, UiEdit } from '../types';
import HelpersDrawer from './HelpersDrawer.svelte';

const FLOW_GRAPH = {
	workflowName: 'Spec',
	config: { requires: [] },
	nodes: [{ id: 'log-total', kind: 'Log', label: 'log-total', writes: [] }],
	edges: [],
	helpers: [
		{
			name: 'apply-discount',
			params: ['amount', 'rate'],
			span: { start: 0, end: 0 },
			sourceSnippet: '(defn- apply-discount [amount rate] (* amount (- 1 rate)))',
			calledBy: ['log-total'],
			canFail: false
		},
		{
			name: 'mock-erp-update',
			params: ['doc'],
			span: { start: 0, end: 0 },
			sourceSnippet: '(defn- mock-erp-update [doc] (fail {:code "E" :message "boom"}))',
			calledBy: [],
			canFail: true
		}
	]
} as unknown as FlowGraphView;

async function mountDrawer() {
	const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
	const onSelectNode = vi.fn();
	// A toolbar along the top right, as in the Studio, that the sheet must leave visible.
	const toolbar = document.createElement('div');
	toolbar.dataset.testid = 'fake-toolbar';
	Object.assign(toolbar.style, {
		position: 'fixed',
		top: '46px',
		right: '0',
		height: '52px',
		width: '600px'
	});
	document.body.appendChild(toolbar);
	await render(HelpersDrawer, {
		props: { open: true, flowGraph: FLOW_GRAPH, onApplyEdit, onSelectNode }
	});
	const drawer = page.getByTestId('studio-helpers-drawer');
	await expect.element(drawer).toBeVisible();
	return { drawer, toolbar, onApplyEdit, onSelectNode };
}

afterEach(() => {
	document.body.innerHTML = '';
});

describe('HelpersDrawer', () => {
	it('sits below the toolbar instead of covering its buttons', async () => {
		const { drawer, toolbar } = await mountDrawer();
		const sheet = drawer.element().getBoundingClientRect();
		expect(sheet.top).toBeGreaterThanOrEqual(toolbar.getBoundingClientRect().bottom);
		expect(sheet.bottom).toBeLessThanOrEqual(window.innerHeight);
	});

	it('shows the whole Body field, scrolling inside the sheet when needed', async () => {
		const { drawer } = await mountDrawer();
		const body = drawer.getByLabelText('Body').element() as HTMLTextAreaElement;
		body.scrollIntoView({ block: 'nearest' });
		const scroller = body.closest('.overflow-y-auto') as HTMLElement;
		expect(scroller).not.toBeNull();
		const field = body.getBoundingClientRect();
		const view = scroller.getBoundingClientRect();
		expect(field.top).toBeGreaterThanOrEqual(view.top - 0.5);
		expect(field.bottom).toBeLessThanOrEqual(view.bottom + 0.5);
		// The Save button is reachable too.
		const save = drawer.getByRole('button', { name: 'Save' }).element();
		save.scrollIntoView({ block: 'nearest' });
		expect(save.getBoundingClientRect().bottom).toBeLessThanOrEqual(view.bottom + 0.5);
	});

	it('says "Helpers" once and shows no DSL keywords', async () => {
		const { drawer } = await mountDrawer();
		const el = drawer.element();
		// Source previews are code by design; everything else is words.
		const words = Array.from(el.querySelectorAll('*'))
			.filter((n) => n.tagName !== 'PRE' && !n.closest('pre'))
			.map((n) =>
				Array.from(n.childNodes)
					.filter((c) => c.nodeType === Node.TEXT_NODE)
					.map((c) => c.textContent)
					.join('')
			)
			.join(' ');
		expect(words.match(/Helpers?/g)).toEqual(['Helpers']);
		expect(words).not.toMatch(/defn|Clojure/);
	});

	it('names callers by step name and selects them', async () => {
		const { drawer, onSelectNode } = await mountDrawer();
		await userEvent.click(drawer.getByRole('button', { name: 'Log total' }));
		expect(onSelectNode).toHaveBeenCalledWith('log-total');
	});

	it('saves a new helper with the same edit as before', async () => {
		const { drawer, onApplyEdit } = await mountDrawer();
		await userEvent.fill(drawer.getByLabelText(/^Name$/), 'double');
		await userEvent.fill(drawer.getByLabelText('Params'), '[x]');
		await userEvent.fill(drawer.getByLabelText('Body'), '(* 2 x)');
		await userEvent.click(drawer.getByRole('button', { name: 'Save' }));
		expect(onApplyEdit).toHaveBeenCalledWith({
			op: 'upsertHelper',
			name: 'double',
			params: ['x'],
			bodySource: '(* 2 x)'
		});
	});

	it('shows a can-fail badge only on helpers that can fail', async () => {
		const { drawer } = await mountDrawer();
		const badges = drawer.getByTestId('helper-can-fail-badge').elements();
		expect(badges).toHaveLength(1);
		expect(badges[0].textContent?.trim()).toBe('can fail');
	});
});
