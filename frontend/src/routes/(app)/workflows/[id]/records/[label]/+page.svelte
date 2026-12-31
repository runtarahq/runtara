<script lang="ts">
	// One record (16, "A record"): a label of a workflow, as its latest run left it.
	import { page } from '$app/state';
	import RecordPage from '#lib/records/RecordPage.svelte';
</script>

{#key `${page.params.id}/${page.params.label}`}
	<RecordPage workflowId={page.params.id ?? ''} label={page.params.label ?? ''} />
{/key}
