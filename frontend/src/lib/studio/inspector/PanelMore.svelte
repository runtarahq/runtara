<script lang="ts">
	// "More" (spec 15): limits and internals in plain words, pausing when debugging, trying the
	// step. Closed by default with the breakpoint state as its summary.
	import type { Snippet } from 'svelte';
	import PanelSection from './PanelSection.svelte';
	import PanelSwitch from './PanelSwitch.svelte';

	let {
		breakpoint = null,
		readonly = false,
		onBreakpoint,
		children,
		more
	}: {
		/** null: this step cannot pause. */
		breakpoint?: boolean | null;
		readonly?: boolean;
		onBreakpoint?: (next: boolean) => void;
		children?: Snippet;
		more?: Snippet;
	} = $props();

	let open = $state(false);
	const summary = $derived(
		breakpoint === null ? '' : `pause when debugging: ${breakpoint ? 'on' : 'off'}`
	);
</script>

<PanelSection title="More" collapsible bind:open {summary} testid="inspector-more">
	{#if breakpoint !== null}
		<PanelSwitch
			checked={breakpoint}
			label="Pause here when debugging"
			disabled={readonly}
			onchange={(v: boolean) => onBreakpoint?.(v)}
		/>
	{/if}
	{@render children?.()}
	{@render more?.()}
</PanelSection>
