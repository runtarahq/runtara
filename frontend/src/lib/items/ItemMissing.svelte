<script lang="ts">
	import { setPage } from '#lib/shell/shell.svelte.js';

	// A link to a workflow or connection that does not exist (any more).
	let { noun }: { noun: 'workflow' | 'connection' } = $props();
	$effect(() => setPage({ plain: [{ label: `No such ${noun}` }] }));
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8" data-testid="item-missing">
	<h1 class="workspace-heading">This {noun} is not here.</h1>
	<p class="mt-2 text-secondary">It may have been deleted, or the link is wrong.</p>
	<a class="mt-4 inline-flex min-h-7 items-center text-support link" href="/library/{noun}s">
		All {noun}s in Library
	</a>
</div>
