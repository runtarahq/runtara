<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { app, cutFromSearch, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { session } from '#lib/app/session.svelte.js';
	import SpacePage from '#lib/space/SpacePage.svelte';

	// / — the top space's Overview (05). Someone who just accepted an invitation starts in the
	// space it said they work in, once. Otherwise fall back to their preferred default space.
	const top = $derived(spaceTree().top.id);
	let redirected = false;
	$effect(() => {
		const id = session.startSpaceId ?? app.preferences?.defaultSpaceId ?? null;
		if (redirected || !id || id === top || !spaceTree().get(id)) return;
		redirected = true;
		void goto(spaceHref(id), { replaceState: true });
	});
</script>

<SpacePage
	spaceId={top}
	tab="overview"
	cut={cutFromSearch(page.url.searchParams)}
	grouped={page.url.searchParams.get('view') === 'grouped'}
/>
