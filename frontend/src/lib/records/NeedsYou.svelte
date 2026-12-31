<script lang="ts">
	import { num, plural } from '#lib/domain/format.js';
	import type { RecordStatus } from './status';
	import { NEEDS_YOU, recordStatusLabel } from './status';

	// What needs you, above the table (16): built only from the statuses the server returns.
	// Each part narrows the table to its records; with nothing failing, waiting or running it
	// says so plainly.
	let {
		counts,
		total,
		need,
		onneed
	}: {
		counts: Partial<Record<RecordStatus, number>>;
		total: number;
		need: RecordStatus | null;
		onneed: (k: RecordStatus | null) => void;
	} = $props();

	const parts = $derived(NEEDS_YOU.filter((p) => (counts[p.key] ?? 0) > 0));
	const needs = $derived(parts.filter((p) => p.group === 'needs'));
	const progress = $derived(parts.filter((p) => p.group === 'progress'));
	const finished = $derived(counts.finished ?? 0);
	const stopped = $derived(counts.stopped ?? 0);
	const dot: Record<string, string> = {
		failed: 'bg-failed',
		waiting: 'bg-waiting',
		running: 'bg-running',
		ok: 'bg-ok',
		muted: 'border border-border-focus'
	};
</script>

{#snippet part(p: (typeof NEEDS_YOU)[number])}
	{@const tone = recordStatusLabel(p.key).tone}
	<button
		type="button"
		class="inline-flex h-7 items-center gap-1.5 rounded-control border px-2 whitespace-nowrap hover:bg-tint {need ===
		p.key
			? 'border-ink text-ink'
			: 'border-transparent text-secondary'}"
		aria-pressed={need === p.key}
		onclick={() => onneed(need === p.key ? null : p.key)}
		data-testid="need-{p.key}"
	>
		<span class="size-1.75 shrink-0 rounded-full {dot[tone]}" aria-hidden="true"></span>
		{p.words(counts[p.key] ?? 0)}
	</button>
{/snippet}

<div
	class="flex min-h-9 flex-wrap items-center gap-x-5 gap-y-1 text-support"
	data-testid="needs-you"
	role="group"
	aria-label="What needs you"
>
	{#if parts.length}
		{#if needs.length}
			<div class="flex flex-wrap items-center gap-1">
				<span class="mr-1 font-medium text-ink">Needs you</span>
				{#each needs as p (p.key)}{@render part(p)}{/each}
			</div>
		{/if}
		{#if progress.length}
			<div class="flex flex-wrap items-center gap-1">
				<span class="mr-1 font-medium text-ink">In progress</span>
				{#each progress as p (p.key)}{@render part(p)}{/each}
			</div>
		{/if}
		{#if need}
			<button
				type="button"
				class="ml-auto inline-flex h-7 items-center text-secondary hover:text-ink"
				onclick={() => onneed(null)}
				data-testid="show-all"
			>
				Show all records
			</button>
		{/if}
	{:else if total > 0}
		<p class="inline-flex items-center gap-2 text-secondary" data-testid="all-well">
			<span class="size-1.75 shrink-0 rounded-full bg-ok" aria-hidden="true"></span>
			<span>
				<span class="font-medium text-ink">Nothing needs you.</span>
				{#if finished === total}
					{total === 1
						? 'Its one record finished its latest run.'
						: `All ${num(total)} records finished their latest run.`}
				{:else}
					{num(finished)} of {plural(total, 'record')} finished their latest run{stopped
						? `; ${num(stopped)} ${stopped === 1 ? 'was' : 'were'} stopped`
						: ''}.
				{/if}
			</span>
		</p>
	{/if}
</div>
