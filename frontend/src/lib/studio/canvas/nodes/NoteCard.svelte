<script lang="ts">
	// A node's note (the comment above its construct), beside the node and tethered to its side.
	// Not a flow node: no handles, no edges. Clicking it selects the node it annotates.
	// The tether (-left-6 w-6) spans layout's NOTE_GAP (24px).
	import { getContext } from 'svelte';
	import type { NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';

	let { data }: NodeProps<StudioFlowNode> = $props();
	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const isSelected = $derived(
		data.noteForId ? actions?.getSelectedNodeId() === data.noteForId : false
	);
	const isDimmed = $derived(
		data.noteForId ? (actions?.isNodeDimmed(data.noteForId) ?? false) : false
	);
</script>

<div
	class="relative h-full w-full {isDimmed ? 'studio-node-dimmed' : ''}"
	data-testid="studio-note-card"
	data-note-for={data.noteForId}
	title={data.noteText}
>
	<span aria-hidden="true" class="absolute top-3 -left-6 w-6 border-t border-dashed border-line"
	></span>
	<div
		class="h-full overflow-hidden rounded-control border bg-waiting-surface/60 px-2.5 py-2 text-2xs leading-4 whitespace-pre-wrap text-secondary {isSelected
			? 'border-brand'
			: 'border-waiting-border'}"
	>
		{data.noteText}
	</div>
</div>
