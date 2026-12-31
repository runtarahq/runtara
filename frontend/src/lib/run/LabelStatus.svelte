<script lang="ts">
	// The two run statuses records add (spec 16): "Waiting its turn", an amber ring, and
	// "Turned away", a grey pill with a dashed ring — not a failure, so never red. A dot (or ring)
	// plus words, as every status (01).
	let {
		kind,
		pill = false
	}: {
		kind: 'waiting-turn' | 'turned-away';
		/** Turned away always reads as a pill; the waiting ring can sit in one too (run detail). */
		pill?: boolean;
	} = $props();
</script>

{#if kind === 'turned-away'}
	<span
		class="inline-flex items-center gap-1.5 rounded-full border border-dashed border-border-focus px-2 py-0.5 whitespace-nowrap text-muted"
		data-testid="label-status"
		data-kind={kind}
		data-tone="muted"
	>
		<span class="size-1.75 shrink-0 rounded-full border border-border-focus" aria-hidden="true"
		></span>
		<span>Turned away</span>
	</span>
{:else}
	<span
		class="inline-flex items-center gap-1.5 whitespace-nowrap text-waiting-text {pill
			? 'rounded-full border border-hairline px-2.5 py-1'
			: ''}"
		data-testid="label-status"
		data-kind={kind}
		data-tone="waiting"
	>
		<span class="size-2 shrink-0 rounded-full border-2 border-waiting" aria-hidden="true"></span>
		<span>Waiting its turn</span>
	</span>
{/if}
