<script lang="ts">
	// Inside <SvelteFlow>: opens the graph fitted and readable (canvas/viewport.ts), and draws the
	// zoom controls in one corner: − + and the zoom as a percentage, which fits the graph again.
	import { ControlButton, Controls, useSvelteFlow, useViewport } from '@xyflow/svelte';
	import type { Viewport } from '../types';

	let {
		fit,
		autoFit
	}: {
		/** The fitted viewport for the current graph and canvas size, or null before both exist. */
		fit: Viewport | null;
		/** Apply `fit` once, as soon as it exists (false when a saved viewport is honoured). */
		autoFit: boolean;
	} = $props();

	const flow = useSvelteFlow();
	const viewport = useViewport();
	let applied = false;

	$effect(() => {
		if (applied || !autoFit || !fit) return;
		applied = true;
		void flow.setViewport(fit);
	});

	const zoomPercent = $derived(Math.round((viewport.current?.zoom ?? 1) * 100));
</script>

<Controls
	showLock={false}
	showFitView={false}
	orientation="horizontal"
	position="bottom-left"
	role="group"
	aria-label="Zoom"
>
	{#snippet after()}
		<ControlButton
			data-zoom-readout
			title="Fit the workflow"
			aria-label="Fit the workflow, zoom {zoomPercent}%"
			data-testid="studio-zoom-fit"
			onclick={() => {
				if (fit) void flow.setViewport(fit, { duration: 200 });
			}}
		>
			<span class="text-2xs font-medium tabular-nums">{zoomPercent}%</span>
		</ControlButton>
	{/snippet}
</Controls>
