<script lang="ts">
	import { core } from '#lib/api/client.js';
	import type { LiveEvent, Rollup, SpaceOverview, SpaceRow } from '#lib/api/types.js';
	import { addSpace, replaceSpace, spaceHref } from '#lib/app/app.svelte.js';
	import { plural } from '#lib/domain/format.js';
	import { withSpace } from '#lib/domain/spaces.js';
	import { topics } from '#lib/domain/topics.js';
	import { observeVisible, REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import Monogram from '#lib/ui/Monogram.svelte';
	import RunChart from '#lib/ui/RunChart.svelte';
	import Status from '#lib/ui/Status.svelte';

	// A row under SPACES (06): chevron expands in place; the name opens the sub-space.
	let { row }: { row: SpaceRow } = $props();
	let visible = $state(false);
	const spaceId = $derived(row.space.id);
	let open = $state(false);

	function upsertItem<T extends { id: string }>(list: T[], item: T): T[] {
		const i = list.findIndex((x) => x.id === item.id);
		if (i === -1) return [...list, item];
		const next = [...list];
		next[i] = item;
		return next;
	}

	const live = useLive<Rollup>(() => ({
		topics: [topics.rollup({ spaceId })],
		active: visible,
		load: async () => {
			const r = await core.rollup({ spaceId });
			return { data: r.data.self, cursor: r.cursor };
		},
		apply: (d, e) => (e.type === 'rollup.changed' ? e.data.rollup : d)
	}));

	const insideLive = useLive<SpaceOverview>(() => ({
		topics: [topics.contentsDeep({ spaceId }), topics.rollup({ spaceId })],
		active: open,
		load: () => core.overview({ spaceId }),
		apply: (d, e: LiveEvent) => {
			switch (e.type) {
				case 'workflow.changed':
					return e.data.workflow.spaceId === spaceId
						? { ...d, workflows: upsertItem(d.workflows, e.data.workflow) }
						: REFETCH;
				case 'workflow.deleted': {
					const workflows = d.workflows.filter((w) => w.id !== e.data.workflowId);
					return workflows.length === d.workflows.length ? d : { ...d, workflows };
				}
				case 'space.changed':
					replaceSpace(e.data.space);
					return withSpace(d, e.data.space);
				case 'space.created':
					addSpace(e.data.space);
					return REFETCH;
				default:
					return d;
			}
		}
	}));

	const r = $derived(live.data ?? row.rollup);
	const inside = $derived(insideLive.data);
	const contents = $derived(contentsLine(r));
	const kindClass = 'w-18 shrink-0 text-2xs font-semibold tracking-wider text-muted';
	const statusClass = 'shrink-0 whitespace-nowrap sm:w-52.5';

	function toggle() {
		open = !open;
	}

	function contentsLine(x: Rollup) {
		const parts: string[] = [];
		if (x.spaces) parts.push(`${x.spaces} ${x.spaces === 1 ? 'space' : 'spaces'}`);
		parts.push(`${x.workflows} ${x.workflows === 1 ? 'workflow' : 'workflows'}`);
		return parts.join(' · ');
	}
</script>

<li
	class="border-t border-row first:border-t-0"
	data-testid="subspace-row"
	data-space={row.space.name}
	{@attach observeVisible((v) => (visible = v))}
>
	<div class="flex items-center gap-4 px-4 py-2.5 text-support">
		<button
			type="button"
			class="inline-flex size-7 items-center justify-center rounded-control text-secondary hover:bg-row-2 hover:text-ink"
			aria-expanded={open}
			aria-label="{open ? 'Collapse' : 'Expand'} {row.space.name}"
			onclick={toggle}
		>
			<span class="transition-transform {open ? 'rotate-90' : ''}" aria-hidden="true">›</span>
		</button>
		<a
			href={spaceHref(row.space.id)}
			class="flex min-h-7 min-w-0 flex-1 items-center gap-2 font-medium hover:underline sm:max-w-80 sm:min-w-45 sm:flex-initial"
			title={row.space.name}
		>
			<!-- 24 px keeps the same two letters the space has on its own page. -->
			<Monogram name={row.space.name} icon={row.space.icon} size={24} />
			<span class="truncate">{row.space.name}</span>
		</a>
		<span class="hidden min-w-0 flex-1 truncate text-muted md:block">{contents}</span>
		<span class="hidden sm:block"><RunChart series={r.series24h} width={96} height={20} /></span>
		<span class="hidden w-20 shrink-0 text-right sm:block" data-testid="subspace-runs">
			{plural(r.runsToday, 'run')}
		</span>
		<span class="shrink-0 whitespace-nowrap sm:w-52.5">
			<Status tone={r.status.tone} text={r.status.text} />
		</span>
	</div>
	{#if open && inside}
		<!-- Lined up with the row above: kinds under the name, statuses under its status (06). -->
		<ul class="mr-4 mb-2 ml-7 border-l border-row pl-6.75 text-support" data-testid="expanded">
			{#each inside.children as c (c.space.id)}
				<li class="flex items-center gap-4 py-1">
					<span class={kindClass}>SPACE</span>
					<a
						class="flex min-h-7 min-w-0 flex-1 items-center gap-2 hover:underline"
						href={spaceHref(c.space.id)}
					>
						<Monogram name={c.space.name} icon={c.space.icon} size={24} />
						<span class="truncate">{c.space.name}</span>
					</a>
					<span class={statusClass}>
						<Status tone={c.rollup.status.tone} text={c.rollup.status.text} />
					</span>
				</li>
			{/each}
			{#each inside.workflows as w (w.id)}
				<li class="flex items-center gap-4 py-1">
					<span class={kindClass}>WORKFLOW</span>
					<a
						class="inline-flex min-h-7 min-w-0 flex-1 items-center truncate hover:underline"
						href="/workflows/{w.id}"
					>
						{w.name}
					</a>{#if w.latestFailedRunId}<a
							class="ml-2 text-meta font-normal whitespace-nowrap text-failed-text hover:underline"
							href="/runs/{w.latestFailedRunId}"
							data-testid="failed-run-link"
						>
							See the failed run
						</a>{/if}
					<span class={statusClass}><Status tone={w.status.tone} text={w.status.text} /></span>
				</li>
			{/each}
			{#if !inside.children.length && !inside.workflows.length}
				<li class="py-1 text-muted">Nothing in {row.space.name} yet.</li>
			{/if}
		</ul>
	{/if}
</li>
