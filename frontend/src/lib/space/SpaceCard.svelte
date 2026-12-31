<script lang="ts">
	import { core } from '#lib/api/client.js';
	import type { Rollup, SpaceRow } from '#lib/api/types.js';
	import { spaceHref } from '#lib/app/app.svelte.js';
	import { num, plural } from '#lib/domain/format.js';
	import { topics } from '#lib/domain/topics.js';
	import { observeVisible, useLive } from '#lib/live/use-live.svelte.js';
	import Monogram from '#lib/ui/Monogram.svelte';
	import RunChart from '#lib/ui/RunChart.svelte';
	import Status from '#lib/ui/Status.svelte';

	// One space card (05). It holds its roll-up subscription only while visible.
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
</script>

<a
	href={spaceHref(row.space.id)}
	class="flex flex-col rounded-container border border-hairline bg-white p-4 hover:border-border-strong"
	data-testid="space-card"
	data-space={row.space.name}
	{@attach observeVisible((v) => (visible = v))}
>
	<div class="flex items-center gap-2.5">
		<Monogram name={row.space.name} icon={row.space.icon} />
		<span class="truncate font-semibold">{row.space.name}</span>
	</div>
	<div class="mt-4"><RunChart series={r.series24h} width={220} height={30} /></div>
	<div class="mt-3 text-support" data-testid="card-counts">
		<span data-testid="card-runs">{num(r.runsToday)}</span>
		{r.runsToday === 1 ? 'run' : 'runs'} · {plural(r.workflows, 'workflow')}
	</div>
	<div class="mt-0.5 min-h-4.5 truncate text-meta text-muted">
		{row.subSpaceNames.join(', ')}
	</div>
	<div class="mt-3 border-t border-row pt-2.5 text-support" data-testid="card-status">
		<Status tone={r.status.tone} text={r.status.text} />
	</div>
</a>
