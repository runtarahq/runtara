<script lang="ts">
	import { tick } from 'svelte';
	import type { FlowGraphView, FlowNode, MoveDirection, UiEdit } from '../types';
	import { stepName } from '../words';
	import { getLexicalSiblingNeighbors, wouldInvertDataFlow } from './inspector-helpers';
	import { placePopover } from './popover-placement';

	let {
		open = $bindable(false),
		x = 0,
		y = 0,
		node = null,
		flowGraph = null,
		readonly = false,
		onApplyEdit,
		onRequestConfirmWarning,
		onAddNote
	}: {
		open: boolean;
		x: number;
		y: number;
		node: FlowNode | null;
		flowGraph: FlowGraphView | null;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		onRequestConfirmWarning: (title: string, message: string, edit: UiEdit) => void;
		/** Opens the step's note for writing; the "Add a note" item is shown only when given. */
		onAddNote?: (nodeId: string) => void;
	} = $props();

	let menuEl = $state<HTMLDivElement | undefined>(undefined);

	const canDelete = $derived(
		Boolean(node && node.kind !== 'Start' && node.kind !== 'Finish' && node.kind !== 'Merge')
	);

	const neighbors = $derived(
		node && flowGraph
			? getLexicalSiblingNeighbors(flowGraph, node.id)
			: { prevId: null, nextId: null }
	);

	const canMove = $derived(canDelete);
	const canWrap = $derived(canDelete);
	const canUnwrap = $derived(
		Boolean(
			node &&
			(node.kind === 'If' ||
				node.kind === 'Cond' ||
				node.kind === 'Case' ||
				node.kind === 'Parallel' ||
				node.kind === 'Split' ||
				node.kind === 'Loop' ||
				node.kind === 'Try' ||
				node.kind === 'WaitForSignal')
		)
	);

	function getDownstreamList(nodeId: string): string[] {
		const edges = flowGraph?.dataFlowEdges ?? [];
		const result: string[] = [];
		const visited: Record<string, true> = { [nodeId]: true };
		const queue = [nodeId];
		while (queue.length > 0) {
			const cur = queue.shift()!;
			for (const e of edges) {
				if (e.fromNodeId !== cur) continue;
				if (!visited[e.toNodeId]) {
					visited[e.toNodeId] = true;
					result.push(e.toNodeId);
					queue.push(e.toNodeId);
				}
			}
		}
		return result;
	}

	async function runEdit(edit: UiEdit) {
		open = false;
		if (readonly) return;
		await onApplyEdit(edit);
	}

	function formatNodeIds(ids: string[]): string {
		if (!flowGraph) return ids.join(', ');
		return ids
			.map((id) => {
				const found = flowGraph.nodes.find((n) => n.id === id);
				if (!found) return id;
				if (found.kind === 'Binding') return found.label?.trim() || found.id;
				return stepName(found);
			})
			.join(', ');
	}

	function handleMove(direction: MoveDirection) {
		if (!node || !flowGraph || readonly) return;
		const edit: UiEdit = { op: 'moveBinding', nodeId: node.id, direction };
		const check = wouldInvertDataFlow(flowGraph, node.id, direction);
		if (check.inverts) {
			open = false;
			const relation =
				direction === 'up'
					? 'puts it before steps it depends on'
					: 'puts it after steps that use its result';
			onRequestConfirmWarning(
				direction === 'up'
					? 'This step depends on an earlier one'
					: 'Later steps depend on this one',
				`Moving “${stepName(node)}” ${direction} ${relation}: ${formatNodeIds(check.conflicts)}.`,
				edit
			);
			return;
		}
		void runEdit(edit);
	}

	function handleDelete() {
		if (!node || readonly) return;
		const edit: UiEdit = { op: 'deleteNode', nodeId: node.id };
		const consumers = getDownstreamList(node.id);
		if (consumers.length > 0) {
			open = false;
			onRequestConfirmWarning(
				'Later steps use this step',
				`Removing “${stepName(node)}” may break the steps that use its result: ${formatNodeIds(consumers)}.`,
				edit
			);
			return;
		}
		void runEdit(edit);
	}

	function nextParallelBranchName(): string {
		const used = collectExistingStepIds();
		const localCount = node?.detail.kind === 'parallel' ? (node.detail.branches?.length ?? 0) : 0;
		let idx = localCount + 1;
		while (Object.prototype.hasOwnProperty.call(used, `branch-${idx}`)) {
			idx += 1;
		}
		return `branch-${idx}`;
	}

	function collectExistingStepIds(): Record<string, true> {
		const ids: Record<string, true> = {};
		for (const n of flowGraph?.nodes ?? []) {
			ids[n.id] = true;
			if (n.runtimeStepId) ids[n.runtimeStepId] = true;
			for (const alt of n.altRuntimeStepIds ?? []) ids[alt] = true;
			if (n.detail.kind === 'parallel') {
				for (const br of n.detail.branches ?? []) {
					ids[br.name] = true;
				}
			}
		}
		return ids;
	}

	function nextUniqueBranchName(base: string, used: Record<string, true>): string {
		if (!Object.prototype.hasOwnProperty.call(used, base)) {
			used[base] = true;
			return base;
		}
		let idx = 2;
		while (Object.prototype.hasOwnProperty.call(used, `${base}-${idx}`)) {
			idx += 1;
		}
		const candidate = `${base}-${idx}`;
		used[candidate] = true;
		return candidate;
	}

	function nextWrapParallelBranches(): { branchName: string; secondBranchName: string } {
		const used = collectExistingStepIds();
		return {
			branchName: nextUniqueBranchName('main', used),
			secondBranchName: nextUniqueBranchName('secondary', used)
		};
	}

	interface MenuItem {
		id: string;
		label: string;
		/** Keyboard hint shown on the right; only for keys this menu handles. */
		hint?: string;
		hintLabel?: string;
		danger?: boolean;
		disabled?: boolean;
		run: () => void;
	}

	function wrapParallel(nodeId: string) {
		const { branchName, secondBranchName } = nextWrapParallelBranches();
		void runEdit({
			op: 'wrapInParallel',
			nodeId,
			branchName,
			secondBranchName,
			secondBranchSource: '(wf/delay 50)'
		});
	}

	/** The menu in sections; each inner list is separated by a rule. Remove is always last. */
	const sections = $derived.by<MenuItem[][]>(() => {
		if (!node) return [];
		const n = node;
		const out: MenuItem[][] = [];

		if (canMove) {
			out.push([
				{
					id: 'move-up',
					label: 'Move up',
					hint: '⌥↑',
					hintLabel: 'Option+Up',
					disabled: readonly || !neighbors.prevId,
					run: () => handleMove('up')
				},
				{
					id: 'move-down',
					label: 'Move down',
					hint: '⌥↓',
					hintLabel: 'Option+Down',
					disabled: readonly || !neighbors.nextId,
					run: () => handleMove('down')
				}
			]);
		}

		if (onAddNote) {
			out.push([
				{
					id: 'note',
					label: n.note?.trim() ? 'Edit the note' : 'Add a note',
					disabled: readonly,
					run: () => {
						open = false;
						onAddNote?.(n.id);
					}
				}
			]);
		}

		if (canWrap) {
			out.push([
				{
					id: 'wrap-if',
					label: 'Put inside Yes / no',
					disabled: readonly,
					run: () => void runEdit({ op: 'wrapInIf', nodeId: n.id, condSource: 'true' })
				},
				{
					id: 'wrap-try',
					label: 'Put inside If it fails',
					disabled: readonly,
					run: () => void runEdit({ op: 'wrapInTry', nodeId: n.id })
				},
				{
					id: 'wrap-split',
					label: 'Repeat for each item',
					disabled: readonly,
					run: () => void runEdit({ op: 'wrapInSplit', nodeId: n.id, collectionSource: '[1 2]' })
				},
				{
					id: 'wrap-while',
					label: 'Repeat while…',
					disabled: readonly,
					run: () =>
						void runEdit({
							op: 'wrapInWhile',
							nodeId: n.id,
							conditionSource: '(< idx 3)',
							prevVar: 'prev',
							indexVar: 'idx'
						})
				},
				{
					id: 'wrap-parallel',
					label: 'Run at the same time',
					disabled: readonly,
					run: () => wrapParallel(n.id)
				}
			]);
		}

		const containerItems: MenuItem[] = [];
		if (n.kind === 'Parallel') {
			containerItems.push({
				id: 'add-branch',
				label: 'Add another branch',
				disabled: readonly,
				run: () =>
					void runEdit({
						op: 'addParallelBranch',
						nodeId: n.id,
						branchName: nextParallelBranchName()
					})
			});
		} else if (n.kind === 'Cond') {
			containerItems.push({
				id: 'add-cond-arm',
				label: 'Add a path with a condition',
				disabled: readonly,
				run: () => void runEdit({ op: 'addCondArm', nodeId: n.id })
			});
		} else if (n.kind === 'Case') {
			containerItems.push({
				id: 'add-case-arm',
				label: 'Add a route',
				disabled: readonly,
				run: () => void runEdit({ op: 'addCaseArm', nodeId: n.id })
			});
		} else if (n.kind === 'Try') {
			containerItems.push({
				id: 'add-catch-arm',
				label: 'Add another way to handle the failure',
				disabled: readonly,
				run: () => void runEdit({ op: 'addTryCatchArm', nodeId: n.id })
			});
		}
		if (canUnwrap) {
			containerItems.push({
				id: 'unwrap',
				label: 'Remove the wrapper',
				disabled: readonly,
				run: () => void runEdit({ op: 'unwrapContainer', nodeId: n.id })
			});
		}
		if (containerItems.length) out.push(containerItems);

		if (canDelete) {
			out.push([
				{
					id: 'remove',
					label: 'Remove',
					hint: '⌫',
					hintLabel: 'Delete',
					danger: true,
					disabled: readonly,
					run: handleDelete
				}
			]);
		}
		return out;
	});

	let menuWidth = $state(224);
	let menuHeight = $state(0);
	let viewportWidth = $state(1280);
	let viewportHeight = $state(800);
	let returnFocusTo: HTMLElement | null = null;

	const placement = $derived(
		placePopover(
			{ x, y },
			{ width: menuWidth, height: menuHeight },
			{ width: viewportWidth, height: viewportHeight },
			{ gap: 2, lead: 0 }
		)
	);

	function menuItems(): HTMLButtonElement[] {
		return Array.from(
			menuEl?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)') ?? []
		);
	}

	let wasOpen = false;
	$effect(() => {
		if (open && node && !wasOpen) {
			wasOpen = true;
			const active = typeof document !== 'undefined' ? document.activeElement : null;
			returnFocusTo = active instanceof HTMLElement ? active : null;
			void tick().then(() => menuItems()[0]?.focus());
		} else if (!open && wasOpen) {
			wasOpen = false;
			const target = returnFocusTo;
			returnFocusTo = null;
			if (target && target.isConnected) target.focus();
		}
	});

	function handleWindowPointerDown(e: PointerEvent) {
		if (!open) return;
		const target = e.target as globalThis.Node | null;
		if (menuEl && target && menuEl.contains(target)) return;
		open = false;
	}

	function handleWindowKeyDown(e: KeyboardEvent) {
		if (!open || !node) return;
		if (e.key === 'Escape') {
			e.preventDefault();
			open = false;
			return;
		}
		if (e.key === 'Delete' || e.key === 'Backspace') {
			if (!canDelete || readonly) return;
			e.preventDefault();
			handleDelete();
			return;
		}
		if (e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
			if (!canMove || readonly) return;
			const up = e.key === 'ArrowUp';
			if (up ? !neighbors.prevId : !neighbors.nextId) return;
			e.preventDefault();
			handleMove(up ? 'up' : 'down');
			return;
		}
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
			const items = menuItems();
			if (items.length === 0) return;
			e.preventDefault();
			const current = items.indexOf(document.activeElement as HTMLButtonElement);
			let next: number;
			if (e.key === 'Home') next = 0;
			else if (e.key === 'End') next = items.length - 1;
			else if (e.key === 'ArrowDown') next = current < 0 ? 0 : (current + 1) % items.length;
			else next = current < 0 ? items.length - 1 : (current - 1 + items.length) % items.length;
			items[next]?.focus();
		}
	}
</script>

<svelte:window
	bind:innerWidth={viewportWidth}
	bind:innerHeight={viewportHeight}
	onpointerdown={handleWindowPointerDown}
	onkeydown={handleWindowKeyDown}
/>

{#if open && node && sections.length > 0}
	<div
		bind:this={menuEl}
		bind:offsetWidth={menuWidth}
		bind:offsetHeight={menuHeight}
		data-testid="studio-node-context-menu"
		role="menu"
		aria-label="Step actions"
		style:--menu-x="{placement.left}px"
		style:--menu-y="{placement.top}px"
		class="studio-context-menu fixed z-50 min-w-56 rounded-control border border-line bg-white py-1 shadow-popover"
	>
		{#each sections as section, i (section[0]?.id ?? i)}
			{#if i > 0}
				<div role="separator" class="my-1 border-t border-hairline"></div>
			{/if}
			{#each section as item (item.id)}
				<button
					type="button"
					role="menuitem"
					data-item={item.id}
					disabled={item.disabled}
					aria-keyshortcuts={item.hintLabel}
					class="flex w-full items-center gap-6 px-3 py-1.5 text-left text-meta outline-none disabled:text-muted {item.danger
						? 'text-failed-text hover:bg-failed-surface focus-visible:bg-failed-surface'
						: 'text-ink hover:bg-tint focus-visible:bg-tint'}"
					onclick={item.run}
				>
					<span class="flex-1">{item.label}</span>
					{#if item.hint}
						<kbd
							aria-hidden="true"
							class="rounded border border-hairline px-1 font-sans text-2xs text-muted"
						>
							{item.hint}
						</kbd>
					{/if}
				</button>
			{/each}
		{/each}
	</div>
{/if}
