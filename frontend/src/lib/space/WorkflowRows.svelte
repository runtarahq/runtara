<script lang="ts">
	import type { WorkflowSummary } from '#lib/api/types.js';
	import { ago } from '#lib/domain/format.js';
	import Status from '#lib/ui/Status.svelte';

	// Workflow rows on an overview: name, what starts it, last run, status (06).
	let {
		workflows,
		showWhere = false,
		spaceName = '',
		class: cls = ''
	}: {
		workflows: WorkflowSummary[];
		showWhere?: boolean;
		spaceName?: string;
		class?: string;
	} = $props();
</script>

<div class="rounded-container border border-hairline {cls}">
	<!-- Column names, in the same widths as the rows below (screen readers read each row's own words). -->
	<div
		class="hidden items-center gap-4 border-b border-row px-4 py-1.5 text-meta text-muted sm:flex"
		aria-hidden="true"
		data-testid="workflow-rows-head"
	>
		<span class="min-w-0 flex-1">Workflow</span>
		{#if showWhere}<span class="hidden w-40 shrink-0 md:block">Lives in</span>{/if}
		<span class="hidden w-50 shrink-0 lg:block">Starts with</span>
		<span class="hidden w-22.5 shrink-0 sm:block">Last run</span>
		<span class="shrink-0 sm:w-52.5">Status</span>
	</div>
	<ul data-testid="workflow-rows">
		{#each workflows as w (w.id)}
			<li
				class="flex items-center gap-4 border-t border-row px-4 py-2.5 text-support first:border-t-0"
				data-testid="workflow-row"
				data-name={w.name}
			>
				<div class="min-w-0 flex-1">
					<a
						class="inline-flex min-h-7 max-w-full items-center truncate font-medium text-ink hover:underline"
						href="/workflows/{w.id}"
					>
						{w.name}
					</a>
					{#if w.latestFailedRunId}<a
							class="ml-2 text-meta text-failed-text hover:underline"
							href="/runs/{w.latestFailedRunId}"
							data-testid="failed-run-link"
						>
							See the failed run
						</a>{/if}
					{#if showWhere}
						<div class="mt-0.5 truncate text-meta text-muted md:hidden">
							{w.spacePath || spaceName || '—'}
						</div>
					{/if}
				</div>
				{#if showWhere}<span class="hidden w-40 shrink-0 truncate text-muted md:block">
						{w.spacePath || spaceName || '—'}
					</span>{/if}
				<span class="hidden w-50 shrink-0 truncate text-secondary lg:block">
					{w.start?.label ?? 'Nothing yet'}
				</span>
				<span class="hidden w-22.5 shrink-0 text-muted sm:block">
					{w.lastRun ? ago(w.lastRun.at) : 'Never'}
				</span>
				<span class="shrink-0 whitespace-nowrap sm:w-52.5">
					<Status tone={w.status.tone} text={w.status.text} />
				</span>
			</li>
		{/each}
	</ul>
</div>
