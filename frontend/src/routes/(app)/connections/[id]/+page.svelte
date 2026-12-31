<script lang="ts">
	import { page } from '$app/state';
	import ConnectionPage from '#lib/items/ConnectionPage.svelte';
</script>

{#key page.params.id}
	<ConnectionPage id={page.params.id ?? ''} />
{/key}
