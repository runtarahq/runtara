<script lang="ts">
	// One section of the panel frame (spec 15): a quiet heading, and — when collapsible — a
	// one-line summary of what it holds while it is closed.
	import type { Snippet } from 'svelte';

	let {
		title,
		summary = '',
		collapsible = false,
		open = $bindable(true),
		testid,
		children
	}: {
		title: string;
		summary?: string;
		collapsible?: boolean;
		open?: boolean;
		testid?: string;
		children: Snippet;
	} = $props();

	const sectionId = `panel-section-${Math.random().toString(36).slice(2, 8)}`;
</script>

<section
	class="border-b border-hairline px-4 py-3"
	aria-labelledby="{sectionId}-title"
	data-testid={testid}
	data-panel-section={title}
>
	{#if collapsible}
		<button
			type="button"
			id="{sectionId}-title"
			aria-expanded={open}
			aria-controls="{sectionId}-body"
			class="flex w-full items-center justify-between gap-3 text-left text-meta text-secondary hover:text-ink"
			onclick={() => (open = !open)}
		>
			<span class="flex items-center gap-1.5">
				<span aria-hidden="true" class="inline-block w-2 text-muted">{open ? '⌄' : '›'}</span>
				<span class="font-medium">{title}</span>
			</span>
			{#if !open && summary}
				<span class="truncate text-muted">{summary}</span>
			{/if}
		</button>
	{:else}
		<h3 id="{sectionId}-title" class="text-meta font-medium text-muted">{title}</h3>
	{/if}
	{#if open || !collapsible}
		<div id="{sectionId}-body" class="mt-2 space-y-2.5">
			{@render children()}
		</div>
	{/if}
</section>
