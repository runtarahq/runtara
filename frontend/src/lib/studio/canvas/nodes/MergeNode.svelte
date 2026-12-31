<script lang="ts">
	import { getContext } from 'svelte';
	import { Handle, Position, type NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';

	let { data, selected }: NodeProps<StudioFlowNode> = $props();
	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const flowNode = $derived(data.flowNode);
	const isDimmed = $derived(flowNode ? (actions?.isNodeDimmed(flowNode.id) ?? false) : false);
	const runReach = $derived(flowNode ? (actions?.getRunReach(flowNode.id) ?? null) : null);
	const isSelected = $derived(
		selected || (flowNode ? actions?.getSelectedNodeId() === flowNode.id : false)
	);
</script>

{#if flowNode}
	<div
		class="nopan relative h-full w-full rounded-full border {isSelected
			? 'border-brand bg-brand'
			: 'border-border-focus bg-white'} {isDimmed ? 'studio-node-dimmed' : ''} {runReach === false
			? 'studio-node-run-faded'
			: ''}"
		data-testid="studio-node-merge"
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
	>
		<Handle id="in" type="target" position={Position.Top} />
		<Handle id="df-in" type="target" position={Position.Left} />
		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
