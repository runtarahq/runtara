<script lang="ts">
	import { page } from '$app/state';
	import QuestionDetailView from '#lib/waiting/QuestionDetailView.svelte';

	const questionKey = $derived(page.params.key ?? '');
</script>

{#key questionKey}
	<QuestionDetailView {questionKey} />
{/key}
