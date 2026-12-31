<script lang="ts">
	import type { AttentionItem } from '#lib/api/types.js';
	import { ago } from '#lib/domain/format.js';
	import { envelopeWords, errorEnvelope, statusHead } from '#lib/domain/run.js';
	import Button from '#lib/ui/Button.svelte';
	import Status from '#lib/ui/Status.svelte';

	// "Needs attention · N" leads the page when something needs it (06).
	// On a workflow's own page (08) the rows do not repeat its name and place.
	let { items, own = false }: { items: AttentionItem[]; own?: boolean } = $props();
</script>

<section
	class="mt-8 rounded-container border border-waiting-border bg-waiting-surface"
	data-testid="needs-attention"
	aria-labelledby="na-title"
>
	<h2 id="na-title" class="px-4 pt-3 pb-2 text-support font-semibold">
		Needs attention · {items.length}
	</h2>
	<ul>
		{#each items as item, i (item.kind === 'failure' ? item.runId : `${item.runId ?? i}:${item.decisionId}`)}
			<li
				class="flex flex-wrap items-center gap-x-4 gap-y-1.5 border-t border-waiting-border px-4 py-2.5 text-support"
				data-testid="attention-item"
				data-kind={item.kind}
			>
				{#if item.kind === 'failure'}
					{@const failure = errorEnvelope(item.text)}
					<span class="mr-auto min-w-0 truncate sm:mr-0 sm:w-37.5 sm:shrink-0">
						<Status tone="failed" text={statusHead(item.text)} />
					</span>
					<span
						class="order-first min-w-0 basis-full truncate sm:order-none sm:flex-1 sm:basis-auto"
					>
						<span class="font-medium">
							{own ? 'Its latest run' : item.workflowName}
						</span>{#if item.spacePath && !own}<span class="text-muted">
								{` · ${item.spacePath}`}
							</span>{/if}{#if failure}<span class="text-secondary" data-testid="attention-error">
								{` · ${envelopeWords(failure)}`}
							</span>{/if}
					</span>
					<span class="hidden w-22 shrink-0 text-right text-muted sm:inline">
						{ago(item.at)}
					</span>
					<span class="flex shrink-0 justify-end sm:w-28">
						<Button href="/runs/{item.runId}">Open the run</Button>
					</span>
				{:else}
					<span class="mr-auto shrink-0 sm:mr-0 sm:w-37.5">
						<Status tone="waiting" text="Waiting" />
					</span>
					<span
						class="order-first min-w-0 basis-full truncate sm:order-none sm:flex-1 sm:basis-auto"
					>
						<span class="font-medium">{item.question}</span>{#if item.spacePath && !own}<span
								class="text-muted"
							>
								{` · ${item.spacePath}`}
							</span>{/if}
					</span>
					<span class="hidden w-22 shrink-0 text-right text-muted sm:inline">
						{ago(item.at)}
					</span>
					<span class="flex shrink-0 justify-end sm:w-28">
						<Button href="/waiting?d={item.decisionId}">Decide</Button>
					</span>
				{/if}
			</li>
		{/each}
	</ul>
</section>
