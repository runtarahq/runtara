<script lang="ts">
	import type { Snippet } from 'svelte';
	import Redo2 from '@lucide/svelte/icons/redo-2';
	import Undo2 from '@lucide/svelte/icons/undo-2';
	import Button from '#lib/ui/Button.svelte';
	import type { StudioViewMode } from './studio.svelte';
	import StudioMoreMenu from './StudioMoreMenu.svelte';

	// The Studio header (spec 15, audit 3 + 7). Left: where the draft stands and what the
	// canvas shows. Right, in three groups: Undo · Redo as icons, the ⋯ menu for everything
	// off the main path (Discard draft included), then the two primary actions, Test run and
	// Publish. The workspace keeps the state; this only lays it out.
	let {
		status,
		view,
		extra,
		canUndo,
		canRedo,
		editLocked,
		onUndo,
		onRedo,
		editing,
		discardDisabled,
		onDiscard,
		viewMode,
		showBindings,
		showNotes,
		showSnapshotWeights = false,
		onViewChange,
		onToggleBindings,
		onToggleNotes,
		onToggleSnapshotWeights,
		onFormat,
		onValidate,
		onHelpers,
		onDuplicate,
		canRun,
		runDisabled,
		running,
		onRun,
		publishDisabled,
		publishing,
		publishTitle,
		onPublish
	}: {
		/** The draft's state line: Live / Editing, problems, the last word from the server. */
		status: Snippet;
		/** Steps / A run, and the run picker in A run. */
		view: Snippet;
		/** The route's own extra controls, after Publish. */
		extra?: Snippet;
		canUndo: boolean;
		canRedo: boolean;
		editLocked: boolean;
		onUndo: () => void;
		onRedo: () => void;
		/** A draft is open, so Discard draft is offered in ⋯. */
		editing: boolean;
		discardDisabled: boolean;
		onDiscard: () => void;
		viewMode: StudioViewMode;
		showBindings: boolean;
		showNotes: boolean;
		showSnapshotWeights?: boolean;
		onViewChange: (mode: StudioViewMode) => void;
		onToggleBindings: () => void;
		onToggleNotes: () => void;
		onToggleSnapshotWeights?: () => void;
		onFormat: () => void;
		onValidate: () => void;
		onHelpers: () => void;
		onDuplicate?: () => void;
		canRun: boolean;
		runDisabled: boolean;
		running: boolean;
		onRun: () => void;
		publishDisabled: boolean;
		publishing: boolean;
		publishTitle?: string;
		onPublish: () => void;
	} = $props();

	const isMac =
		typeof navigator !== 'undefined' && /mac|iphone|ipad|ipod/i.test(navigator.platform ?? '');
	const undoKeys = isMac ? '⌘Z' : 'Ctrl+Z';
	const redoKeys = isMac ? '⇧⌘Z' : 'Ctrl+Shift+Z';

	const iconButton =
		'inline-flex size-8 items-center justify-center text-secondary hover:bg-tint hover:text-ink disabled:text-muted disabled:hover:bg-transparent';
</script>

<header
	data-testid="studio-toolbar"
	class="flex flex-wrap items-center justify-between gap-2 border-b border-hairline bg-white px-3 py-2"
>
	<div class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
		{@render status()}
		{@render view()}
	</div>

	<div class="flex flex-wrap items-center gap-2">
		<div
			role="group"
			aria-label="History"
			class="flex items-center overflow-hidden rounded-control border border-hairline"
			data-testid="studio-history"
		>
			<button
				type="button"
				class={iconButton}
				aria-label="Undo"
				title="Undo ({undoKeys})"
				aria-keyshortcuts={isMac ? 'Meta+Z' : 'Control+Z'}
				disabled={editLocked || !canUndo}
				onclick={onUndo}
				data-testid="studio-undo"
			>
				<Undo2 class="size-4" strokeWidth={1.5} aria-hidden="true" />
			</button>
			<span class="h-5 w-px bg-hairline" aria-hidden="true"></span>
			<button
				type="button"
				class={iconButton}
				aria-label="Redo"
				title="Redo ({redoKeys})"
				aria-keyshortcuts={isMac ? 'Meta+Shift+Z' : 'Control+Shift+Z'}
				disabled={editLocked || !canRedo}
				onclick={onRedo}
				data-testid="studio-redo"
			>
				<Redo2 class="size-4" strokeWidth={1.5} aria-hidden="true" />
			</button>
		</div>

		<StudioMoreMenu
			{viewMode}
			{showBindings}
			{showNotes}
			{showSnapshotWeights}
			readonly={editLocked}
			{onViewChange}
			{onToggleBindings}
			{onToggleNotes}
			{onToggleSnapshotWeights}
			{onFormat}
			{onValidate}
			{onHelpers}
			{onDuplicate}
			onDiscard={editing ? onDiscard : undefined}
			{discardDisabled}
		/>

		<div class="flex items-center gap-1.5">
			{#if canRun}<Button
					variant="secondary"
					disabled={runDisabled}
					aria-busy={running}
					onclick={onRun}
					testid="test-run"
				>
					{running ? 'Starting…' : 'Test run'}
				</Button>{/if}
			<Button
				variant="brand"
				disabled={publishDisabled}
				aria-busy={publishing}
				title={publishTitle}
				onclick={onPublish}
			>
				Publish
			</Button>
		</div>

		{@render extra?.()}
	</div>
</header>
