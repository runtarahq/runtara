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

	const borderClass = $derived.by(() => {
		if (isSelected) return 'border-brand ring-2 ring-brand/15';
		const runBorder = getRunStatusBorderClass(runStep?.status);
		if (runBorder) return runBorder;
		if (isHighlighted) return 'border-secondary/60';
		return 'border-line';
	});
</script>

{#if flowNode}
	<div
		class="nopan relative flex h-full w-full items-center justify-between gap-2 rounded-full border bg-tint px-3 text-left {borderClass} {isDimmed
			? 'studio-node-dimmed'
			: ''} {runReach === false ? 'studio-node-run-faded' : ''}"
		data-testid="studio-node-binding"
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
		data-runtime-step-id={flowNode.runtimeStepId ?? undefined}
		data-run-status={runStep?.status ?? undefined}
		data-run-reach={runReach === null ? undefined : runReach ? 'reached' : 'not-reached'}
	>
		<Handle id="in" type="target" position={Position.Top} />
		{#if data.noteHidden}<NoteGlyph note={flowNode.note} />{/if}
		<Handle id="df-in" type="target" position={Position.Left} />

		<div class="flex min-w-0 flex-1 items-center gap-1.5">
			<StudioNodeIcon kind="Binding" class="size-3" />
			<span class="shrink-0 text-meta font-medium text-ink" data-testid="studio-node-name">
				{nameText}
			</span>
			{#if settingsText}
				<span class="truncate text-2xs text-muted" data-testid="studio-node-settings">
					· {settingsText}
				</span>
			{/if}
		</div>

		{#if runStep}
			<RunBadge step={runStep} />
		{/if}

		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
