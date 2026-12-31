<script lang="ts">
	// A value passed from one step to a later one, drawn only for the focused step (selected or
	// hovered): one neutral dashed line, labelled with the field. It leaves and enters on the
	// left of the cards and bows out to the left, because notes sit on the right (spec 15,
	// "Notes ... beside the step"): an arc never crosses a note card.
	import { getContext } from 'svelte';
	import { EdgeLabel, type EdgeProps } from '@xyflow/svelte';
	import type { StudioFlowEdge } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';
	import { clearOfPills, dataFlowArc, dataFlowFieldWords } from './dataflow-path';

	let { id, sourceX, sourceY, targetX, targetY, data }: EdgeProps<StudioFlowEdge> = $props();

	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const dfData = $derived(data?.kind === 'dataflow' ? data : undefined);
	const dataFlow = $derived(dfData?.dataFlow);
	const direction = $derived(dfData?.direction ?? 'upstream');
	const laneIndex = $derived(dfData?.laneIndex ?? 0);

	const arc = $derived(dataFlowArc(sourceX, sourceY, targetX, targetY, laneIndex));
	const field = $derived(dataFlow ? dataFlowFieldWords(dataFlow) : '');

	// The label sits at the arc's middle, which can fall on a branch pill ("Yes"): once drawn,
	// step it down below any pill it covers (SYN-975). Measured on screen, moved in canvas units.
	let labelEl = $state<HTMLButtonElement | null>(null);
	let nudge = $state(0);
	$effect(() => {
		void arc.labelX;
		void arc.labelY;
		void field;
		const el = labelEl;
		if (!el) return;
		const frame = requestAnimationFrame(() => {
			const root = el.closest('.svelte-flow');
			if (!root) return;
			const r = el.getBoundingClientRect();
			const scale = el.offsetHeight ? r.height / el.offsetHeight : 1;
			const shown = nudge * scale;
			const box = { left: r.left, right: r.right, top: r.top - shown, bottom: r.bottom - shown };
			const pills = [...root.querySelectorAll('[data-testid="studio-edge-pill"]')].map((p) =>
				p.getBoundingClientRect()
			);
			nudge = clearOfPills(box, pills) / (scale || 1);
		});
		return () => cancelAnimationFrame(frame);
	});
</script>

{#if dataFlow}
	<g
		data-testid="studio-edge-dataflow"
		data-direction={direction}
		data-transitive={dataFlow.transitive ? 'true' : 'false'}
		data-from-node={dataFlow.fromNodeId}
		data-to-node={dataFlow.toNodeId}
		data-binding={dataFlow.binding}
		class="studio-dataflow-edge"
	>
		<path
			{id}
			d={arc.path}
			class="svelte-flow__edge-path"
			data-dataflow-path
			pointer-events="none"
		/>
	</g>

	<EdgeLabel x={arc.labelX} y={arc.labelY} transparent>
		<button
			bind:this={labelEl}
			type="button"
			style:--dataflow-nudge="{nudge}px"
			data-testid="studio-edge-dataflow-label"
			title={direction === 'upstream' ? 'Go to the step it comes from' : 'Go to the step using it'}
			class="nopan nodrag pointer-events-auto max-w-40 translate-dataflow-nudge truncate rounded-full border border-line bg-white px-2 py-0.5 text-2xs font-medium text-ink shadow-xs hover:border-border-focus"
			onclick={(e) => {
				e.stopPropagation();
				const jumpId = direction === 'upstream' ? dataFlow.fromNodeId : dataFlow.toNodeId;
				actions?.onSelectNode(jumpId);
			}}
		>
			{field}
		</button>
	</EdgeLabel>
{/if}
