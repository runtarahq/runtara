<script lang="ts">
	// A workflow's records (16): its labelled runs, one row per label, on the workflow page.
	import { page } from '$app/state';
	import WorkflowPage from '#lib/items/WorkflowPage.svelte';
</script>

{#key page.params.id}
	<WorkflowPage id={page.params.id ?? ''} tab="records" />
{/key}
