<script lang="ts">
	import { core } from '#lib/api/client.js';
	import type { RunSummary } from '#lib/api/types.js';
	import { duration } from '#lib/domain/format.js';
	import { statusHead } from '#lib/domain/run.js';
	import { runStatusLabel } from '#lib/domain/status.js';
	import Status from '#lib/ui/Status.svelte';

	let {
		children
	}: {
		children: RunSummary[];
	} = $props();

	let nestedByParent = $state<Record<string, RunSummary[]>>({});
	let expanded = $state<Record<string, boolean>>({});
	let loadingId = $state<string | null>(null);

	async function toggleNested(parentId: string) {
		if (expanded[parentId]) {
			expanded = { ...expanded, [parentId]: false };
			return;
		}
		if (!nestedByParent[parentId]) {
			loadingId = parentId;
			try {
				const res = await core.runs({ parentInstanceId: parentId, range: 'custom', size: 50 });
				nestedByParent = { ...nestedByParent, [parentId]: res.data.content };
			} catch {
				nestedByParent = { ...nestedByParent, [parentId]: [] };
			} finally {
				loadingId = null;
			}
		}
		expanded = { ...expanded, [parentId]: true };
	}
</script>

{#if children.length > 0}
	<section
		id="run-children"
		class="rounded-container border border-hairline p-5"
		aria-labelledby="run-children-heading"
		data-testid="run-children"
	>
		<h2 id="run-children-heading" class="text-micro font-semibold tracking-eyebrow text-muted">
			RUNS IT STARTED · {children.length}
		</h2>
		<ul class="mt-2 text-support">
			{#each children as c (c.id)}
				{@const l = runStatusLabel(c.status)}
				{@const nested = nestedByParent[c.id]}
				<li class="border-t border-row py-2 first:border-t-0">
					<div class="flex flex-wrap items-center gap-x-3 gap-y-1">
						<a
							class="inline-flex min-h-7 items-center mono link"
							href="/runs/{encodeURIComponent(c.id)}"
						>
							{c.id}
						</a>
						<span class="min-w-0 flex-1 truncate font-medium text-ink">{c.workflowName}</span>
						{#if c.runLabel}
							<span class="truncate mono text-meta text-muted">{c.runLabel}</span>
						{/if}
						{#if c.durationMs !== null}
							<span class="mono text-meta text-muted tabular-nums">{duration(c.durationMs)}</span>
						{/if}
						<Status tone={l.tone} text={statusHead(c.statusText || l.text)} />
						<button
							type="button"
							class="text-meta text-muted hover:text-ink"
							disabled={loadingId === c.id}
							onclick={() => void toggleNested(c.id)}
							data-testid="toggle-nested-children-{c.id}"
						>
							{#if loadingId === c.id}
								Loading…
							{:else if expanded[c.id]}
								Hide child runs
							{:else}
								Show child runs
							{/if}
						</button>
					</div>

					{#if c.status === 'suspended' && c.decisionId}
						<div
							class="mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded-control bg-waiting-surface px-3 py-1.5 text-meta"
							data-testid="child-run-pending-decision"
						>
							<Status tone="waiting" text="Waiting on a person" emphasis="medium" />
							<a
								class="font-medium text-waiting-strong hover:underline"
								href="/waiting?d={encodeURIComponent(c.decisionId)}"
							>
								Answer it →
							</a>
						</div>
					{/if}

					{#if expanded[c.id] && nested}
						{#if nested.length === 0}
							<p class="mt-1.5 pl-4 text-meta text-muted">No child runs started.</p>
						{:else}
							<ul
								class="mt-2 space-y-1.5 border-l border-row pl-4"
								data-testid="nested-children-list"
							>
								{#each nested as nc (nc.id)}
									{@const nl = runStatusLabel(nc.status)}
									<li class="flex flex-wrap items-center gap-2 text-meta">
										<a class="mono link" href="/runs/{encodeURIComponent(nc.id)}">
											{nc.id}
										</a>
										<span class="min-w-0 flex-1 truncate text-ink">{nc.workflowName}</span>
										<Status tone={nl.tone} text={statusHead(nc.statusText || nl.text)} />
										{#if nc.status === 'suspended' && nc.decisionId}
											<a
												class="font-medium text-waiting-strong hover:underline"
												href="/waiting?d={encodeURIComponent(nc.decisionId)}"
											>
												Waiting on a person · Answer it →
											</a>
										{/if}
									</li>
								{/each}
							</ul>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
	</section>
{/if}
