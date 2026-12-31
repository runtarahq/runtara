<script lang="ts">
	import { goto } from '$app/navigation';
	import { core } from '#lib/api/client.js';
	import type { GroupRow, Id, Rollup } from '#lib/api/types.js';
	import { spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { num } from '#lib/domain/format.js';
	import { topics } from '#lib/domain/topics.js';
	import { observeVisible, useLive } from '#lib/live/use-live.svelte.js';
	import RunChart from '#lib/ui/RunChart.svelte';
	import Status from '#lib/ui/Status.svelte';

	// One row of a grouped view (07), live while visible.
	let { row, depth, spaceId }: { row: GroupRow; depth: number; spaceId: Id } = $props();
	let visible = $state(false);
	const isTop = $derived(spaceId === spaceTree().top.id);
	const live = useLive<Rollup>(() => ({
		topics: [topics.rollup(row.rollup.scope)],
		active: visible && !!row.value,
		load: async () => {
			const r = await core.rollup(row.rollup.scope);
			return { data: r.data.self, cursor: r.cursor };
		},
		apply: (d, e) => (e.type === 'rollup.changed' ? e.data.rollup : d)
	}));
	const r = $derived(live.data ?? row.rollup);
	const href = $derived(
		row.value
			? isTop
				? spaceHref(row.value.id)
				: spaceHref(spaceId, 'overview', row.value.id)
			: null
	);

	function onRowClick(e: MouseEvent) {
		if (!href || e.defaultPrevented || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
		if ((e.target as HTMLElement | null)?.closest('a, button, input, select, textarea')) return;
		if (window.getSelection()?.toString()) return;
		void goto(href);
	}
</script>

<tr
	class="border-t border-row align-top sm:align-middle {href ? 'cursor-pointer hover:bg-tint' : ''}"
	data-testid="group-row"
	data-label={row.label}
	onclick={onRowClick}
	{@attach observeVisible((v) => (visible = v))}
>
	<td class="py-2.5 pr-4 pl-depth" style:--depth-indent="{16 + depth * 20}px">
		{#if href}<a {href} class="inline-flex min-h-7 items-center font-medium hover:underline">
				{row.label}
			</a>{:else}<span class="font-medium">
				{row.label}
			</span>{/if}
		{#if row.note}<span class="ml-2 text-muted">({row.note})</span>{/if}
		<!-- On phones the status column is off to the side: say it under the label. -->
		<div class="mt-0.5 sm:hidden" aria-hidden="true">
			{#if r.workflows}<Status tone={r.status.tone} text={r.status.text} />{:else}<Status
					tone="muted"
					text="Nothing yet"
				/>{/if}
		</div>
	</td>
	<td class="pr-4"><RunChart series={r.series24h} width={96} height={20} /></td>
	<td class="pr-4 text-right">{r.workflows ? num(r.runsToday) : '—'}</td>
	<td class="pr-4 text-right">{r.workflows ? num(r.workflows) : '—'}</td>
	<td class="pr-4">
		{#if r.workflows}<Status tone={r.status.tone} text={r.status.text} />{:else}<Status
				tone="muted"
				text="Nothing yet"
			/>{/if}
	</td>
	<td class="pr-4 text-muted">{href ? '›' : ''}</td>
</tr>
