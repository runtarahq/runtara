<script lang="ts">
	import { page } from '$app/state';
	import { hasTree } from '#lib/app/app.svelte.js';
	import CommandMenu from '#lib/shell/CommandMenu.svelte';
	import CreateSpaceDialog from '#lib/shell/CreateSpaceDialog.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import TopBar from '#lib/shell/TopBar.svelte';
	import Placeholder from '#lib/ui/Placeholder.svelte';

	// An address that leads nowhere still shows the app around it, with a way back.
	const missing = $derived(page.status === 404);
	$effect(() => {
		setPage({ plain: [{ label: missing ? 'Not found' : 'Something went wrong' }] });
	});
</script>

<svelte:head><title>{missing ? 'Not found' : 'Something went wrong'} · Runtara</title></svelte:head>

<div class="min-h-screen">
	{#if hasTree()}
		<TopBar />
	{/if}
	<main>
		<Placeholder
			title={missing ? 'There is nothing at this address.' : 'Something went wrong.'}
			note={missing
				? 'The link may be old or mistyped. Search with Jump to anything, or start from the overview.'
				: (page.error?.message ?? 'Reload the page, or start from the overview.')}
			links={[
				{ label: 'Go to the overview', href: '/' },
				{ label: 'Activity', href: '/activity' },
				{ label: 'Library', href: '/library/workflows' }
			]}
		/>
	</main>
	{#if hasTree()}
		<CommandMenu />
		<CreateSpaceDialog />
	{/if}
</div>
