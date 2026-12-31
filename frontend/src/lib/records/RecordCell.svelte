<script lang="ts">
	import { cellOf, plainValue } from './cells';
	import type { Column } from './schema';
	import { sentenceCase } from './schema';
	import Popover from './Popover.svelte';

	// One cell of the Records table (16, "Cells").
	let { value, column, timeZone }: { value: unknown; column: Column; timeZone?: string } = $props();
	const cell = $derived(cellOf(value, column, timeZone));
</script>

{#if cell.kind === 'none'}
	<span class="text-border-focus" title={cell.tip} data-cell="none">—</span>
{:else if cell.kind === 'text'}
	<span
		class={cell.numeric ? 'tabular-nums' : 'block max-w-60 truncate'}
		title={cell.tip ?? (cell.numeric ? undefined : cell.text)}
	>
		{cell.text}
	</span>
{:else if cell.kind === 'other'}
	<span
		class="inline-block max-w-60 truncate rounded-sm bg-waiting-surface-strong px-1 text-ink"
		title={cell.tip}
		data-cell="other"
	>
		{cell.text}
	</span>
{:else if cell.kind === 'chips'}
	<span class="inline-flex max-w-70 items-center gap-1 whitespace-nowrap" title={cell.tip}>
		{#each cell.shown as chip, i (i)}
			<span
				class="inline-block max-w-28 truncate rounded-full border border-hairline bg-tint px-1.5 text-meta leading-5"
			>
				{chip}
			</span>
		{/each}
		{#if cell.more > 0}<span class="text-meta text-muted">+{cell.more}</span>{/if}
	</span>
{:else if cell.kind === 'count' || cell.kind === 'fields'}
	<Popover
		label={column.label}
		width={280}
		buttonClass="inline-flex min-h-7 items-center text-support text-secondary underline decoration-border-strong underline-offset-3 hover:text-ink"
	>
		{#snippet button()}{cell.kind === 'fields' ? `{…} ${cell.text}` : cell.text}{/snippet}
		<p class="text-micro font-semibold tracking-eyebrow text-muted uppercase">{column.label}</p>
		{#if cell.kind === 'count'}
			<ol class="mt-2 flex max-h-64 flex-col gap-1.5 overflow-y-auto">
				{#each cell.items as item, i (i)}
					<li class="flex gap-2">
						<span class="w-4 shrink-0 text-muted tabular-nums">{i + 1}</span>
						<span class="min-w-0 break-words">{plainValue(item)}</span>
					</li>
				{/each}
			</ol>
		{:else}
			<dl class="mt-2 grid grid-cols-kv-sm gap-x-3 gap-y-1">
				{#each Object.entries(cell.value) as [k, v] (k)}
					<dt class="text-muted">{sentenceCase(k)}</dt>
					<dd class="min-w-0 break-words">{plainValue(v)}</dd>
				{/each}
			</dl>
		{/if}
	</Popover>
{/if}
