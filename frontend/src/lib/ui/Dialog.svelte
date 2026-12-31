<script lang="ts">
	import type { Snippet } from 'svelte';

	let {
		open = $bindable(false),
		title,
		children,
		width = 440,
		align = 'center',
		onclose
	}: {
		open: boolean;
		title: string;
		children: Snippet;
		width?: number;
		align?: 'center' | 'top';
		onclose?: () => void;
	} = $props();
	let el: HTMLDialogElement | undefined = $state();
	let downOnBackdrop = false;

	$effect(() => {
		if (!el) return;
		if (open && !el.open) el.showModal();
		if (!open && el.open) el.close();
	});

	function handleClose() {
		open = false;
		onclose?.();
	}
</script>

<dialog
	bind:this={el}
	aria-label={title}
	onclose={handleClose}
	onpointerdown={(e) => {
		downOnBackdrop = e.target === el;
	}}
	onclick={(e) => {
		if (downOnBackdrop && e.target === el) el?.close();
		downOnBackdrop = false;
	}}
	class="{align === 'top'
		? 'mx-auto mt-dialog-top mb-auto'
		: 'm-auto'} max-h-viewport w-dialog overflow-y-auto rounded-panel border border-hairline bg-white p-0 shadow-dialog backdrop:bg-ink/25"
	style:--dialog-width="{width}px"
>
	{#if open}
		<div class="relative p-6">
			<h2 class="pr-8 text-title font-semibold tracking-subhead">{title}</h2>
			{@render children()}
			<button
				type="button"
				class="absolute top-4 right-4 flex size-8 items-center justify-center rounded-control text-title text-muted hover:bg-tint hover:text-ink"
				aria-label="Close"
				onclick={() => el?.close()}
			>
				×
			</button>
		</div>
	{/if}
</dialog>
