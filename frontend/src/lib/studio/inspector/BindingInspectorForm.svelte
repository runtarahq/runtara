<script lang="ts">
	// Panel sections for a value step: how it is worked out (applied as typed), what it comes
	// to with sample inputs, and its reference in More.
	import { onDestroy, untrack, type Snippet } from 'svelte';
	import type { FlowGraphView, FlowNode, UiEdit } from '../types';
	import PanelMore from './PanelMore.svelte';
	import PanelSection from './PanelSection.svelte';
	import {
		CODE_AREA_CLASS,
		CODE_FIELD_CLASS,
		HINT_CLASS,
		LABEL_CLASS,
		createAutoApply,
		editHasChanges
	} from './panel-words';
	import {
		buildExpressionSuggestions,
		evaluateBindingChainPreview,
		type PureEvalPreviewResult,
		seedWorkflowSampleData
	} from './inspector-helpers';

	let {
		node,
		flowGraph,
		lispSource,
		readonly = false,
		onApplyEdit,
		next,
		more
	}: {
		node: FlowNode;
		flowGraph: FlowGraphView;
		lispSource: string;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		next?: Snippet;
		more?: Snippet;
	} = $props();

	const detail = $derived(node.detail.kind === 'binding' ? node.detail : null);

	let patternDraft = $state('');
	let exprDraft = $state('');
	let sampleDataJson = $state('');
	let showSampleData = $state(false);
	let dirty = false;
	let lastAppliedSig = '';
	let errorMsg = $state<string | null>(null);
	let preview = $state<PureEvalPreviewResult | null>(null);
	let evaluating = $state(false);
	let evalSeq = 0;
	let evalTimer: ReturnType<typeof setTimeout> | null = null;
	let lastNodeKey = '';
	let lastNodeId = '';

	const suggestions = $derived(buildExpressionSuggestions(flowGraph, node));

	const auto = createAutoApply(commit);
	onDestroy(() => auto.flushIfPending());

	$effect.pre(() => {
		if (!detail) return;
		const key = `${node.id}::${detail.pattern}::${detail.exprSource}`;
		if (key !== lastNodeKey) {
			const nodeChanged = lastNodeKey.split('::')[0] !== node.id;
			lastNodeKey = key;
			lastNodeId = node.id;
			lastAppliedSig = '';
			if (nodeChanged) {
				auto.cancel();
				dirty = false;
			} else if (untrack(() => dirty)) {
				return;
			}
			patternDraft = detail.pattern;
			exprDraft = detail.exprSource;
			errorMsg = null;
			if (nodeChanged || !untrack(() => sampleDataJson)) {
				sampleDataJson = JSON.stringify(seedWorkflowSampleData(flowGraph.config), null, 2);
			}
		}
	});

	function parseSampleData(): Record<string, unknown> | undefined {
		const trimmed = sampleDataJson.trim();
		if (!trimmed) return undefined;
		try {
			const parsed = JSON.parse(trimmed) as unknown;
			if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
				return parsed as Record<string, unknown>;
			}
		} catch {
			return undefined;
		}
		return undefined;
	}

	async function runPreview(sourceSnapshot: string, exprSnapshot: string) {
		const seq = ++evalSeq;
		evaluating = true;
		const res = await evaluateBindingChainPreview(
			sourceSnapshot,
			flowGraph,
			node.id,
			exprSnapshot,
			parseSampleData()
		);
		if (seq === evalSeq) {
			preview = res;
			evaluating = false;
		}
	}

	$effect(() => {
		if (!detail?.isPure) {
			preview = null;
			return;
		}
		const exprSnapshot = exprDraft;
		const sourceSnapshot = lispSource;
		const _sample = sampleDataJson;
		void _sample;
		if (evalTimer) clearTimeout(evalTimer);
		evalTimer = setTimeout(() => {
			void runPreview(sourceSnapshot, exprSnapshot);
		}, 120);
		return () => {
			if (evalTimer) {
				clearTimeout(evalTimer);
				evalTimer = null;
			}
		};
	});

	function typed() {
		dirty = true;
		auto.schedule();
	}
	function settle() {
		void auto.flush();
	}

	async function commit() {
		dirty = false;
		// The drafts belong to the step they were made for; a step switch may arrive first.
		if (node.id !== lastNodeId) return;
		if (readonly || !detail) return;
		const nextPattern = patternDraft.trim();
		const edit: UiEdit = {
			op: 'updateBindingExpr',
			nodeId: node.id,
			...(nextPattern !== detail.pattern.trim() ? { pattern: nextPattern || null } : {}),
			...(exprDraft !== detail.exprSource ? { exprSource: exprDraft } : {})
		};
		if (!editHasChanges(edit)) return;
		// The edit always carries the expression; only changed parts decide whether it applies.
		const full: UiEdit = { ...edit, exprSource: exprDraft };
		const sig = JSON.stringify(full);
		if (sig === lastAppliedSig) return;
		lastAppliedSig = sig;
		errorMsg = null;
		const ok = await onApplyEdit(full);
		if (!ok) errorMsg = 'That did not work out as a value. Check what was typed.';
	}
</script>

{#if detail}
	<div data-testid="inspector-binding-form">
		<PanelSection title="What it does">
			<div>
				<label for="binding-expr" class={LABEL_CLASS}>How it is worked out</label>
				<textarea
					id="binding-expr"
					rows={3}
					disabled={readonly}
					bind:value={exprDraft}
					oninput={typed}
					onblur={settle}
					class={CODE_AREA_CLASS}></textarea>
				{#if suggestions.length > 0 && !readonly}
					<div class="mt-1 flex flex-wrap items-center gap-1">
						<span class="text-meta text-muted">Can use:</span>
						{#each suggestions.slice(0, 8) as sym (sym)}
							<button
								type="button"
								class="rounded border border-hairline bg-tint px-1.5 py-0.5 text-meta text-secondary hover:bg-row"
								onclick={() => {
									exprDraft = exprDraft ? `${exprDraft} ${sym}` : sym;
									typed();
								}}
							>
								{sym}
							</button>
						{/each}
					</div>
				{/if}
			</div>
			{#if errorMsg}
				<p
					role="alert"
					class="rounded-control bg-failed-surface px-2.5 py-1.5 text-meta text-failed-text"
				>
					{errorMsg}
				</p>
			{/if}
		</PanelSection>

		{#if detail.isPure}
			<PanelSection title="What it returns">
				<div class="flex items-center justify-between">
					<span class="text-meta text-secondary">With sample inputs it comes to</span>
					<button
						type="button"
						class="text-meta font-medium text-link hover:text-link-hover"
						onclick={() => (showSampleData = !showSampleData)}
					>
						{showSampleData ? 'Hide sample inputs' : 'Sample inputs'}
					</button>
				</div>
				<div
					data-testid="inspector-pure-eval-preview"
					class="rounded-control border border-hairline bg-tint px-2 py-1.5 text-support"
				>
					{#if evaluating && !preview}
						<span class="text-muted">Working it out…</span>
					{:else if preview?.ok}
						<pre class="whitespace-pre-wrap text-ink">{preview.formatted}</pre>
					{:else if preview}
						<span class="text-failed-text">{preview.error}</span>
					{:else}
						<span class="text-muted">—</span>
					{/if}
				</div>
				{#if showSampleData}
					<div>
						<label for="binding-sample-data" class={LABEL_CLASS}>Sample inputs (JSON)</label>
						<textarea
							id="binding-sample-data"
							rows={3}
							bind:value={sampleDataJson}
							class="w-full rounded-control border border-line bg-white p-1.5 mono text-meta text-ink"
						></textarea>
					</div>
				{/if}
			</PanelSection>
		{/if}

		{@render next?.()}

		<PanelMore {readonly} {more}>
			<div>
				<label for="binding-pattern" class={LABEL_CLASS}>Reference</label>
				<input
					id="binding-pattern"
					type="text"
					disabled={readonly}
					bind:value={patternDraft}
					onblur={settle}
					class={CODE_FIELD_CLASS}
				/>
				<p class={HINT_CLASS}>The name later steps use for this value.</p>
			</div>
		</PanelMore>
	</div>
{/if}
