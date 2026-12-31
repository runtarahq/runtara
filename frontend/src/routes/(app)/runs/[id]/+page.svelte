<script lang="ts">
	import { page } from '$app/state';
	import RunDetailView from '#lib/run/RunDetailView.svelte';
</script>

{#key page.params.id}
	<RunDetailView runId={page.params.id ?? ''} />
{/key}
