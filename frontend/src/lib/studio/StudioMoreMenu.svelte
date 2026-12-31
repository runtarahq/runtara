<script lang="ts">
	import type { Component } from 'svelte';
	import BookOpen from '@lucide/svelte/icons/book-open';
	import Check from '@lucide/svelte/icons/check';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import Code from '@lucide/svelte/icons/code';
	import Copy from '@lucide/svelte/icons/copy';
	import Columns2 from '@lucide/svelte/icons/columns-2';
	import Ellipsis from '@lucide/svelte/icons/ellipsis';
	import Gauge from '@lucide/svelte/icons/gauge';
	import Link from '@lucide/svelte/icons/link';
	import StickyNote from '@lucide/svelte/icons/sticky-note';
	import TextAlignStart from '@lucide/svelte/icons/text-align-start';
	import Trash from '@lucide/svelte/icons/trash';
	import Workflow from '@lucide/svelte/icons/workflow';
	import type { StudioViewMode } from './studio.svelte';

	// The editor's ⋯ menu (audit item 7): the tools that are not the main path. The canvas
	// toggles only show where there is a canvas. Discard draft is here, not in the header: it is
	// rare and cannot be undone, so it should not sit one slip away from Undo.
	let {
		viewMode,
		showBindings,
		showNotes,
		showSnapshotWeights = false,
		readonly = false,
		onViewChange,
		onToggleBindings,
		onToggleNotes,
		onToggleSnapshotWeights,
		onFormat,
		onValidate,
		onHelpers,
		onDuplicate,
		onDiscard,
		discardDisabled = false
	}: {
		viewMode: StudioViewMode;
		showBindings: boolean;
		showNotes: boolean;
		showSnapshotWeights?: boolean;
		readonly?: boolean;
		onViewChange: (mode: StudioViewMode) => void;
		onToggleBindings: () => void;
		onToggleNotes: () => void;
		onToggleSnapshotWeights?: () => void;
		onFormat: () => void;
		onValidate: () => void;
		onHelpers: () => void;
		/** Given when the user may create workflows: Duplicate… copies this one under a new name. */
		onDuplicate?: () => void;
		/** Given while a draft is open: Discard draft sits last, apart, in the failed tone. */
		onDiscard?: () => void;
		discardDisabled?: boolean;
	} = $props();

	let open = $state(false);
	let triggerEl: HTMLButtonElement | undefined = $state();
	let menuEl: HTMLDivElement | undefined = $state();

	const VIEWS: Array<{ value: StudioViewMode; label: string; icon: Component }> = [
		{ value: 'flow', label: 'Flow', icon: Workflow },
		{ value: 'split', label: 'Split', icon: Columns2 },
		{ value: 'code', label: 'Code', icon: Code }
	];
	const ITEMS = '[role="menuitem"],[role="menuitemradio"],[role="menuitemcheckbox"]';

	function close(restore = true) {
		open = false;
		if (restore) triggerEl?.focus();
	}

	function pick(action: () => void, keepOpen = false) {
		action();
		if (!keepOpen) close();
	}

	function onWindowKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && open) {
			e.preventDefault();
			e.stopPropagation();
			close();
		}
	}

	function onMenuKey(e: KeyboardEvent) {
		const items = [...(menuEl?.querySelectorAll<HTMLElement>(ITEMS) ?? [])].filter(
			(el) => !(el as HTMLButtonElement).disabled
		);
		if (!items.length) return;
		const idx = items.indexOf(document.activeElement as HTMLElement);
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			items[(idx + 1) % items.length]?.focus();
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			items[(idx - 1 + items.length) % items.length]?.focus();
		} else if (e.key === 'Home') {
			e.preventDefault();
			items[0]?.focus();
		} else if (e.key === 'End') {
			e.preventDefault();
			items[items.length - 1]?.focus();
		}
	}

	$effect(() => {
		if (!open) return;
		queueMicrotask(() => {
			menuEl
				?.querySelector<HTMLElement>(
					'[role="menuitem"]:not(:disabled),[role="menuitemradio"],[role="menuitemcheckbox"]'
				)
				?.focus();
		});
	});

	// Each item leads with a small, quiet icon: it helps the eye find the item, the words still say it.
	const iconClass = 'size-4 shrink-0 text-muted';
	const itemClass =
		'flex min-h-8 w-full items-center justify-between gap-3 rounded-control px-2.5 py-1.5 text-left hover:bg-tint disabled:text-muted disabled:hover:bg-transparent';
</script>

<svelte:window onkeydown={onWindowKey} />

<div class="relative">
	<button
		bind:this={triggerEl}
		type="button"
		class="inline-flex h-8 w-8 items-center justify-center rounded-control text-secondary hover:bg-tint hover:text-ink"
		aria-label="More"
		aria-haspopup="menu"
		aria-expanded={open}
		data-testid="studio-more"
		onclick={() => (open = !open)}
	>
		<Ellipsis class="size-4" strokeWidth={1.5} aria-hidden="true" />
	</button>
	{#if open}
		<button
			type="button"
			tabindex="-1"
			class="fixed inset-0 z-40 cursor-default"
			aria-label="Close the menu"
			onclick={() => close(false)}
		></button>
		<div
			bind:this={menuEl}
			class="absolute top-9 right-0 z-50 w-56 rounded-container border border-hairline bg-white p-1.5 text-support shadow-popover"
			role="menu"
			aria-label="More"
			tabindex="-1"
			onkeydown={onMenuKey}
			data-testid="studio-more-menu"
		>
			<button
				type="button"
				role="menuitem"
				class={itemClass}
				disabled={readonly}
				onclick={() => pick(onFormat)}
			>
				<span class="flex items-center gap-2">
					<TextAlignStart class={iconClass} strokeWidth={1.5} aria-hidden="true" />Format
				</span>
			</button>
			<button type="button" role="menuitem" class={itemClass} onclick={() => pick(onValidate)}>
				<span class="flex items-center gap-2">
					<CircleCheck class={iconClass} strokeWidth={1.5} aria-hidden="true" />Validate
				</span>
			</button>
			<button type="button" role="menuitem" class={itemClass} onclick={() => pick(onHelpers)}>
				<span class="flex items-center gap-2">
					<BookOpen class={iconClass} strokeWidth={1.5} aria-hidden="true" />Helpers
				</span>
			</button>
			{#if onDuplicate}
				<button
					type="button"
					role="menuitem"
					class={itemClass}
					data-testid="studio-duplicate"
					onclick={() => pick(onDuplicate)}
				>
					<span class="flex items-center gap-2">
						<Copy class={iconClass} strokeWidth={1.5} aria-hidden="true" />Duplicate…
					</span>
				</button>
			{/if}

			<div class="my-1 border-t border-hairline" role="separator"></div>
			<p class="px-2.5 pt-1 pb-0.5 text-micro text-muted" id="studio-more-view">View</p>
			<div role="group" aria-labelledby="studio-more-view">
				{#each VIEWS as v (v.value)}
					<button
						type="button"
						role="menuitemradio"
						aria-checked={viewMode === v.value}
						class={itemClass}
						onclick={() => pick(() => onViewChange(v.value))}
					>
						<span class="flex items-center gap-2">
							<v.icon class={iconClass} strokeWidth={1.5} aria-hidden="true" />{v.label}
						</span>
						{#if viewMode === v.value}<Check
								class="size-4 text-secondary"
								strokeWidth={1.5}
								aria-hidden="true"
							/>{/if}
					</button>
				{/each}
			</div>

			{#if viewMode !== 'code'}
				<div class="my-1 border-t border-hairline" role="separator"></div>
				<button
					type="button"
					role="menuitemcheckbox"
					aria-checked={showBindings}
					class={itemClass}
					onclick={() => pick(onToggleBindings, true)}
				>
					<span class="flex items-center gap-2">
						<Link class={iconClass} strokeWidth={1.5} aria-hidden="true" />Show bindings
					</span>
					{#if showBindings}<Check
							class="size-4 text-secondary"
							strokeWidth={1.5}
							aria-hidden="true"
						/>{/if}
				</button>
				<button
					type="button"
					role="menuitemcheckbox"
					aria-checked={showNotes}
					class={itemClass}
					onclick={() => pick(onToggleNotes, true)}
				>
					<span class="flex items-center gap-2">
						<StickyNote class={iconClass} strokeWidth={1.5} aria-hidden="true" />Notes
					</span>
					{#if showNotes}<Check
							class="size-4 text-secondary"
							strokeWidth={1.5}
							aria-hidden="true"
						/>{/if}
				</button>
				{#if onToggleSnapshotWeights}
					<button
						type="button"
						role="menuitemcheckbox"
						aria-checked={showSnapshotWeights}
						class={itemClass}
						data-testid="studio-toggle-snapshot-weights"
						onclick={() => pick(onToggleSnapshotWeights, true)}
					>
						<span class="flex items-center gap-2">
							<Gauge class={iconClass} strokeWidth={1.5} aria-hidden="true" />Snapshot weights
						</span>
						{#if showSnapshotWeights}<Check
								class="size-4 text-secondary"
								strokeWidth={1.5}
								aria-hidden="true"
							/>{/if}
					</button>
				{/if}
			{/if}

			{#if onDiscard}
				<div class="my-1 border-t border-hairline" role="separator"></div>
				<button
					type="button"
					role="menuitem"
					class="{itemClass} text-failed-text"
					disabled={readonly || discardDisabled}
					data-testid="studio-discard-draft"
					onclick={() => pick(onDiscard, false)}
				>
					<span class="flex items-center gap-2">
						<Trash class="size-4 shrink-0" strokeWidth={1.5} aria-hidden="true" />Discard draft…
					</span>
				</button>
			{/if}
		</div>
	{/if}
</div>
