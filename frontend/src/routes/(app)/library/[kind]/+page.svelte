<script lang="ts">
	import { page } from '$app/state';
	import { cutFromSearch, spaceTree } from '#lib/app/app.svelte.js';
	import SpacePage from '#lib/space/SpacePage.svelte';
</script>

<SpacePage
	spaceId={spaceTree().top.id}
	tab="library"
	kind={page.params.kind}
	cut={cutFromSearch(page.url.searchParams)}
/>
