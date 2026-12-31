<script lang="ts">
	import type { RunSummary } from '#lib/api/types.js';
	import type { AiRunSummary } from '#lib/domain/ai-step.js';
	import { num } from '#lib/domain/format.js';
	import Status from '#lib/ui/Status.svelte';

	let {
		summary,
		parentInstanceId = null,
		parentRun = null,
		childCount = 0,
		pendingDecisions = []
	}: {
		summary: AiRunSummary;
		parentInstanceId?: string | null;
		parentRun?: RunSummary | null;
		childCount?: number;
		pendingDecisions?: RunSummary[];
	} = $props();

	const shortId = (id: string) => (id.length > 8 ? id.slice(0, 8) : id);
</script>

<section
	class="mt-5 rounded-container border border-hairline bg-white px-4 py-2.5"
	aria-label="AI run summary"
	data-testid="ai-run-summary"
>
	<div class="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 text-support">
		<div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 tabular-nums">
			<span>
				<strong class="font-semibold text-ink">{num(summary.turns)}</strong>
				<span class="text-secondary">{summary.turns === 1 ? 'turn' : 'turns'}</span>
			</span>
			<span class="text-muted" aria-hidden="true">·</span>
			<span>
				<strong class="font-semibold text-ink">{num(summary.toolCallCount)}</strong>
				<span class="text-secondary">
					{summary.toolCallCount === 1 ? 'tool call' : 'tool calls'}
				</span>
				{#if summary.retriedCount > 0}
					<span class="text-muted">({num(summary.retriedCount)} retried)</span>
				{/if}
			</span>
			{#if summary.usage?.totalTokens !== null && summary.usage?.totalTokens !== undefined}
				<span class="text-muted" aria-hidden="true">·</span>
				<span>
					<strong class="font-semibold text-ink">{num(summary.usage.totalTokens)}</strong>
					<span class="text-secondary">
						{summary.usage.totalTokens === 1 ? 'token' : 'tokens'}
					</span>
					{#if summary.usage.cacheReadTokens !== null && summary.usage.cacheReadTokens > 0}
						<span class="text-muted">
							({num(summary.usage.cacheReadTokens)} cached{summary.cacheHitPct !== null
								? ` · ${summary.cacheHitPct}%`
								: ''})
						</span>
					{/if}
				</span>
			{/if}
			{#if summary.tokenBudget}
				{@const spent = summary.usage?.totalTokens ?? 0}
				{@const pct = Math.min(100, Math.round((spent / summary.tokenBudget) * 100))}
				<span class="text-muted" aria-hidden="true">·</span>
				<span class="inline-flex items-center gap-2 text-meta text-secondary">
					<span>Budget {num(spent)} / {num(summary.tokenBudget)}</span>
					<span
						class="relative h-1.5 w-14 overflow-hidden rounded-full bg-row-2"
						aria-hidden="true"
						title="{pct}% of token budget"
					>
						<span
							class="absolute top-0 timeline-bar block h-full rounded-full {pct >= 95
								? 'bg-waiting'
								: 'bg-ink'}"
							style:--bar-left="0%"
							style:--bar-width="{pct}%"
						></span>
					</span>
				</span>
			{/if}
			{#if summary.stopReasonInfo}
				<span class="text-muted" aria-hidden="true">·</span>
				<span class="inline-flex items-center gap-1.5" data-testid="ai-run-stop-reason">
					<Status tone={summary.stopReasonInfo.tone} text={summary.stopReasonInfo.label} />
					<span class="mono text-meta text-muted">{summary.stopReasonInfo.raw}</span>
				</span>
			{/if}
			{#if summary.memorySaved}
				<span class="text-muted" aria-hidden="true">·</span>
				<span class="text-secondary">Memory saved</span>
			{/if}
		</div>

		{#if parentRun || parentInstanceId || childCount > 0}
			<div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-support tabular-nums">
				{#if parentRun}
					<span class="text-secondary">
						Part of
						<a class="link" href="/runs/{encodeURIComponent(parentRun.id)}">
							{parentRun.workflowName}
							<span class="mono text-meta text-muted">{shortId(parentRun.id)}</span>
						</a>
					</span>
				{:else if parentInstanceId}
					<span class="text-secondary">
						Part of
						<a class="mono text-meta link" href="/runs/{encodeURIComponent(parentInstanceId)}">
							{shortId(parentInstanceId)}
						</a>
					</span>
				{/if}
				{#if (parentRun || parentInstanceId) && childCount > 0}
					<span class="text-muted" aria-hidden="true">·</span>
				{/if}
				{#if childCount > 0}
					<a class="link" href="#run-children">
						{num(childCount)}
						{childCount === 1 ? 'child run' : 'child runs'}
					</a>
				{/if}
			</div>
		{/if}
	</div>

	{#if summary.validationErrors.length > 0}
		<div
			class="mt-2 rounded-control bg-failed-surface px-3 py-2 text-meta text-failed-text"
			role="alert"
			data-testid="ai-run-validation-errors"
		>
			<strong class="font-semibold">Schema validation failed:</strong>
			{summary.validationErrors.join('; ')}
		</div>
	{/if}

	{#if pendingDecisions.length > 0}
		<div
			class="mt-2 flex flex-wrap items-center justify-between gap-2 rounded-control bg-waiting-surface px-3 py-2 text-support"
			data-testid="ai-run-pending-decision"
		>
			<div class="flex flex-wrap items-center gap-2">
				<Status tone="waiting" text="Waiting on a person" emphasis="medium" />
				<span class="text-secondary">
					{pendingDecisions[0].workflowName}{#if pendingDecisions.length > 1}
						(+{pendingDecisions.length - 1} more){/if}
				</span>
			</div>
			{#if pendingDecisions[0].decisionId}
				<a
					class="font-medium text-waiting-strong hover:underline"
					href="/waiting?d={encodeURIComponent(pendingDecisions[0].decisionId)}"
					data-testid="ai-run-answer-child-decision"
				>
					Answer it →
				</a>
			{/if}
		</div>
	{/if}
</section>
