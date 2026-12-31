<script lang="ts">
	// A node's note: the comment above its construct in the source, written with UiEdit SetNote
	// as the person types (on blur, and after a pause). The Start node carries the workflow's
	// own note (the comment above `(ns …)`).
	import { onDestroy } from 'svelte';
	import type { UiEdit } from '../types';
	import { createAutoApply } from './panel-words';

	let {
		nodeId,
		note,
		readonly = false,
		onApplyEdit
	}: {
		nodeId: string;
		note: string | undefined;
		readonly?: boolean;
		onApplyEdit?: (edit: UiEdit) => Promise<boolean> | boolean | void;
	} = $props();

	let draft = $state('');
	let lastNodeId = '';
	let lastNote: string | undefined = undefined;
	let dirty = false;
	let lastSent: string | null = null;

	const auto = createAutoApply(async () => {
		dirty = false;
		await write(draft.trim() ? draft : null);
	});

	$effect.pre(() => {
		// Reset the draft when another node is selected or the note changes underneath.
		const id = nodeId;
		const n = note;
		if (id !== lastNodeId) {
			auto.cancel();
			lastNodeId = id;
			lastNote = n;
			draft = n ?? '';
			dirty = false;
			lastSent = null;
		} else if (n !== lastNote) {
			lastNote = n;
			lastSent = null;
			if (!dirty) draft = n ?? '';
		}
	});

	const current = $derived(note ?? '');

	async function write(text: string | null) {
		if (readonly || nodeId !== lastNodeId) return;
		const key = text ?? '';
		if (key.trim() === current.trim() || key === lastSent) return;
		lastSent = key;
		await onApplyEdit?.({ op: 'setNote', nodeId, text });
	}

	onDestroy(() => auto.flushIfPending());
</script>

<section data-testid="studio-note-editor" class="space-y-1">
	<div class="flex items-center justify-between">
		<label for="inspector-note-{nodeId}" class="block text-meta text-secondary">Note</label>
		{#if current && !readonly}
			<button
				type="button"
				class="text-meta text-secondary hover:text-failed-text"
				onclick={() => {
					auto.cancel();
					draft = '';
					dirty = false;
					void write(null);
				}}
			>
				Remove note
			</button>
		{/if}
	</div>
	<textarea
		id="inspector-note-{nodeId}"
		rows={3}
		disabled={readonly}
		placeholder="Why this step is here, what to watch for…"
		bind:value={draft}
		oninput={() => {
			dirty = true;
			auto.schedule();
		}}
		onblur={() => void auto.flush()}
		class="w-full rounded-control border border-line bg-white p-2 text-support text-ink disabled:bg-tint"
	></textarea>
	<p class="text-meta text-muted">Kept beside this step on the canvas.</p>
</section>
