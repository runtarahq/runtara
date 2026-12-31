<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		AiUsageRollupResponse,
		RunDetail,
		RunRange,
		Scope,
		WorkflowSummary
	} from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { rangeBounds } from '#lib/domain/activity.js';
	import { cacheHitPercentage } from '#lib/domain/ai-step.js';
	import { isEvalWorkflow, parseEvalOutput, type EvalRunSummary } from '#lib/domain/eval-run.js';
	import { duration } from '#lib/domain/format.js';
	import RunNowDialog from '#lib/run/RunNowDialog.svelte';
	import {
		asksFirst,
		isUnbuiltWorkflowError,
		loadRunPlan,
		type RunPlan
	} from '#lib/run/run-plan.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';

	type ScopeWorkflowRef = Pick<WorkflowSummary, 'id' | 'name' | 'slug' | 'tags'>;

	let {
		scope,
		range = '7d',
		from = '',
		to = '',
		timeZone,
		workflowId,
		workflows = [],
		workflowsReady = true
	}: {
		scope: Scope;
		range?: RunRange;
		from?: string;
		to?: string;
		timeZone?: string;
		workflowId?: string;
		workflows?: ScopeWorkflowRef[];
		workflowsReady?: boolean;
	} = $props();

	const nf = new Intl.NumberFormat('en-US');

	function formatCompactTokens(tokens: number): string {
		if (!Number.isFinite(tokens) || tokens <= 0) return '0';
		if (tokens < 1_000) return nf.format(Math.round(tokens));
		if (tokens < 1_000_000) {
			const k = tokens / 1_000;
			return `${k >= 100 ? Math.round(k) : Number(k.toFixed(1))}K`;
		}
		return `${(tokens / 1_000_000).toFixed(2)}M`;
	}

	function computeCachePct(promptTokens: number, cacheReadTokens: number): number {
		return (
			cacheHitPercentage({
				promptTokens,
				completionTokens: null,
				totalTokens: null,
				cacheReadTokens,
				cacheWriteTokens: null
			}) ?? 0
		);
	}

	function formatUsd(usd: number | null | undefined): string {
		if (usd === null || usd === undefined || !Number.isFinite(usd)) return '—';
		return usd < 0.01 && usd > 0 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`;
	}

	const tree = $derived.by(() => {
		try {
			return spaceTree();
		} catch {
			return null;
		}
	});

	const evalWorkflows = $derived(workflows.filter((w) => isEvalWorkflow(w, tree)));
	const evalWorkflowIds = $derived(new Set(evalWorkflows.map((w) => w.id)));

	const activeWorkflow = $derived(
		workflowId ? (workflows.find((w) => w.id === workflowId) ?? null) : null
	);
	const bounds = $derived(rangeBounds(range, from, to, timeZone));
	const rangeEyebrow = $derived(
		range === 'today'
			? 'TODAY'
			: range === 'yesterday'
				? 'YESTERDAY'
				: range === '7d'
					? 'LAST 7 DAYS'
					: 'SELECTED DATES'
	);
	const rangeTitle = $derived(
		range === 'today'
			? 'Today'
			: range === 'yesterday'
				? 'Yesterday'
				: range === '7d'
					? 'Last 7 days'
					: 'Selected dates'
	);
	const rangePhrase = $derived(
		range === 'today'
			? 'today'
			: range === 'yesterday'
				? 'yesterday'
				: range === '7d'
					? 'in the last 7 days'
					: 'in these dates'
	);

	let usage = $state<AiUsageRollupResponse | null>(null);
	let usageLoading = $state(true);
	let usageError = $state(false);
	let breakdownOpen = $state(false);

	let latestEval = $state<{ run: RunDetail; eval: EvalRunSummary } | null>(null);
	let evalLoading = $state(true);
	const detailCache: Record<string, RunDetail> = {};

	let usageSeq = 0;
	$effect(() => {
		const spaceId = scope.spaceId;
		const cut = scope.cut;
		const since = bounds.createdFrom;
		const until = bounds.createdTo;
		const wfId = workflowId || undefined;
		const seq = ++usageSeq;
		usageLoading = true;
		usageError = false;
		void core
			.spaceAiUsage(spaceId, { cut, since, until, workflowId: wfId })
			.then((res) => {
				if (seq !== usageSeq) return;
				usage = res;
				usageLoading = false;
			})
			.catch(() => {
				if (seq !== usageSeq) return;
				usage = null;
				usageError = true;
				usageLoading = false;
			});
	});

	let evalSeq = 0;
	$effect(() => {
		if (!workflowsReady) return;
		if (workflows.length === 0) {
			evalSeq++;
			latestEval = null;
			evalLoading = false;
			return;
		}
		const spaceId = scope.spaceId;
		const cut = scope.cut;
		const activeRange = range;
		const customBounds = activeRange === 'custom' ? bounds : {};
		const wfIds = evalWorkflowIds;
		const seq = ++evalSeq;
		evalLoading = true;
		const targetWfId = workflowId || (wfIds.size === 1 ? [...wfIds][0] : undefined);

		void (async () => {
			try {
				const list = await core.runs({
					spaceId,
					cut,
					range: activeRange,
					...customBounds,
					show: 'completed',
					size: 20,
					...(targetWfId ? { workflowId: targetWfId } : {})
				});
				if (seq !== evalSeq) return;

				const items = list.data.content ?? [];
				const prioritized = [
					...items.filter((r) => wfIds.has(r.workflowId)),
					...items.filter((r) => !wfIds.has(r.workflowId)).slice(0, 5)
				];

				let found: { run: RunDetail; eval: EvalRunSummary } | null = null;
				for (const item of prioritized) {
					let detail = detailCache[item.id];
					if (!detail) {
						detail = (await core.run(item.id)).data;
						detailCache[item.id] = detail;
					}
					if (seq !== evalSeq) return;
					const parsed = parseEvalOutput(detail.outputs);
					if (parsed) {
						found = { run: detail, eval: parsed };
						break;
					}
				}
				if (seq !== evalSeq) return;
				latestEval = found;
			} catch {
				if (seq !== evalSeq) return;
				latestEval = null;
			} finally {
				if (seq === evalSeq) evalLoading = false;
			}
		})();
	});

	const cachePct = $derived(
		usage ? computeCachePct(usage.totals.promptTokens, usage.totals.cacheReadTokens) : 0
	);

	// Launch evals directly from the strip (opens RunNowDialog when inputs are required).
	let runningEval = $state(false);
	let runDialogOpen = $state(false);
	let runTarget = $state<{ id: string; name: string; plan: RunPlan } | null>(null);

	async function handleRunEvals() {
		if (runningEval) return;
		const target =
			(latestEval
				? (workflows.find((w) => w.id === latestEval!.run.workflowId) ?? {
						id: latestEval.run.workflowId,
						name: latestEval.run.workflowName
					})
				: null) ?? evalWorkflows[0];

		if (!target) {
			void goto('/new');
			return;
		}
		if (!can('workflow:execute')) {
			void goto(`/workflows/${encodeURIComponent(target.id)}`);
			return;
		}

		runningEval = true;
		try {
			const plan = await loadRunPlan(target.id);
			if (plan.buildFailed) {
				notify({
					tone: 'error',
					title: `${target.name} did not build`,
					text: 'Open it in the editor and fix its problems before running it.'
				});
				void goto(`/workflows/${encodeURIComponent(target.id)}`);
				return;
			}
			if (asksFirst(plan)) {
				runTarget = { id: target.id, name: target.name, plan };
				runDialogOpen = true;
				return;
			}
			const res = await core.executeWorkflow(
				target.id,
				{ inputs: { data: {}, variables: {} } },
				plan.version
			);
			void goto(`/runs/${encodeURIComponent(res.instanceId)}`);
		} catch (e) {
			const unbuilt = e instanceof ApiRequestError && isUnbuiltWorkflowError(e.message, e.code);
			if (unbuilt) {
				notify({
					tone: 'error',
					title: `${target.name} did not build`,
					text: 'Open it in the editor and fix its problems before running it.'
				});
			} else {
				void goto(`/workflows/${encodeURIComponent(target.id)}`);
			}
		} finally {
			runningEval = false;
		}
	}

	const evalDotClass = $derived(
		!latestEval
			? 'bg-muted'
			: latestEval.eval.failed > 0
				? 'bg-failed'
				: latestEval.eval.correct < latestEval.eval.fields
					? 'bg-waiting'
					: 'bg-ok'
	);

	// Keep detailCache bounded across long sessions.
	$effect(() => {
		void untrack(() => {
			const keys = Object.keys(detailCache);
			if (keys.length > 100) {
				for (const k of keys) delete detailCache[k];
			}
		});
	});
</script>

<div class="rhythm-16 grid grid-cols-1 gap-4 md:grid-cols-2" data-testid="activity-ai-strip">
	<section
		class="flex items-center justify-between gap-4 rounded-container border border-hairline bg-white px-4 py-3.5"
		aria-label="AI usage {rangePhrase}"
		data-testid="activity-ai-usage-card"
	>
		<div class="min-w-0">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">
				AI USAGE · {rangeEyebrow}{activeWorkflow ? ` · ${activeWorkflow.name.toUpperCase()}` : ''}
			</div>
			<p class="mt-1 text-support text-ink tabular-nums" data-testid="activity-ai-usage-line">
				{#if usageLoading && !usage}
					<span class="text-muted">Loading AI usage…</span>
				{:else if usageError || !usage}
					<span class="text-muted">No AI usage recorded {rangePhrase}</span>
				{:else if usage.totals.calls === 0}
					<span class="text-muted">No AI usage {rangePhrase}</span>
				{:else}
					<strong class="font-semibold">{nf.format(usage.totals.runsCount)}</strong>
					{usage.totals.runsCount === 1 ? ' agent run' : ' agent runs'}
					·
					<strong class="font-semibold">{formatCompactTokens(usage.totals.totalTokens)}</strong>
					tokens ·
					<strong class="font-semibold">{cachePct}%</strong>
					cached
				{/if}
			</p>
		</div>
		{#if usage && usage.totals.calls > 0}
			<button
				type="button"
				class="shrink-0 text-support font-medium text-link hover:text-link-hover"
				onclick={() => (breakdownOpen = true)}
				data-testid="activity-ai-breakdown-btn"
			>
				Breakdown →
			</button>
		{/if}
	</section>

	<section
		class="flex items-center justify-between gap-4 rounded-container border border-hairline bg-white px-4 py-3.5"
		aria-label="Latest evaluation"
		data-testid="activity-latest-eval-card"
	>
		<div class="min-w-0">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">LATEST EVALUATION</div>
			<div class="mt-1 text-support" data-testid="activity-latest-eval-line">
				{#if evalLoading && !latestEval}
					<span class="text-muted">Checking evaluations…</span>
				{:else if latestEval}
					<a
						href="/runs/{latestEval.run.id}"
						class="inline-flex max-w-full flex-wrap items-center gap-x-1.5 gap-y-0.5 hover:underline"
					>
						<span class="size-1.75 shrink-0 rounded-full {evalDotClass}" aria-hidden="true"></span>
						<span class="font-semibold text-ink">{latestEval.run.workflowName}</span>
						<span class="text-ink tabular-nums">
							{latestEval.eval.correct} / {latestEval.eval.fields} passed · v{latestEval.run
								.usedVersion ?? latestEval.run.version}
						</span>
					</a>
				{:else}
					<span class="text-muted">No evaluation runs {rangePhrase}</span>
				{/if}
			</div>
		</div>
		<Button
			variant="secondary"
			disabled={runningEval}
			onclick={() => void handleRunEvals()}
			testid="activity-run-evals-btn"
		>
			{runningEval ? 'Starting…' : 'Run evals'}
		</Button>
	</section>
</div>

{#if usage}
	<Dialog
		bind:open={breakdownOpen}
		title="AI usage · {rangeTitle}{activeWorkflow ? ` · ${activeWorkflow.name}` : ''}"
		width={680}
	>
		<div class="mt-4 flex flex-col gap-5" data-testid="ai-usage-breakdown-dialog">
			<div class="grid grid-cols-2 gap-3 rounded-control bg-tint p-3.5 sm:grid-cols-4">
				<div>
					<div class="text-micro font-semibold tracking-eyebrow text-muted">RUNS</div>
					<div class="mt-1 text-lead font-semibold text-ink tabular-nums">
						{nf.format(usage.totals.runsCount)}
					</div>
					<div class="text-meta text-muted tabular-nums">
						{nf.format(usage.totals.calls)} calls
					</div>
				</div>
				<div>
					<div class="text-micro font-semibold tracking-eyebrow text-muted">TOTAL TOKENS</div>
					<div class="mt-1 text-lead font-semibold text-ink tabular-nums">
						{formatCompactTokens(usage.totals.totalTokens)}
					</div>
					<div class="text-meta text-muted tabular-nums">
						{nf.format(usage.totals.promptTokens)} in · {nf.format(usage.totals.completionTokens)} out
					</div>
				</div>
				<div>
					<div class="text-micro font-semibold tracking-eyebrow text-muted">CACHED</div>
					<div class="mt-1 text-lead font-semibold text-ink tabular-nums">{cachePct}%</div>
					<div class="text-meta text-muted tabular-nums">
						{nf.format(usage.totals.cacheReadTokens)} read
					</div>
				</div>
				<div>
					<div class="text-micro font-semibold tracking-eyebrow text-muted">ESTIMATED COST</div>
					<div class="mt-1 text-lead font-semibold text-ink tabular-nums">
						{formatUsd(usage.totals.estimatedCostUsd)}
					</div>
					<div class="text-meta text-muted">{rangeTitle}</div>
				</div>
			</div>

			{#if usage.byModel.length > 0}
				<div>
					<h3 class="text-micro font-semibold tracking-eyebrow text-muted">BY MODEL</h3>
					<div class="mt-2 overflow-hidden rounded-container border border-hairline">
						<table class="w-full text-support" data-testid="ai-usage-by-model">
							<thead class="bg-tint text-left text-meta text-muted">
								<tr>
									<th class="py-2 pr-4 pl-3 font-medium">Model</th>
									<th class="py-2 pr-4 text-right font-medium">Calls</th>
									<th class="py-2 pr-4 text-right font-medium">Tokens</th>
									<th class="py-2 pr-4 text-right font-medium">Cached</th>
									<th class="py-2 pr-3 text-right font-medium">Est. cost</th>
								</tr>
							</thead>
							<tbody>
								{#each usage.byModel as m (m.model)}
									<tr class="border-t border-row">
										<td class="py-2 pr-4 pl-3 mono text-meta text-ink">{m.model}</td>
										<td class="py-2 pr-4 text-right text-secondary tabular-nums">
											{nf.format(m.calls)}
										</td>
										<td class="py-2 pr-4 text-right text-ink tabular-nums">
											{formatCompactTokens(m.totalTokens)}
										</td>
										<td class="py-2 pr-4 text-right text-secondary tabular-nums">
											{computeCachePct(m.promptTokens, m.cacheReadTokens)}%
										</td>
										<td class="py-2 pr-3 text-right text-secondary tabular-nums">
											{formatUsd(m.estimatedCostUsd)}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</div>
			{/if}

			{#if usage.byWorkflow.length > 0}
				<div>
					<h3 class="text-micro font-semibold tracking-eyebrow text-muted">BY WORKFLOW</h3>
					<div class="mt-2 overflow-hidden rounded-container border border-hairline">
						<table class="w-full text-support" data-testid="ai-usage-by-workflow">
							<thead class="bg-tint text-left text-meta text-muted">
								<tr>
									<th class="py-2 pr-4 pl-3 font-medium">Workflow</th>
									<th class="py-2 pr-4 text-right font-medium">Runs</th>
									<th class="py-2 pr-4 text-right font-medium">Tokens</th>
									<th class="py-2 pr-3 text-right font-medium">Est. cost</th>
								</tr>
							</thead>
							<tbody>
								{#each usage.byWorkflow as wf (wf.workflowId)}
									<tr class="border-t border-row hover:bg-tint">
										<td class="py-2 pr-4 pl-3 font-medium">
											<a class="link" href="/workflows/{wf.workflowId}">{wf.workflowName}</a>
										</td>
										<td class="py-2 pr-4 text-right text-secondary tabular-nums">
											{nf.format(wf.runsCount)}
										</td>
										<td class="py-2 pr-4 text-right text-ink tabular-nums">
											{formatCompactTokens(wf.totalTokens)}
										</td>
										<td class="py-2 pr-3 text-right text-secondary tabular-nums">
											{formatUsd(wf.estimatedCostUsd)}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</div>
			{/if}

			{#if latestEval?.run.durationMs !== null && latestEval?.run.durationMs !== undefined}
				<p class="text-meta text-muted">
					Latest evaluation ({latestEval.run.workflowName}) finished in {duration(
						latestEval.run.durationMs
					)}.
				</p>
			{/if}
		</div>
	</Dialog>
{/if}

{#if runTarget}
	<RunNowDialog
		bind:open={runDialogOpen}
		workflowId={runTarget.id}
		workflowName={runTarget.name}
		plan={runTarget.plan}
	/>
{/if}

<style>
	.rhythm-16 {
		margin-top: 16px;
	}
</style>
