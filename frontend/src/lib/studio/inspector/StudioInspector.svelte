<script lang="ts">
	import { cardName } from '../canvas/card-words';
	// The panel (spec 15, "Selecting and the panel"): one frame for every kind — the step's name
	// and its kind in words, then the kind's sections in a fixed order, then what later steps
	// can use. Edits apply as they are made; there is no Apply.
	import type { RunDetail, RunStep } from '#lib/api/types.js';
	import Button from '#lib/ui/Button.svelte';
	import { diagnosticFieldName, diagnosticHeadline, quickFixFor } from '../diagnostic-words';
	import type { NodeHorizonSummary } from '../horizon/horizon-words';
	import type {
		DiagnosticView,
		FlowGraphView,
		FlowNode,
		MoveDirection,
		ScopeInfo,
		UiEdit
	} from '../types';
	import { durationWords, kindWords } from '../words';
	import { getLexicalSiblingNeighbors, wouldInvertDataFlow } from './inspector-helpers';
	import AgentStepForm from './AgentStepForm.svelte';
	import BindingInspectorForm from './BindingInspectorForm.svelte';
	import ControlStepForm from './ControlStepForm.svelte';
	import DataFlowLineage from './DataFlowLineage.svelte';
	import LaterStepsCanUse from './LaterStepsCanUse.svelte';
	import NoteEditor from './NoteEditor.svelte';
	import RunStepPanel from './RunStepPanel.svelte';
	import { nextTargets, valueWords } from './panel-words';
	import WorkflowConfigForm from './WorkflowConfigForm.svelte';

	let {
		flowGraph = null,
		lispSource = '',
		selectedNode = null,
		diagnostics = [],
		scope = null,
		horizonSummary = null,
		readonly = false,
		runSteps = null,
		runId = null,
		runDetail = null,
		runReach = null,
		onApplyEdit,
		onApplyQuickFix,
		onSelectNode,
		onOpenHelpers,
		onTestStepInRepl,
		onReplayFromStepInRepl,
		onRequestConfirmWarning
	}: {
		flowGraph: FlowGraphView | null;
		lispSource: string;
		selectedNode: FlowNode | null;
		diagnostics?: DiagnosticView[];
		scope?: ScopeInfo | null;
		horizonSummary?: NodeHorizonSummary | null;
		readonly?: boolean;
		runSteps?: Record<string, RunStep> | Map<string, RunStep> | null;
		/** A run is on the canvas (A run): the panel is read-only and shows that run. */
		runId?: string | null;
		runDetail?: RunDetail | null;
		/** Node id → whether the run reached it. */
		runReach?: Record<string, boolean> | null;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		onApplyQuickFix?: (diag: DiagnosticView) => void;
		onSelectNode: (nodeId: string) => void;
		onOpenHelpers?: () => void;
		onTestStepInRepl?: (nodeId: string) => void;
		onReplayFromStepInRepl?: (nodeId: string, runtimeStepId?: string) => void;
		onRequestConfirmWarning?: (title: string, message: string, edit: UiEdit) => void;
	} = $props();

	const nodeDiagnostics = $derived(
		selectedNode ? diagnostics.filter((d) => d.nodeId === selectedNode.id) : []
	);
	/** Diagnostics not already rendered inline under a specific AgentStepForm input field. */
	const stepBannerDiagnostics = $derived.by(() => {
		if (!selectedNode) return [];
		if (selectedNode.detail.kind !== 'agent') return nodeDiagnostics;
		return nodeDiagnostics.filter((d) => !diagnosticFieldName(d));
	});

	const activeRunStep = $derived.by<RunStep | undefined>(() => {
		if (!selectedNode || !runSteps) return undefined;
		const read = (id: string): RunStep | undefined =>
			runSteps instanceof Map ? runSteps.get(id) : runSteps[id];
		if (selectedNode.runtimeStepId) {
			const primary = read(selectedNode.runtimeStepId);
			if (primary) return primary;
		}
		for (const altId of selectedNode.altRuntimeStepIds ?? []) {
			const alt = read(altId);
			if (alt) return alt;
		}
		return undefined;
	});

	const canTestInRepl = $derived(
		Boolean(
			onTestStepInRepl &&
			selectedNode &&
			selectedNode.kind !== 'Start' &&
			selectedNode.kind !== 'Finish' &&
			selectedNode.kind !== 'Merge'
		)
	);

	const canEditStep = $derived(
		!readonly &&
			Boolean(selectedNode) &&
			selectedNode!.detail.kind !== 'start' &&
			selectedNode!.detail.kind !== 'finish' &&
			selectedNode!.detail.kind !== 'merge'
	);
	const stepNeighbors = $derived(
		selectedNode && flowGraph && canEditStep
			? getLexicalSiblingNeighbors(flowGraph, selectedNode.id)
			: { prevId: null, nextId: null }
	);

	function formatNodeNames(ids: string[]): string {
		if (!flowGraph) return ids.join(', ');
		return ids
			.map((id) => {
				const found = flowGraph.nodes.find((n) => n.id === id);
				return found ? cardName(found) : id;
			})
			.join(', ');
	}

	function moveSelected(direction: MoveDirection) {
		if (!selectedNode || !flowGraph || !canEditStep) return;
		const edit: UiEdit = { op: 'moveBinding', nodeId: selectedNode.id, direction };
		const check = wouldInvertDataFlow(flowGraph, selectedNode.id, direction);
		if (check.inverts && onRequestConfirmWarning) {
			const relation =
				direction === 'up'
					? 'puts it before steps it depends on'
					: 'puts it after steps that use its result';
			onRequestConfirmWarning(
				direction === 'up'
					? 'This step depends on an earlier one'
					: 'Later steps depend on this one',
				`Moving “${cardName(selectedNode)}” ${direction} ${relation}: ${formatNodeNames(check.conflicts)}.`,
				edit
			);
			return;
		}
		void onApplyEdit(edit);
	}

	function deleteSelected() {
		if (!selectedNode || !flowGraph || !canEditStep) return;
		const edit: UiEdit = { op: 'deleteNode', nodeId: selectedNode.id };
		const consumers = Array.from(
			new Set(
				(flowGraph.dataFlowEdges ?? [])
					.filter((e) => e.fromNodeId === selectedNode.id)
					.map((e) => e.toNodeId)
			)
		);
		if (consumers.length > 0 && onRequestConfirmWarning) {
			onRequestConfirmWarning(
				'Later steps use this step',
				`Removing “${cardName(selectedNode)}” may break the steps that use its result: ${formatNodeNames(consumers)}.`,
				edit
			);
			return;
		}
		void onApplyEdit(edit);
	}

	const heading = $derived.by(() => {
		if (!selectedNode) return '';
		if (selectedNode.kind === 'Start') return flowGraph?.workflowName || 'Start';
		// The name its card shows (SYN-975): a code-only binding reads as what the step does.
		return cardName(selectedNode);
	});

	const kindLine = $derived.by(() => {
		if (!selectedNode) return '';
		if (selectedNode.kind === 'Start') return 'Start · workflow settings';
		if (selectedNode.kind === 'Finish') return 'Done · what the workflow returns';
		return kindWords(selectedNode.kind);
	});

	const STATUS_WORDS: Record<string, string> = {
		not_run: 'Not started',
		completed: 'Finished',
		succeeded: 'Finished',
		success: 'Finished',
		failed: 'Failed',
		running: 'Running',
		suspended: 'Waiting',
		skipped: 'Skipped',
		cancelled: 'Stopped',
		pending: 'Not started'
	};

	const runLine = $derived.by(() => {
		if (!activeRunStep) return '';
		const status =
			STATUS_WORDS[String(activeRunStep.status).toLowerCase()] ?? String(activeRunStep.status);
		const took =
			activeRunStep.durationMs !== null ? ` · took ${durationWords(activeRunStep.durationMs)}` : '';
		return `In this run: ${status}${took}`;
	});

	const runError = $derived.by(() => {
		const err = activeRunStep?.error;
		if (err === null || err === undefined) return '';
		if (typeof err === 'string') return err;
		if (typeof err === 'object' && 'message' in (err as Record<string, unknown>)) {
			return String((err as Record<string, unknown>).message);
		}
		return valueWords(err, 200);
	});

	const targets = $derived(selectedNode && flowGraph ? nextTargets(selectedNode, flowGraph) : []);
</script>

{#snippet next()}
	{#if targets.length > 0}
		<section class="border-b border-hairline px-4 py-3" aria-labelledby="panel-next-title">
			<h3 id="panel-next-title" class="text-meta font-medium text-muted">Next</h3>
			<ul class="mt-2 space-y-1">
				{#each targets as t (`${t.way}:${t.id}`)}
					<li class="text-support text-ink">
						{#if t.way}<span class="text-secondary">{t.way} →</span>{/if}
						<button
							type="button"
							class="text-left hover:text-link hover:underline"
							onclick={() => onSelectNode(t.id)}
						>
							{t.label}
						</button>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
{/snippet}

{#snippet more()}
	{#if selectedNode}
		{#if canTestInRepl || (activeRunStep && onReplayFromStepInRepl)}
			<div class="flex flex-wrap gap-x-4 gap-y-1">
				{#if canTestInRepl}
					<button
						type="button"
						data-testid="inspector-try-step"
						class="text-support text-link hover:text-link-hover"
						onclick={() => onTestStepInRepl?.(selectedNode.id)}
					>
						Try this step
					</button>
				{/if}
				{#if activeRunStep && onReplayFromStepInRepl}
					<button
						type="button"
						data-testid="inspector-replay-step"
						class="text-support text-link hover:text-link-hover"
						onclick={() => onReplayFromStepInRepl?.(selectedNode.id, selectedNode.runtimeStepId)}
					>
						Try again with this run's values
					</button>
				{/if}
			</div>
		{/if}
		{#if activeRunStep && activeRunStep.inputs !== undefined && activeRunStep.inputs !== null}
			<div data-testid="inspector-run-inputs">
				<div class="text-meta text-secondary">What it received in this run</div>
				<p class="mt-0.5 text-meta break-words text-ink">{valueWords(activeRunStep.inputs, 400)}</p>
			</div>
		{/if}
		{#if horizonSummary}
			<div class="space-y-1 text-micro text-secondary" data-testid="inspector-horizon-summary">
				{#if horizonSummary.liveSlots !== undefined}
					<p>
						Captured at this pause:
						<span
							class="font-medium {horizonSummary.highLiveSlots
								? 'text-waiting-strong'
								: 'text-ink'}"
						>
							{horizonSummary.liveSlots}
							{horizonSummary.liveSlots === 1 ? 'value' : 'values'}
						</span>
					</p>
				{/if}
				{#if horizonSummary.narrowedFields && horizonSummary.narrowedFields.length > 0}
					<p>
						Auto-narrowed to
						<span class="mono text-ink">
							{horizonSummary.narrowedFields.map((f) => `:${f}`).join(', ')}
						</span>
						across {horizonSummary.narrowedEliminatedSites ?? 1} later
						{(horizonSummary.narrowedEliminatedSites ?? 1) === 1 ? 'pause' : 'pauses'}
					</p>
				{/if}
				{#if horizonSummary.eachBufferElided === true}
					<p>Unused list result elided (O(1) snapshot).</p>
				{/if}
				{#if horizonSummary.waveOverlaps !== undefined}
					<p>
						{horizonSummary.waveOverlaps
							? 'Overlaps in parallel waves.'
							: `Runs sequentially${horizonSummary.waveBlockingEffects?.length ? ` (${horizonSummary.waveBlockingEffects.join(', ')})` : ''}.`}
					</p>
				{/if}
			</div>
		{/if}
	{/if}
{/snippet}

<aside
	aria-label="Inspector"
	data-testid="studio-inspector"
	class="flex h-full min-h-0 flex-col border-l border-hairline bg-white"
>
	{#if runId && flowGraph}
		{#key selectedNode?.id ?? ''}
			<RunStepPanel
				{flowGraph}
				node={selectedNode}
				{runId}
				run={runDetail}
				runStep={activeRunStep}
				reached={selectedNode ? (runReach?.[selectedNode.id] ?? true) : true}
				onReplay={selectedNode && activeRunStep && onReplayFromStepInRepl
					? () => onReplayFromStepInRepl?.(selectedNode.id, selectedNode.runtimeStepId)
					: undefined}
			/>
		{/key}
	{:else if selectedNode && flowGraph}
		<header class="border-b border-hairline px-4 py-3" data-testid="inspector-heading">
			<h2 class="truncate text-lead font-semibold text-ink" title={heading}>{heading}</h2>
			<p class="text-support text-secondary">{kindLine}</p>
			{#if runLine}
				<p class="mt-1 text-meta text-muted" data-testid="inspector-run-line">{runLine}</p>
			{/if}
			{#if runError}
				<p class="mt-1 text-meta text-failed-text" role="status">{runError}</p>
			{/if}
			{#if canEditStep}
				<div
					class="mt-2.5 flex flex-wrap items-center gap-1.5"
					data-testid="inspector-step-actions"
				>
					<button
						type="button"
						disabled={!stepNeighbors.prevId}
						onclick={() => moveSelected('up')}
						class="rounded-control border border-hairline bg-white px-2 py-1 text-micro font-medium text-secondary hover:bg-tint hover:text-ink disabled:opacity-40"
					>
						Move up
					</button>
					<button
						type="button"
						disabled={!stepNeighbors.nextId}
						onclick={() => moveSelected('down')}
						class="rounded-control border border-hairline bg-white px-2 py-1 text-micro font-medium text-secondary hover:bg-tint hover:text-ink disabled:opacity-40"
					>
						Move down
					</button>
					<button
						type="button"
						onclick={deleteSelected}
						class="ml-auto rounded-control border border-hairline bg-white px-2 py-1 text-micro font-medium text-failed-text hover:bg-failed-surface"
					>
						Remove
					</button>
				</div>
			{/if}
		</header>

		<div class="min-h-0 flex-1 overflow-y-auto">
			{#if stepBannerDiagnostics.length > 0}
				<div
					class="space-y-1.5 border-b border-hairline px-4 py-2.5"
					data-testid="inspector-step-diagnostics"
				>
					{#each stepBannerDiagnostics as diag, i (`${diag.code}-${i}`)}
						{@const fix = !readonly ? quickFixFor(diag, flowGraph, lispSource) : null}
						<div
							role={diag.severity === 'error' ? 'alert' : 'status'}
							class="flex flex-col gap-1 rounded-control px-2.5 py-1.5 text-micro {diag.severity ===
							'error'
								? 'bg-failed-surface text-failed-text'
								: 'bg-waiting-surface text-waiting-strong'}"
						>
							<span class="break-words">{diagnosticHeadline(diag)}</span>
							{#if diag.hint}<span class="text-2xs text-secondary">{diag.hint}</span>{/if}
							{#if fix && onApplyQuickFix && (fix.sourceEdit || fix.edit)}
								<div>
									<button
										type="button"
										class="rounded-control border border-hairline bg-white px-2 py-0.5 text-2xs font-medium text-ink hover:border-border-strong"
										onclick={() => onApplyQuickFix?.(diag)}
									>
										{fix.label}
									</button>
								</div>
							{/if}
						</div>
					{/each}
				</div>
			{/if}
			{#key selectedNode.detail.kind}
				{#if selectedNode.detail.kind === 'start' || selectedNode.detail.kind === 'finish'}
					<WorkflowConfigForm
						node={selectedNode}
						{flowGraph}
						{readonly}
						{onApplyEdit}
						{next}
						{more}
					/>
				{:else if selectedNode.detail.kind === 'binding'}
					<BindingInspectorForm
						node={selectedNode}
						{flowGraph}
						{lispSource}
						{readonly}
						{onApplyEdit}
						{next}
						{more}
					/>
				{:else if selectedNode.detail.kind === 'agent'}
					<AgentStepForm
						node={selectedNode}
						{flowGraph}
						diagnostics={nodeDiagnostics}
						{scope}
						{readonly}
						{onApplyEdit}
						{onApplyQuickFix}
						{next}
						{more}
					/>
				{:else if selectedNode.detail.kind === 'merge'}
					<section class="border-b border-hairline px-4 py-3">
						<p class="text-support text-secondary">
							The paths split above meet again here, and the workflow carries on.
						</p>
					</section>
					{@render next()}
				{:else}
					<ControlStepForm node={selectedNode} {flowGraph} {readonly} {onApplyEdit} {next} {more} />
				{/if}
			{/key}

			{#if selectedNode.detail.kind !== 'merge' && selectedNode.detail.kind !== 'finish'}
				<LaterStepsCanUse node={selectedNode} {flowGraph} runStep={activeRunStep} />
			{/if}

			{#if selectedNode.detail.kind !== 'merge'}
				<DataFlowLineage node={selectedNode} {flowGraph} {onSelectNode} />
			{/if}

			{#if selectedNode.kind !== 'Merge'}
				<div class="border-t border-hairline px-4 py-3">
					<NoteEditor
						nodeId={selectedNode.id}
						note={selectedNode.kind === 'Start'
							? (selectedNode.note ?? flowGraph.note)
							: selectedNode.note}
						{readonly}
						{onApplyEdit}
					/>
				</div>
			{/if}
		</div>
	{:else}
		<div class="flex flex-1 flex-col justify-center gap-3 p-5 text-center">
			<div class="text-support font-medium text-ink">
				{flowGraph?.workflowName || 'Nothing selected'}
			</div>
			<p class="text-meta text-muted">
				Select a step on the canvas to see what it does and change it.
			</p>
			{#if flowGraph}
				<div class="flex flex-wrap justify-center gap-2 pt-1">
					<Button type="button" variant="secondary" onclick={() => onSelectNode('start')}>
						Workflow settings
					</Button>
					{#if onOpenHelpers}
						<Button type="button" variant="secondary" onclick={onOpenHelpers}>
							Helpers ({flowGraph.helpers?.length ?? 0})
						</Button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</aside>
