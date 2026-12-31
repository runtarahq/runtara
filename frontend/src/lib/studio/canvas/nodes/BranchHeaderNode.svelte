<script lang="ts">
	import { getContext } from 'svelte';
	import { Handle, Position, type NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';
	import { getRunStatusBorderClass } from '../run-badge';
	import RunBadge from '../RunBadge.svelte';
	import StudioNodeIcon from '../StudioNodeIcon.svelte';
	import NoteGlyph from './NoteGlyph.svelte';
	import { cardName, cardSettings } from '../card-words';
	import { returnedLine } from '../../run-words';

	let { data, selected }: NodeProps<StudioFlowNode> = $props();
	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const flowNode = $derived(data.flowNode);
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

	const nameText = $derived(flowNode ? cardName(flowNode) : '');
	const settingsText = $derived(flowNode ? cardSettings(flowNode) : '');
	const runText = $derived(
		runStep && runReach !== null && runStep.status === 'failed' ? returnedLine(runStep) : ''
	);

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
		class="nopan relative flex h-full w-full flex-col justify-between rounded-container border bg-white px-3 py-2 text-left shadow-xs {borderClass} {isDimmed
			? 'studio-node-dimmed'
			: ''} {runReach === false ? 'studio-node-run-faded' : ''}"
		data-testid="studio-node-branch-header"
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
		data-runtime-step-id={flowNode.runtimeStepId ?? undefined}
		data-run-status={runStep?.status ?? undefined}
		data-run-reach={runReach === null ? undefined : runReach ? 'reached' : 'not-reached'}
	>
		<Handle id="in" type="target" position={Position.Top} />
		{#if data.noteHidden}<NoteGlyph note={flowNode.note} />{/if}
		<Handle id="df-in" type="target" position={Position.Left} />

		<div class="flex items-center justify-between gap-2">
			<div class="flex min-w-0 items-center gap-1.5">
				<StudioNodeIcon kind={flowNode.kind} class="size-3.5" />
				<span class="truncate text-compact font-medium text-ink" data-testid="studio-node-name">
					{nameText}
				</span>
			</div>
			{#if runStep}
				<RunBadge step={runStep} />
			{/if}
		</div>

		{#if runText}
			<p class="truncate text-support text-failed-text" data-testid="studio-node-run-line">
				{runText}
			</p>
		{:else if settingsText}
			<p class="truncate text-micro text-muted" data-testid="studio-node-settings">
				{settingsText}
			</p>
		{/if}

		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
