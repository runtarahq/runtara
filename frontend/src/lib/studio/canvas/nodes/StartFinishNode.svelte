<script lang="ts">
	import { getContext } from 'svelte';
	import { Handle, Position, type NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';
	import { getRunStatusBorderClass } from '../run-badge';
	import RunBadge from '../RunBadge.svelte';
	import StudioNodeIcon from '../StudioNodeIcon.svelte';
	import NoteGlyph from './NoteGlyph.svelte';
	import { cardName, finishReturnsWords, startsWithWords } from '../card-words';

	let { data, selected }: NodeProps<StudioFlowNode> = $props();
	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const flowNode = $derived(data.flowNode);
	const isStart = $derived(flowNode?.kind === 'Start');
	const isDimmed = $derived(flowNode ? (actions?.isNodeDimmed(flowNode.id) ?? false) : false);
	const isHighlighted = $derived(
		flowNode ? (actions?.isNodeHighlighted(flowNode.id) ?? false) : false
	);
	const isSelected = $derived(
		selected || (flowNode ? actions?.getSelectedNodeId() === flowNode.id : false)
	);
	const runStep = $derived(
		actions?.getRunStep(flowNode?.runtimeStepId, flowNode?.altRuntimeStepIds)
	);
	/** In a run: false when the run did not reach this node (faded); null outside a run. */
	const runReach = $derived(flowNode ? (actions?.getRunReach(flowNode.id) ?? null) : null);
	// "Starts · with sku, qty" and "Done · returns sku, status" (spec 15, "Ends").
	const titleText = $derived(flowNode ? cardName(flowNode) : '');
	const subtitleText = $derived.by(() => {
		if (!flowNode) return '';
		if (flowNode.kind === 'Finish') return finishReturnsWords(flowNode, data.workflowOutputs);
		return startsWithWords(data.startInputs);
	});

	const borderClass = $derived.by(() => {
		if (isSelected) return 'border-brand ring-2 ring-brand/15';
		const runBorder = getRunStatusBorderClass(runStep?.status);
		if (runBorder) return runBorder;
		if (isHighlighted) return 'border-secondary/60';
		return 'border-border-strong';
	});
</script>

{#if flowNode}
	<div
		class="nopan relative flex h-full w-full items-center justify-between gap-2 rounded-full border px-3.5 text-left {isStart
			? 'bg-tint'
			: 'bg-white'} {borderClass} {isDimmed ? 'studio-node-dimmed' : ''} {runReach === false
			? 'studio-node-run-faded'
			: ''}"
		data-testid={isStart ? 'studio-node-start' : 'studio-node-finish'}
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
		data-runtime-step-id={flowNode.runtimeStepId ?? undefined}
		data-run-status={runStep?.status ?? undefined}
		data-run-reach={runReach === null ? undefined : runReach ? 'reached' : 'not-reached'}
	>
		<Handle id="in" type="target" position={Position.Top} />
		{#if data.noteHidden}<NoteGlyph note={flowNode.note} />{/if}
		<Handle id="df-in" type="target" position={Position.Left} />

		<div class="flex min-w-0 flex-1 items-center gap-2">
			<StudioNodeIcon kind={flowNode.kind} class="size-3.5" />
			<div class="flex min-w-0 flex-1 items-baseline gap-1.5 truncate">
				<span class="shrink-0 text-compact font-medium text-ink" data-testid="studio-node-name">
					{titleText}
				</span>
				{#if subtitleText}
					<span class="truncate text-micro text-muted" data-testid="studio-node-settings">
						{isStart ? '' : '· '}{subtitleText}
					</span>
				{/if}
			</div>
		</div>

		{#if runStep}
			<RunBadge step={runStep} />
		{/if}

		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
