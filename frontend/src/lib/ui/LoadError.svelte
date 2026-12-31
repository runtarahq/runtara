<script lang="ts">
	import Button from './Button.svelte';

	// An area that could not load says so plainly and offers to try again. No spinners.
	let { onretry, what = 'This' }: { onretry: () => void; what?: string } = $props();
</script>

<div
	class="mt-8 flex items-center gap-4 rounded-container border border-hairline bg-tint px-4 py-3 text-support"
	role="alert"
	data-testid="load-error"
>
	<p class="flex-1 text-secondary">{what} could not be loaded right now.</p>
	<Button onclick={onretry}>Try again</Button>
</div>
