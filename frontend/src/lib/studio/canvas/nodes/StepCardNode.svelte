<script lang="ts">
	import { getContext } from 'svelte';
	import { Handle, Position, type NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';
	import { getRunStatusBorderClass } from '../run-badge';
	import RunBadge from '../RunBadge.svelte';
	import StudioNodeIcon from '../StudioNodeIcon.svelte';
	import NoteGlyph from './NoteGlyph.svelte';
	import { diagnosticHeadline } from '../../diagnostic-words';
	import { kindWords } from '../../words';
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

	const hasBreakpoint = $derived.by(() => {
		if (!flowNode) return false;
		const d = flowNode.detail;
		return 'breakpoint' in d ? Boolean(d.breakpoint) : false;
	});

	const isErrorStep = $derived(flowNode?.kind === 'Error');
	const nodeDiagnostics = $derived(
		flowNode ? (actions?.getNodeDiagnostics?.(flowNode.id) ?? []) : []
	);
	const nodeErrorCount = $derived(nodeDiagnostics.filter((d) => d.severity === 'error').length);
	const nodeWarnCount = $derived(nodeDiagnostics.filter((d) => d.severity === 'warning').length);
	const nodeDiagTooltip = $derived(nodeDiagnostics.map((d) => diagnosticHeadline(d)).join('\n'));
	const nodeHorizon = $derived(
		flowNode
			? (actions?.getNodeHorizon?.(flowNode.runtimeStepId ?? flowNode.id) ??
					actions?.getNodeHorizon?.(flowNode.id) ??
					null)
			: null
	);

	const nameText = $derived(flowNode ? cardName(flowNode) : '');
	const kindText = $derived(flowNode ? kindWords(flowNode.kind) : '');
	const settingsText = $derived(flowNode ? cardSettings(flowNode) : '');
	// In a run, a reached card says what it returned (or its error) instead of its settings.
	const runText = $derived(runStep && runReach !== null ? returnedLine(runStep) : '');

	const borderClass = $derived.by(() => {
		if (isSelected) return 'border-brand ring-2 ring-brand/15';
		const runBorder = getRunStatusBorderClass(runStep?.status);
		if (runBorder) return runBorder;
		if (nodeErrorCount > 0) return 'border-failed';
		if (isHighlighted) return 'border-secondary/60';
		if (isErrorStep) return 'border-failed/60';
		return 'border-line';
	});
</script>

{#if flowNode}
	<div
		class="nopan relative flex h-full w-full flex-col justify-between rounded-container border bg-white px-3.5 py-2.5 text-left shadow-xs {borderClass} {isDimmed
			? 'studio-node-dimmed'
			: ''} {runReach === false ? 'studio-node-run-faded' : ''}"
		data-testid="studio-node-step"
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
		data-runtime-step-id={flowNode.runtimeStepId ?? undefined}
		data-run-status={runStep?.status ?? undefined}
		data-run-reach={runReach === null ? undefined : runReach ? 'reached' : 'not-reached'}
		title={kindText}
	>
		<Handle id="in" type="target" position={Position.Top} />
		{#if data.noteHidden}<NoteGlyph note={flowNode.note} />{/if}
		<Handle id="df-in" type="target" position={Position.Left} />

		<div class="flex items-start justify-between gap-2">
			<div class="flex min-w-0 flex-1 items-center gap-2">
				<StudioNodeIcon kind={flowNode.kind} class="size-3.5" />
				<span class="truncate text-compact font-medium text-ink" data-testid="studio-node-name">
					{nameText}
				</span>
			</div>

			<div class="flex shrink-0 items-center gap-1">
				{#if nodeErrorCount > 0 && !runStep}
					<span
						data-testid="studio-node-error-badge"
						title={nodeDiagTooltip}
						aria-label="{nodeErrorCount} {nodeErrorCount === 1 ? 'error' : 'errors'}"
						class="inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-failed px-1 text-2xs font-semibold text-white"
					>
						{nodeErrorCount}
					</span>
				{:else if nodeWarnCount > 0 && !runStep}
					<span
						data-testid="studio-node-warning-badge"
						title={nodeDiagTooltip}
						aria-label="{nodeWarnCount} {nodeWarnCount === 1 ? 'warning' : 'warnings'}"
						class="inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-waiting-surface px-1 text-2xs font-semibold text-waiting-strong"
					>
						{nodeWarnCount}
					</span>
				{/if}
				{#if nodeHorizon && nodeHorizon.liveSlots !== undefined && !runStep}
					<span
						data-testid="studio-node-snapshot-weight"
						title="Live values captured if paused here"
						class="rounded-full border px-1.5 py-0 text-2xs font-medium {nodeHorizon.highLiveSlots ||
						nodeHorizon.hasNestedBuffer
							? 'border-waiting-border bg-waiting-surface text-waiting-strong'
							: 'border-hairline bg-tint text-secondary'}"
					>
						{nodeHorizon.liveSlots}s
					</span>
				{/if}
				{#if hasBreakpoint}
					<span
						title="Breakpoint"
						class="inline-block size-2 rounded-full bg-failed"
						aria-label="Breakpoint"
					></span>
				{/if}
				{#if runStep}
					<RunBadge step={runStep} />
				{/if}
			</div>
		</div>

		{#if runText}
			<p
				class="truncate text-support {runStep?.status === 'failed'
					? 'text-failed-text'
					: 'text-secondary'}"
				data-testid="studio-node-run-line"
				title={runText}
			>
				{runText}
			</p>
		{:else}
			<p class="truncate text-micro text-muted" data-testid="studio-node-settings">
				{settingsText}
			</p>
		{/if}

		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
