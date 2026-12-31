<script lang="ts">
	// A workflow's page first (08, audit P0): how it is doing and its runs; Edit opens the editor.
	import { page } from '$app/state';
	import WorkflowPage from '#lib/items/WorkflowPage.svelte';
</script>

{#key page.params.id}
	<WorkflowPage id={page.params.id ?? ''} />
{/key}
