<script lang="ts">
	// A plain page for screens that are not designed yet (12) or out of scope, with the
	// ways on that already exist.
	let {
		title,
		note,
		links = []
	}: { title: string; note: string; links?: { label: string; href: string }[] } = $props();
</script>

<div class="mx-auto max-w-160 px-4 py-16 sm:px-6" data-testid="placeholder">
	<h1 class="page-heading">{title}</h1>
	<p class="mt-2.5 text-secondary">{note}</p>
	{#if links.length}
		<div class="mt-4 flex flex-wrap gap-x-5 gap-y-2 text-support">
			{#each links as l (l.href)}<a class="link" href={l.href}>{l.label}</a>{/each}
		</div>
	{/if}
</div>
