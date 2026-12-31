import '../../../routes/layout.css';
import '../studio-workspace.css';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import type { FlowGraphView, UiEdit } from '../types';
import { ensureWasmLoaded, projectLispFlowGraph } from '../wasm';
import NodeContextMenu from './NodeContextMenu.svelte';

const SOURCE = `(ns spec.menu
  (:require [runtara.core :as wf]))

(def config
  {:name "Menu"})

(defn run [data]
  (let [a 10
        x (+ a 1)
        _ ^{:id "log-y"} (wf/log :info "hello")
        _ ^{:id "delay-z"} (wf/delay 50)]
    {:x x}))
`;

let flowGraph: FlowGraphView;

async function mountMenu(nodeId: string, props: Record<string, unknown> = {}) {
	const node = flowGraph.nodes.find((n) => n.id === nodeId) ?? null;
	expect(node).not.toBeNull();
	const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
	const onRequestConfirmWarning = vi.fn();
	const screen = await render(NodeContextMenu, {
		props: {
			open: true,
			x: 40,
			y: 40,
			node,
			flowGraph,
			onApplyEdit,
			onRequestConfirmWarning,
			...props
		}
	});
	const menu = page.getByTestId('studio-node-context-menu');
	await expect.element(menu).toBeVisible();
	return { screen, menu, onApplyEdit, onRequestConfirmWarning };
}

function itemLabels(): string[] {
	return Array.from(document.querySelectorAll('[role="menuitem"]')).map(
		(el) => el.querySelector('span')?.textContent?.trim() ?? ''
	);
}

describe('NodeContextMenu', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		const projected = await projectLispFlowGraph(SOURCE, null, {
			includePureBindings: true,
			includeHelpers: true
		});
		expect(projected.success).toBe(true);
		if (!projected.success) throw new Error('projection failed');
		flowGraph = projected.flowGraph;
	});

	afterEach(() => {
		document.body.innerHTML = '';
	});

	it('speaks in words, with Remove last and in red', async () => {
		const { menu } = await mountMenu('log-y', { onAddNote: vi.fn() });
		expect(itemLabels()).toEqual([
			'Move up',
			'Move down',
			'Add a note',
			'Put inside Yes / no',
			'Put inside If it fails',
			'Repeat for each item',
			'Repeat while…',
			'Run at the same time',
			'Remove'
		]);
		const text = menu.element().textContent ?? '';
		expect(text).not.toMatch(/Wrap in|Unwrap|Delete|\bif\b|\btry\b|split|parallel/);
		const remove = menu.getByRole('menuitem', { name: /^Remove/ }).element();
		expect(remove.className).toContain('text-failed-text');
	});

	it('shows shortcut hints right-aligned only for the keys it handles', async () => {
		const { menu } = await mountMenu('log-y');
		const hints = Array.from(menu.element().querySelectorAll('[role="menuitem"]')).map((el) => [
			el.querySelector('span')?.textContent?.trim(),
			el.querySelector('kbd')?.textContent?.trim() ?? null
		]);
		expect(hints).toEqual([
			['Move up', '⌥↑'],
			['Move down', '⌥↓'],
			['Put inside Yes / no', null],
			['Put inside If it fails', null],
			['Repeat for each item', null],
			['Repeat while…', null],
			['Run at the same time', null],
			['Remove', '⌫']
		]);
		const item = menu.getByRole('menuitem', { name: /^Remove/ }).element() as HTMLElement;
		const kbd = item.querySelector('kbd') as HTMLElement;
		expect(kbd.getBoundingClientRect().right).toBeGreaterThan(
			item.getBoundingClientRect().right - 16
		);
		expect(item.getAttribute('aria-keyshortcuts')).toBe('Delete');
	});

	it('keeps every UiEdit as before', async () => {
		const cases: [RegExp, UiEdit][] = [
			[/^Put inside Yes \/ no/, { op: 'wrapInIf', nodeId: 'log-y', condSource: 'true' }],
			[/^Put inside If it fails/, { op: 'wrapInTry', nodeId: 'log-y' }],
			[/^Repeat for each item/, { op: 'wrapInSplit', nodeId: 'log-y', collectionSource: '[1 2]' }],
			[
				/^Repeat while/,
				{
					op: 'wrapInWhile',
					nodeId: 'log-y',
					conditionSource: '(< idx 3)',
					prevVar: 'prev',
					indexVar: 'idx'
				}
			],
			[
				/^Run at the same time/,
				{
					op: 'wrapInParallel',
					nodeId: 'log-y',
					branchName: 'main',
					secondBranchName: 'secondary',
					secondBranchSource: '(wf/delay 50)'
				}
			]
		];
		for (const [name, edit] of cases) {
			const { menu, onApplyEdit, screen } = await mountMenu('log-y');
			await userEvent.click(menu.getByRole('menuitem', { name }));
			expect(onApplyEdit).toHaveBeenCalledWith(edit);
			await screen.unmount();
		}
	});

	it('Delete / Backspace removes while the menu is open', async () => {
		const { onApplyEdit, menu } = await mountMenu('log-y');
		await userEvent.keyboard('{Backspace}');
		expect(onApplyEdit).toHaveBeenCalledWith({ op: 'deleteNode', nodeId: 'log-y' });
		await expect.element(menu).not.toBeInTheDocument();
	});

	it('asks before removing a step later steps use', async () => {
		const { onApplyEdit, onRequestConfirmWarning } = await mountMenu('a');
		await userEvent.keyboard('{Delete}');
		expect(onApplyEdit).not.toHaveBeenCalled();
		expect(onRequestConfirmWarning).toHaveBeenCalledWith(
			expect.any(String),
			expect.stringContaining('Removing'),
			{ op: 'deleteNode', nodeId: 'a' }
		);
	});

	it('Option+Up moves the step up; arrows move focus through the items', async () => {
		const { onApplyEdit, menu } = await mountMenu('delay-z');
		const first = menu.getByRole('menuitem', { name: /^Move up/ });
		await expect.element(first).toHaveFocus();
		// The last step cannot move down, so focus skips the disabled item.
		await expect.element(menu.getByRole('menuitem', { name: /^Move down/ })).toBeDisabled();
		await userEvent.keyboard('{ArrowDown}');
		await expect
			.element(menu.getByRole('menuitem', { name: /^Put inside Yes \/ no/ }))
			.toHaveFocus();
		await userEvent.keyboard('{ArrowUp}');
		await expect.element(first).toHaveFocus();
		await userEvent.keyboard('{Alt>}{ArrowUp}{/Alt}');
		expect(onApplyEdit).toHaveBeenCalledWith({
			op: 'moveBinding',
			nodeId: 'delay-z',
			direction: 'up'
		});
	});

	it('offers the wrapper words on a box and Remove the wrapper', async () => {
		const projected = await projectLispFlowGraph(
			`(ns spec.box
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [p (let [a (future ^{:id "log-a"} (wf/log :info "A")) b (future ^{:id "log-b"} (wf/log :info "B"))] {:a @a :b @b})]
    p))
`,
			null,
			{ includePureBindings: true, includeHelpers: true }
		);
		expect(projected.success).toBe(true);
		if (!projected.success) return;
		const par = projected.flowGraph.nodes.find((n) => n.kind === 'Parallel');
		expect(par).toBeDefined();
		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		await render(NodeContextMenu, {
			props: {
				open: true,
				x: 40,
				y: 40,
				node: par!,
				flowGraph: projected.flowGraph,
				onApplyEdit,
				onRequestConfirmWarning: vi.fn()
			}
		});
		const labels = itemLabels();
		expect(labels).toContain('Add another branch');
		expect(labels).toContain('Remove the wrapper');
		expect(labels.at(-1)).toBe('Remove');
		await userEvent.click(page.getByRole('menuitem', { name: /^Remove the wrapper/ }));
		expect(onApplyEdit).toHaveBeenCalledWith({ op: 'unwrapContainer', nodeId: par!.id });
	});

	it('stays inside the viewport near the bottom-right corner', async () => {
		await mountMenu('log-y', { x: window.innerWidth - 4, y: window.innerHeight - 4 });
		const el = page.getByTestId('studio-node-context-menu').element() as HTMLElement;
		await expect
			.poll(() => {
				const r = el.getBoundingClientRect();
				return r.right <= window.innerWidth && r.bottom <= window.innerHeight;
			})
			.toBe(true);
	});

	it('Escape closes and returns focus', async () => {
		const opener = document.createElement('button');
		document.body.appendChild(opener);
		opener.focus();
		const { menu } = await mountMenu('log-y');
		await userEvent.keyboard('{Escape}');
		await expect.element(menu).not.toBeInTheDocument();
		expect(document.activeElement).toBe(opener);
	});
});
