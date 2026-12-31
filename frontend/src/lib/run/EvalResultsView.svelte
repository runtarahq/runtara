<script lang="ts">
	import { core } from '#lib/api/client.js';
	import type { RunDetail } from '#lib/api/types.js';
	import BlobPreviewList from '#lib/blobs/BlobPreviewList.svelte';
	import {
		compareEvalRuns,
		extractEvalModel,
		formatAccuracy,
		parseEvalOutput,
		type EvalCaseDiff,
		type EvalRunDiff,
		type EvalRunSummary
	} from '#lib/domain/eval-run.js';
	import { cacheHitPercentage } from '#lib/domain/ai-step.js';
	import { ago } from '#lib/domain/format.js';
	import Button from '#lib/ui/Button.svelte';
	import Status from '#lib/ui/Status.svelte';

	let {
		run,
		evalSummary,
		timeZone
	}: {
		run: Pick<
			RunDetail,
			'id' | 'workflowId' | 'version' | 'usedVersion' | 'startedAt' | 'inputs' | 'outputs'
		>;
		evalSummary: EvalRunSummary;
		timeZone?: string;
	} = $props();

	const nf = new Intl.NumberFormat('en-US');

	let expanded = $state<Record<string, boolean>>({});
	let comparing = $state(false);
	let compareError = $state<string | null>(null);
	let compareEmpty = $state(false);
	let previousRun = $state<RunDetail | null>(null);
	let diff = $state<EvalRunDiff | null>(null);

	// Reset comparison and pre-expand failing/mismatching cases when switching runs.
	$effect(() => {
		void run.id;
		comparing = false;
		compareError = null;
		compareEmpty = false;
		previousRun = null;
		diff = null;
		const next: Record<string, boolean> = {};
		for (const c of evalSummary.results) {
			if (!c.passed) next[c.key] = true;
		}
		expanded = next;
	});

	const passedCases = $derived(evalSummary.results.filter((c) => c.passed).length);
	const cachePct = $derived(cacheHitPercentage(evalSummary.totalUsage));

	const diffByKey = $derived.by(() => {
		const map: Record<string, EvalCaseDiff> = {};
		if (!diff) return map;
		for (const c of diff.cases) map[c.key] = c;
		return map;
	});

	function toggleCase(key: string) {
		expanded = { ...expanded, [key]: !expanded[key] };
	}

	function formatValue(v: unknown): string {
		if (v === undefined) return '—';
		if (v === null) return 'null';
		if (typeof v === 'string') return v;
		return JSON.stringify(v);
	}

	function formatDeltaPct(delta: number): string {
		const sign = delta > 0 ? '+' : '';
		return `${sign}${delta.toFixed(1)}%`;
	}

	async function compareWithPrevious() {
		if (comparing) return;
		comparing = true;
		compareError = null;
		compareEmpty = false;
		try {
			const list = await core.runs({
				workflowId: run.workflowId,
				show: 'completed',
				range: 'custom',
				size: 10
			});
			const candidates = list.data.content.filter(
				(r) => r.id !== run.id && r.startedAt <= run.startedAt
			);
			const fallbackCandidates = candidates.length
				? candidates
				: list.data.content.filter((r) => r.id !== run.id);

			let matchedPrev: RunDetail | null = null;
			let matchedEval: EvalRunSummary | null = null;
			for (const cand of fallbackCandidates.slice(0, 5)) {
				const detail = (await core.run(cand.id)).data;
				const parsed = parseEvalOutput(detail.outputs);
				if (parsed) {
					matchedPrev = detail;
					matchedEval = parsed;
					break;
				}
			}

			if (!matchedPrev || !matchedEval) {
				previousRun = null;
				diff = null;
				compareEmpty = true;
				return;
			}

			previousRun = matchedPrev;
			diff = compareEvalRuns(evalSummary, matchedEval, {
				currentVersion: run.usedVersion ?? run.version,
				previousVersion: matchedPrev.usedVersion ?? matchedPrev.version,
				currentModel: extractEvalModel(run.inputs),
				previousModel: extractEvalModel(matchedPrev.inputs)
			});
		} catch {
			compareError = 'Could not load the previous evaluation run.';
		} finally {
			comparing = false;
		}
	}
</script>

<section
	class="mt-6 flex flex-col gap-4"
	aria-label="Evaluation results"
	data-testid="eval-results"
>
	<div class="flex flex-wrap items-center justify-between gap-3">
		<h2 class="text-micro font-semibold tracking-eyebrow text-muted">EVALUATION RESULTS</h2>
		<div class="flex items-center gap-2">
			<Button
				variant="secondary"
				disabled={comparing}
				onclick={() => void compareWithPrevious()}
				testid="eval-compare-btn"
			>
				{comparing ? 'Comparing…' : diff ? 'Refresh comparison' : 'Compare with previous run'}
			</Button>
		</div>
	</div>

	<div
		class="grid grid-cols-2 gap-3 rounded-container border border-hairline bg-white p-4 sm:grid-cols-4"
		data-testid="eval-kpi-strip"
	>
		<div class="rounded-control bg-tint px-3 py-2.5">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">ACCURACY</div>
			<div class="mt-1 text-figure font-semibold text-ink tabular-nums" data-testid="eval-accuracy">
				{formatAccuracy(evalSummary.accuracy)}
			</div>
			<div class="mt-0.5 text-meta text-secondary tabular-nums">
				{evalSummary.correct} / {evalSummary.fields} fields
			</div>
		</div>

		<div class="rounded-control bg-tint px-3 py-2.5">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">CASES</div>
			<div class="mt-1 text-figure font-semibold text-ink tabular-nums" data-testid="eval-cases">
				{passedCases} / {evalSummary.cases}
			</div>
			<div class="mt-0.5 text-meta text-secondary">Passed without mismatches</div>
		</div>

		<div class="rounded-control bg-tint px-3 py-2.5">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">FAILED CASES</div>
			<div
				class="mt-1 text-figure font-semibold tabular-nums {evalSummary.failed > 0
					? 'text-failed-text'
					: 'text-ink'}"
				data-testid="eval-failed"
			>
				{evalSummary.failed}
			</div>
			<div class="mt-0.5 text-meta text-secondary">
				{evalSummary.failed === 0 ? 'All cases completed' : 'Errors during extraction'}
			</div>
		</div>

		<div class="rounded-control bg-tint px-3 py-2.5">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">TOKENS</div>
			<div class="mt-1 text-figure font-semibold text-ink tabular-nums" data-testid="eval-tokens">
				{evalSummary.totalUsage ? nf.format(evalSummary.totalUsage.totalTokens) : '—'}
			</div>
			<div class="mt-0.5 text-meta text-secondary tabular-nums">
				{cachePct !== null ? `${cachePct}% cached` : 'Across all cases'}
			</div>
		</div>
	</div>

	{#if compareError}
		<p class="text-support text-failed-text" role="alert" data-testid="eval-compare-error">
			{compareError}
		</p>
	{:else if compareEmpty}
		<p
			class="rounded-container border border-hairline bg-white px-4 py-3 text-support text-secondary"
			data-testid="eval-compare-empty"
		>
			No earlier completed evaluation run found for this workflow.
		</p>
	{:else if diff && previousRun}
		<div
			class="rounded-container border border-hairline bg-white p-4"
			data-testid="eval-compare-panel"
		>
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div class="text-micro font-semibold tracking-eyebrow text-muted">
					COMPARED WITH PREVIOUS RUN ({ago(previousRun.startedAt)})
				</div>
				<a class="text-support link" href="/runs/{previousRun.id}">Open previous run →</a>
			</div>
			<div class="mt-2.5 grid grid-cols-1 gap-3 rounded-control bg-tint p-3 sm:grid-cols-3">
				<div>
					<div class="text-meta text-muted">Accuracy delta</div>
					<div
						class="mt-0.5 text-lead font-semibold tabular-nums {diff.accuracyDeltaPct > 0
							? 'text-ok'
							: diff.accuracyDeltaPct < 0
								? 'text-failed-text'
								: 'text-ink'}"
						data-testid="eval-accuracy-delta"
					>
						{formatDeltaPct(diff.accuracyDeltaPct)}
					</div>
				</div>
				<div>
					<div class="text-meta text-muted">Case changes</div>
					<div class="mt-0.5 text-support text-ink tabular-nums" data-testid="eval-case-changes">
						<span class="text-ok-text">{diff.improvements} improved</span>
						·
						<span class={diff.regressions > 0 ? 'font-medium text-failed-text' : 'text-secondary'}>
							{diff.regressions} regressed
						</span>
					</div>
				</div>
				<div>
					<div class="text-meta text-muted">Version &amp; model</div>
					<div class="mt-0.5 mono text-meta text-ink" data-testid="eval-model-diff">
						v{diff.previousVersion ?? '?'}{diff.previousModel ? ` ${diff.previousModel}` : ''} → v{diff.currentVersion ??
							'?'}{diff.currentModel ? ` ${diff.currentModel}` : ''}
					</div>
				</div>
			</div>
		</div>
	{/if}

	<div class="overflow-hidden rounded-container border border-hairline bg-white">
		<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div class="overflow-x-auto" tabindex="0" role="region" aria-label="Evaluation cases">
			<table class="w-full text-support" data-testid="eval-cases-table">
				<thead class="bg-tint text-left text-meta text-muted">
					<tr>
						<th class="py-2.5 pr-4 pl-4 font-medium">Document</th>
						<th class="py-2.5 pr-4 font-medium">Status</th>
						<th class="py-2.5 pr-4 text-right font-medium">Fields</th>
						<th class="py-2.5 pr-4 text-right font-medium">Mismatches</th>
						<th class="hidden py-2.5 pr-4 text-right font-medium sm:table-cell">Tokens</th>
						<th class="py-2.5 pr-4 text-right font-medium"><span class="sr-only">Details</span></th>
					</tr>
				</thead>
				<tbody>
					{#each evalSummary.results as c (c.key)}
						{@const isOpen = Boolean(expanded[c.key])}
						{@const caseDiff = diffByKey[c.key]}
						{@const hasDetails = Boolean(c.document || c.failure || c.wrong.length > 0)}
						<tr class="border-t border-row hover:bg-tint" data-testid="eval-case-row">
							<td class="py-2.5 pr-4 pl-4 font-medium text-ink">
								<div class="flex flex-wrap items-center gap-2">
									<span class="break-all">{c.documentLabel}</span>
									{#if caseDiff?.status === 'improved'}
										<span
											class="rounded-full border border-ok-border bg-ok-surface px-2 py-0.5 text-2xs font-medium text-ok-text"
											data-testid="eval-case-diff-badge"
										>
											Improved
										</span>
									{:else if caseDiff?.status === 'regressed'}
										<span
											class="rounded-full border border-failed-border bg-failed-surface px-2 py-0.5 text-2xs font-medium text-failed-text"
											data-testid="eval-case-diff-badge"
										>
											Regressed
										</span>
									{/if}
								</div>
							</td>
							<td class="py-2.5 pr-4 whitespace-nowrap">
								{#if c.failure}
									<Status tone="failed" text="Error" />
								{:else if c.wrong.length > 0}
									<Status tone="waiting" text="{c.wrong.length} wrong" />
								{:else}
									<Status tone="ok" text="Passed" />
								{/if}
							</td>
							<td class="py-2.5 pr-4 text-right text-secondary tabular-nums">{c.fields}</td>
							<td
								class="py-2.5 pr-4 text-right tabular-nums {c.wrong.length > 0
									? 'font-medium text-ink'
									: 'text-muted'}"
							>
								{c.wrong.length}
							</td>
							<td class="hidden py-2.5 pr-4 text-right mono text-meta text-secondary sm:table-cell">
								{c.usage ? nf.format(c.usage.totalTokens) : '—'}
							</td>
							<td class="py-2.5 pr-4 text-right whitespace-nowrap">
								{#if hasDetails}
									<button
										type="button"
										class="text-meta font-medium text-link hover:text-link-hover"
										aria-expanded={isOpen}
										onclick={() => toggleCase(c.key)}
										data-testid="eval-case-toggle"
									>
										{isOpen ? 'Hide' : 'Details'}
									</button>
								{/if}
							</td>
						</tr>
						{#if isOpen && hasDetails}
							<tr class="border-t border-row bg-tint" data-testid="eval-case-details">
								<td colspan={6} class="px-4 py-3">
									{#if c.failure}
										<p
											class="rounded-control bg-failed-surface px-3 py-2 text-support text-failed-text"
											data-testid="eval-case-failure"
										>
											{c.failure}
										</p>
									{/if}
									{#if c.wrong.length > 0}
										<div class="overflow-x-auto rounded-control bg-white p-3">
											<div class="mb-2 text-micro font-semibold tracking-eyebrow text-muted">
												FIELD MISMATCHES
											</div>
											<table class="w-full text-meta" data-testid="eval-diff-table">
												<thead class="text-left text-muted">
													<tr>
														<th class="pr-4 pb-1.5 font-medium">Field</th>
														<th class="pr-4 pb-1.5 font-medium">Expected</th>
														<th class="pb-1.5 font-medium">Got</th>
													</tr>
												</thead>
												<tbody>
													{#each c.wrong as w, wi (`${w.field}-${wi}`)}
														<tr class="border-t border-row">
															<td class="py-1.5 pr-4 mono font-medium text-ink">{w.field}</td>
															<td class="py-1.5 pr-4 mono text-ok-text">
																{formatValue(w.expected)}
															</td>
															<td class="py-1.5 mono text-failed-text">
																{formatValue(w.got)}
															</td>
														</tr>
													{/each}
												</tbody>
											</table>
										</div>
									{/if}
									{#if c.document}
										<div class={c.wrong.length > 0 || c.failure ? 'mt-3' : ''}>
											<BlobPreviewList blobs={[c.document]} heading="DOCUMENT" />
										</div>
									{/if}
								</td>
							</tr>
						{/if}
					{/each}
				</tbody>
			</table>
		</div>
	</div>
	{#if timeZone}
		<span class="sr-only">{timeZone}</span>
	{/if}
</section>
