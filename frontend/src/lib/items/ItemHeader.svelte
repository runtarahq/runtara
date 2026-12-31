<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { StatusLabel } from '#lib/api/types.js';
	import Status from '#lib/ui/Status.svelte';

	// The head of a workflow or connection page (08): name, status and the facts
	// that matter at a glance; actions on the right, like a space's header.
	let {
		name,
		status,
		facts,
		actions
	}: {
		name: string;
		status: StatusLabel;
		/** A fact may link to where it is shown in full (a workflow's start → its Starts). */
		facts: (string | { text: string; href: string })[];
		actions?: Snippet;
	} = $props();
</script>

<div class="flex flex-wrap items-start justify-between gap-6">
	<div class="min-w-0">
		<h1 class="workspace-heading" data-testid="item-name">{name}</h1>
		<p
			class="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-secondary"
			data-testid="item-line"
		>
			<Status tone={status.tone} text={status.text} />
			{#each facts as f, i (i)}
				<span class="text-muted" aria-hidden="true">·</span>
				{#if typeof f === 'string'}
					<span>{f}</span>
				{:else}
					<a class="hover:underline" href={f.href} data-testid="item-fact-link">{f.text}</a>
				{/if}
			{/each}
		</p>
	</div>
	{#if actions}<div class="flex flex-wrap items-center gap-3">{@render actions()}</div>{/if}
</div>
