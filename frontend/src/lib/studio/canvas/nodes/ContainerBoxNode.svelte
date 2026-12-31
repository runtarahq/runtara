<script lang="ts">
	import { getContext } from 'svelte';
	import { Handle, Position, type NodeProps } from '@xyflow/svelte';
	import type { StudioFlowNode } from '../../layout';
	import { centreOf, STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';
	import { getRunStatusBorderClass } from '../run-badge';
	import RunBadge from '../RunBadge.svelte';
	import StudioNodeIcon from '../StudioNodeIcon.svelte';
	import NoteGlyph from './NoteGlyph.svelte';
	import { cardName, cardSettings, slotReturnWords } from '../card-words';

	let { data, selected }: NodeProps<StudioFlowNode> = $props();
	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);

	const flowNode = $derived(data.flowNode);
	const readonly = $derived(actions?.getReadonly() ?? false);
	const isCollapsed = $derived(Boolean(flowNode?.collapsed));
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
	const slotHandles = $derived(data.slotHandles ?? []);
	const stepCount = $derived(data.collapsedStepCount ?? 0);
	const isParallel = $derived(flowNode?.kind === 'Parallel');
	const isWaitContainer = $derived(flowNode?.kind === 'WaitForSignal');

	const headerTitle = $derived(flowNode ? cardName(flowNode) : '');
	const headerSubtitle = $derived(flowNode ? cardSettings(flowNode) : '');
	const containerHorizon = $derived(
		flowNode
			? (actions?.getNodeHorizon?.(flowNode.runtimeStepId ?? flowNode.id) ??
					actions?.getNodeHorizon?.(flowNode.id) ??
					null)
			: null
	);

	// Selected: the same solid brand outline as a card. Otherwise a repeat box is dashed (spec 15).
	const borderClass = $derived.by(() => {
		if (isSelected) return 'border-solid border-brand ring-2 ring-brand/15';
		const runBorder = getRunStatusBorderClass(runStep?.status);
		if (runBorder) return `border-solid ${runBorder}`;
		if (isHighlighted) return 'border-dashed border-secondary/60';
		return 'border-dashed border-border-strong';
	});
</script>

{#if flowNode}
	<div
		class="relative h-full w-full rounded-container border bg-white/60 {borderClass} {isDimmed
			? 'studio-node-dimmed'
			: ''} {runReach === false ? 'studio-node-run-faded' : ''}"
		data-testid="studio-node-container"
		data-node-id={flowNode.id}
		data-node-kind={flowNode.kind}
		data-runtime-step-id={flowNode.runtimeStepId ?? undefined}
		data-run-status={runStep?.status ?? undefined}
		data-run-reach={runReach === null ? undefined : runReach ? 'reached' : 'not-reached'}
	>
		<Handle id="in" type="target" position={Position.Top} />
		{#if data.noteHidden}<NoteGlyph note={flowNode.note} />{/if}
		<Handle id="df-in" type="target" position={Position.Left} />

		{#if isCollapsed}
			<div
				class="studio-container-header nopan flex h-full w-full items-center justify-between gap-2 rounded-container bg-white px-3.5 py-2"
			>
				<button
					type="button"
					class="min-w-0 flex-1 text-left"
					onclick={(e) => {
						e.stopPropagation();
						actions?.onSelectNode(flowNode.id);
					}}
				>
					<div class="flex items-center gap-2">
						<StudioNodeIcon kind={flowNode.kind} class="size-3.5" />
						<span class="truncate text-compact font-medium text-ink">{headerTitle}</span>
						<span
							class="shrink-0 rounded-full border border-hairline bg-row-2 px-1.5 py-0.5 text-2xs font-medium text-secondary"
						>
							{stepCount}
							{stepCount === 1 ? 'step' : 'steps'}
						</span>
					</div>
					{#if headerSubtitle}
						<p class="mt-0.5 truncate text-2xs text-muted">{headerSubtitle}</p>
					{/if}
				</button>

				<div class="flex shrink-0 items-center gap-1.5">
					{#if containerHorizon && !runStep}
						{#if containerHorizon.waveOverlaps !== undefined}
							<span
								data-testid="studio-container-wave-badge"
								class="rounded-full border px-1.5 py-0 text-2xs font-medium {containerHorizon.waveOverlaps
									? 'border-ok-border bg-ok-surface text-ok'
									: 'border-waiting-border bg-waiting-surface text-waiting-strong'}"
							>
								{containerHorizon.waveOverlaps ? 'Overlaps' : 'Sequential'}
							</span>
						{:else if containerHorizon.hasNestedBuffer}
							<span
								data-testid="studio-container-nested-buffer-badge"
								class="rounded-full border border-waiting-border bg-waiting-surface px-1.5 py-0 text-2xs font-medium text-waiting-strong"
							>
								Nested list
							</span>
						{:else if containerHorizon.eachBufferElided}
							<span
								data-testid="studio-container-elided-badge"
								class="rounded-full border border-hairline bg-tint px-1.5 py-0 text-2xs text-secondary"
							>
								O(1) snapshot
							</span>
						{/if}
					{/if}
					{#if runStep}
						<RunBadge step={runStep} />
					{/if}
					<button
						type="button"
						aria-label="Expand container"
						class="nodrag shrink-0 rounded-control border border-hairline bg-tint px-2 py-1 text-2xs font-medium text-secondary hover:border-brand hover:text-ink"
						onclick={(e) => {
							e.stopPropagation();
							actions?.onToggleCollapse(flowNode.id);
						}}
					>
						Expand
					</button>
				</div>
			</div>
		{:else if isWaitContainer}
			<!-- Left Wait Card -->
			<button
				type="button"
				data-studio-box="wait-card"
				class="studio-container-header nopan absolute flex flex-col justify-between rounded-container border border-line bg-white px-3 py-2.5 text-left shadow-xs hover:border-brand"
				onclick={(e) => {
					e.stopPropagation();
					actions?.onSelectNode(flowNode.id);
				}}
			>
				<div class="flex items-center justify-between gap-2">
					<div class="flex min-w-0 items-center gap-1.5">
						<StudioNodeIcon kind="WaitForSignal" class="size-3.5" />
						<span class="truncate text-compact font-medium text-ink">{headerTitle}</span>
					</div>
					{#if runStep}
						<RunBadge step={runStep} />
					{/if}
				</div>
				<p class="truncate text-micro text-muted">{headerSubtitle}</p>
			</button>

			<!-- Right :on-wait side frame -->
			{#each slotHandles as slot (slot.slot)}
				<div
					class="studio-slot-lane absolute rounded-container border border-dashed border-border-strong bg-tint/70"
					style:--slot-x="{slot.frameX ?? 0}px"
					style:--slot-y="{slot.frameY ?? 0}px"
					style:--slot-w="{slot.frameWidth ?? slot.width}px"
					style:--slot-h="{slot.frameHeight ?? slot.height}px"
				>
					<div
						data-studio-box="slot-header"
						class="flex items-center justify-between border-b border-dashed border-hairline px-2.5 text-2xs font-medium text-secondary"
					>
						<span class="truncate">{slot.label}</span>
					</div>
					{#if slot.isEmpty && !slot.hasSelfEdge && (slot.slotReturn || !readonly)}
						<div
							data-studio-box="empty-slot"
							class="flex flex-col items-center justify-center gap-1.5 px-2"
						>
							{#if slot.slotReturn}
								<button
									type="button"
									data-testid="studio-slot-return"
									data-slot={slot.slot}
									class="studio-slot-interactive nopan nodrag max-w-full truncate rounded-full border border-hairline bg-white/95 px-2.5 py-0.5 text-2xs font-medium text-secondary hover:border-brand hover:text-ink"
									onclick={(e) => {
										e.stopPropagation();
										actions?.onSelectNode(flowNode.id);
									}}
								>
									{slotReturnWords(slot.slotReturn.exprSource)}
								</button>
							{/if}
							{#if !readonly}
								<button
									type="button"
									class="studio-slot-interactive nopan nodrag rounded-full border border-dashed border-border-strong bg-white px-2.5 py-1 text-micro font-medium text-secondary hover:border-brand hover:text-ink"
									onclick={(e) => {
										e.stopPropagation();
										actions?.onInsertAt(
											{
												kind: 'intoSlot',
												containerNodeId: flowNode.id,
												slot: slot.slot
											},
											centreOf(e.currentTarget)
										);
									}}
								>
									+ Add step
								</button>
							{/if}
						</div>
					{/if}
				</div>
			{/each}
		{:else}
			<!-- Standard Expanded Container Header (Parallel, Split, While, Try) -->
			<div
				data-studio-box="header"
				class="studio-container-header nopan flex w-full items-center justify-between gap-2 rounded-t-container border-b border-dashed border-hairline bg-white/95 px-3.5"
			>
				<button
					type="button"
					class="min-w-0 flex-1 text-left"
					onclick={(e) => {
						e.stopPropagation();
						actions?.onSelectNode(flowNode.id);
					}}
				>
					<div class="flex items-center gap-2">
						<StudioNodeIcon kind={flowNode.kind} class="size-3.5" />
						<span class="truncate text-compact font-medium text-ink">{headerTitle}</span>
						{#if headerSubtitle}
							<span class="truncate text-2xs text-muted">{headerSubtitle}</span>
						{/if}
					</div>
				</button>

				<div class="flex shrink-0 items-center gap-1.5">
					{#if containerHorizon && !runStep}
						{#if containerHorizon.waveOverlaps !== undefined}
							<span
								data-testid="studio-container-wave-badge"
								class="rounded-full border px-1.5 py-0 text-2xs font-medium {containerHorizon.waveOverlaps
									? 'border-ok-border bg-ok-surface text-ok'
									: 'border-waiting-border bg-waiting-surface text-waiting-strong'}"
							>
								{containerHorizon.waveOverlaps ? 'Overlaps' : 'Sequential'}
							</span>
						{:else if containerHorizon.hasNestedBuffer}
							<span
								data-testid="studio-container-nested-buffer-badge"
								class="rounded-full border border-waiting-border bg-waiting-surface px-1.5 py-0 text-2xs font-medium text-waiting-strong"
							>
								Nested list
							</span>
						{:else if containerHorizon.eachBufferElided}
							<span
								data-testid="studio-container-elided-badge"
								class="rounded-full border border-hairline bg-tint px-1.5 py-0 text-2xs text-secondary"
							>
								O(1) snapshot
							</span>
						{/if}
					{/if}
					{#if runStep}
						<RunBadge step={runStep} />
					{/if}
					<button
						type="button"
						aria-label="Collapse container"
						class="nodrag rounded-control border border-hairline bg-tint px-2 py-0.5 text-2xs font-medium text-secondary hover:border-brand hover:text-ink"
						onclick={(e) => {
							e.stopPropagation();
							actions?.onToggleCollapse(flowNode.id);
						}}
					>
						Collapse
					</button>
				</div>
			</div>

			<!-- Per-slot lane frames for Parallel / Try / empty Split-While -->
			{#each slotHandles as slot (slot.slot)}
				{#if slot.frameX !== undefined}
					<div
						class="studio-slot-lane absolute rounded-control border border-hairline {slot.kind ===
						'catch'
							? 'bg-waiting-surface/60'
							: 'bg-tint/50'}"
						style:--slot-x="{slot.frameX}px"
						style:--slot-y="{slot.frameY ?? 0}px"
						style:--slot-w="{slot.frameWidth ?? slot.width}px"
						style:--slot-h="{slot.frameHeight ?? slot.height}px"
					>
						<div
							data-studio-box="slot-header"
							class="flex items-center border-b border-hairline px-2.5 text-2xs font-medium {slot.kind ===
							'catch'
								? 'text-waiting-text'
								: 'text-secondary'}"
						>
							<span class="truncate">{slot.label}</span>
						</div>
						{#if slot.isEmpty && !slot.hasSelfEdge && (slot.slotReturn || !readonly)}
							<div
								data-studio-box="empty-slot"
								class="flex flex-col items-center justify-center gap-1.5 px-2"
							>
								{#if slot.slotReturn}
									<button
										type="button"
										data-testid="studio-slot-return"
										data-slot={slot.slot}
										class="studio-slot-interactive nopan nodrag max-w-full truncate rounded-full border border-hairline bg-white/95 px-2.5 py-0.5 text-2xs font-medium text-secondary hover:border-brand hover:text-ink"
										onclick={(e) => {
											e.stopPropagation();
											actions?.onSelectNode(flowNode.id);
										}}
									>
										{slotReturnWords(slot.slotReturn.exprSource)}
									</button>
								{/if}
								{#if !readonly}
									<button
										type="button"
										class="studio-slot-interactive nopan nodrag rounded-full border border-dashed border-border-strong bg-white px-2.5 py-1 text-micro font-medium text-secondary hover:border-brand hover:text-ink"
										onclick={(e) => {
											e.stopPropagation();
											actions?.onInsertAt(
												{
													kind: 'intoSlot',
													containerNodeId: flowNode.id,
													slot: slot.slot
												},
												centreOf(e.currentTarget)
											);
										}}
									>
										+ Add step
									</button>
								{/if}
							</div>
						{/if}
					</div>
				{:else if slot.isEmpty && !slot.hasSelfEdge && (slot.slotReturn || !readonly)}
					<div
						data-studio-box="empty-body"
						class="flex flex-col items-center justify-center gap-1.5 px-2"
					>
						{#if slot.slotReturn}
							<button
								type="button"
								data-testid="studio-slot-return"
								data-slot={slot.slot}
								class="studio-slot-interactive nopan nodrag max-w-full truncate rounded-full border border-hairline bg-white/95 px-2.5 py-0.5 text-2xs font-medium text-secondary hover:border-brand hover:text-ink"
								onclick={(e) => {
									e.stopPropagation();
									actions?.onSelectNode(flowNode.id);
								}}
							>
								{slotReturnWords(slot.slotReturn.exprSource)}
							</button>
						{/if}
						{#if !readonly}
							<button
								type="button"
								class="studio-slot-interactive nopan nodrag rounded-full border border-dashed border-border-strong bg-white px-2.5 py-1 text-micro font-medium text-secondary hover:border-brand hover:text-ink"
								onclick={(e) => {
									e.stopPropagation();
									actions?.onInsertAt(
										{
											kind: 'intoSlot',
											containerNodeId: flowNode.id,
											slot: slot.slot
										},
										centreOf(e.currentTarget)
									);
								}}
							>
								+ Add step
							</button>
						{/if}
					</div>
				{/if}
			{/each}

			{#if isParallel}
				<div
					data-testid="studio-node-merge"
					data-studio-box="join-bar"
					class="absolute right-0 bottom-0 left-0 flex items-center justify-center rounded-b-container border-t border-dashed border-hairline bg-row-2/70 text-2xs font-medium text-muted"
				>
					All finished
				</div>
			{/if}
		{/if}

		<!-- Per-slot internal handles for Parallel/Try/Split/While/WaitForSignal edges & self-edges -->
		{#if !isCollapsed}
			{#each slotHandles as slot (slot.slot)}
				<div
					class="studio-slot-handle-anchor"
					style:--slot-x="{slot.x}px"
					style:--slot-y="{slot.topY}px"
				>
					<Handle id="slot-out:{slot.slot}" type="source" position={Position.Bottom} />
				</div>
				<div
					class="studio-slot-handle-anchor"
					style:--slot-x="{slot.x}px"
					style:--slot-y="{slot.bottomY}px"
				>
					<Handle id="slot-join:{slot.slot}" type="target" position={Position.Top} />
				</div>
			{/each}
		{/if}

		<Handle id="out" type="source" position={Position.Bottom} />
		<Handle id="df-out" type="source" position={Position.Left} />
	</div>
{/if}
