<script lang="ts">
	import { goto } from '$app/navigation';
	import { core } from '#lib/api/client.js';
	import type { Rollup, SpaceRow } from '#lib/api/types.js';
	import { spaceHref } from '#lib/app/app.svelte.js';
	import { num } from '#lib/domain/format.js';
	import { handsWorkTo } from '#lib/domain/spaces.js';
	import { topics } from '#lib/domain/topics.js';
	import { observeVisible, useLive } from '#lib/live/use-live.svelte.js';
	import Monogram from '#lib/ui/Monogram.svelte';
	import RunChart from '#lib/ui/RunChart.svelte';
	import Status from '#lib/ui/Status.svelte';

	// One row of the spaces table (05): same data as the card, live while visible.
	let { row, onrollup }: { row: SpaceRow; onrollup: (r: Rollup) => void } = $props();
	let visible = $state(false);
	// The id, not the row: a fresh row object for the same space keeps the subscription.
	const spaceId = $derived(row.space.id);

	const live = useLive<Rollup>(() => ({
		topics: [topics.rollup({ spaceId })],
		active: visible,
		load: async () => {
			const r = await core.rollup({ spaceId });
			return { data: r.data.self, cursor: r.cursor };
		},
		apply: (d, e) => (e.type === 'rollup.changed' ? e.data.rollup : d)
	}));
	const r = $derived(live.data ?? row.rollup);
	$effect(() => {
		if (live.data) onrollup(live.data);
	});
	const hands = $derived(handsWorkTo(r));

	function onRowClick(e: MouseEvent) {
		if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
		if ((e.target as HTMLElement | null)?.closest('a, button, input, select, textarea')) return;
		if (window.getSelection()?.toString()) return;
		void goto(spaceHref(row.space.id));
	}
</script>

<tr
	class="cursor-pointer border-t border-row hover:bg-tint"
	data-testid="space-row"
	data-space={row.space.name}
	onclick={onRowClick}
	{@attach observeVisible((v) => (visible = v))}
>
	<td class="py-2.5 pr-4 pl-4">
		<a href={spaceHref(row.space.id)} class="flex items-center gap-2.5">
			<Monogram name={row.space.name} icon={row.space.icon} size={28} />
			<span class="min-w-0">
				<span class="block font-medium">{row.space.name}</span>
				{#if row.subSpaceNames.length}<span class="block truncate text-meta text-muted">
						{row.subSpaceNames.join(', ')}
					</span>{/if}
			</span>
		</a>
	</td>
	<td class="pr-4"><RunChart series={r.series24h} width={96} height={20} /></td>
	<td class="pr-4 text-right">{num(r.runsToday)}</td>
	<td class="pr-4 text-right">{num(r.workflows)}</td>
	<td class="pr-4 whitespace-nowrap text-secondary">
		{#if hands}
			<!-- The runs it handed on today (SYN-970). -->
			<a
				class="hover:text-ink hover:underline"
				href="{spaceHref(row.space.id, 'activity')}?handoffs=1"
				data-testid="space-handoffs"
			>
				{hands}
			</a>
		{:else}
			—
		{/if}
	</td>
	<td class="pr-4"><Status tone={r.status.tone} text={r.status.text} /></td>
</tr>
