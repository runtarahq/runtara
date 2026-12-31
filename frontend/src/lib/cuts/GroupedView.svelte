<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { core } from '#lib/api/client.js';
	import type { GroupsResponse, Id, LiveEvent, SpaceOverview } from '#lib/api/types.js';
	import {
		addSpace,
		app,
		reloadSpaces,
		replaceSpace,
		spaceHref,
		spaceTree
	} from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { flattenGroups, groupFootnote } from '#lib/domain/cuts.js';
	import { num, plural } from '#lib/domain/format.js';
	import { withSpace } from '#lib/domain/spaces.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import { openNewSpace } from '#lib/shell/shell.svelte.js';
	import Attention from '#lib/space/Attention.svelte';
	import Button from '#lib/ui/Button.svelte';
	import IconPicker from '#lib/ui/IconPicker.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Monogram from '#lib/ui/Monogram.svelte';
	import GroupRowItem from './GroupRowItem.svelte';

	// Grouped by the other dimension (07). At the top level the person picks the dimension.
	let { spaceId }: { spaceId: Id } = $props();
	const tree = $derived(spaceTree());
	const space = $derived(tree.get(spaceId)!);
	const isTop = $derived(spaceId === tree.top.id);
	const choices = $derived(
		isTop ? tree.dimensions : [tree.otherDimension(spaceId)!].filter(Boolean)
	);
	// The chosen dimension is in the address (`by=<key>`), so a reload or a shared link keeps it.
	const by = $derived<Id>(
		choices.find((d) => d.key === page.url.searchParams.get('by'))?.id ??
			(choices.find((d) => d.position === 1) ?? choices[0])?.id ??
			''
	);
	function groupBy(id: Id) {
		const key = choices.find((d) => d.id === id)?.key;
		if (!key) return;
		const u = new URL(page.url.href);
		u.searchParams.set('by', key);
		void goto(u, { replace: true, reset: false });
	}
	const dim = $derived(tree.dimension(by));

	const overview = useLive<SpaceOverview>(() => ({
		topics: [
			topics.rollup({ spaceId }),
			topics.contents({ spaceId }),
			topics.activity({ spaceId }),
			topics.decisions('me'),
			topics.decisions('team')
		],
		load: () => core.overview({ spaceId }),
		apply: (d, e: LiveEvent) => {
			if (e.type === 'rollup.changed') {
				return e.data.rollup.scope.spaceId === spaceId && !e.data.rollup.scope.cut
					? { ...d, rollup: e.data.rollup }
					: d;
			}
			if (e.type === 'space.changed') {
				replaceSpace(e.data.space);
				return withSpace(d, e.data.space);
			}
			if (e.type === 'space.created') {
				addSpace(e.data.space);
				return REFETCH;
			}
			if (e.type === 'space.deleted') {
				if (e.data.spaceId === spaceId) {
					const to = e.data.parentId;
					void reloadSpaces().then(() => goto(spaceHref(to), { replaceState: true }));
					return d;
				}
				void reloadSpaces();
				return REFETCH;
			}
			if (e.type === 'decision.answered' || e.type === 'decision.closed') {
				const next = d.attention.filter(
					(a) => !(a.kind === 'decision' && a.decisionId === e.data.decision.id)
				);
				return next.length === d.attention.length ? d : { ...d, attention: next };
			}
			if (e.type === 'decision.created') return REFETCH;
			if (e.type === 'run.started' || e.type === 'run.changed') {
				const r = e.data.run;
				if (
					r.status === 'failed' ||
					r.status === 'suspended' ||
					d.attention.some((a) => a.kind === 'failure' && a.workflowId === r.workflowId) ||
					d.attention.some((a) => a.kind === 'decision')
				)
					return REFETCH;
			}
			return d;
		}
	}));

	const groups = useLive<GroupsResponse>(() => {
		const b = by;
		return {
			topics: [topics.contents({ spaceId })],
			load: () => core.groups(spaceId, b),
			apply: (d, e) =>
				e.type === 'space.created' || e.type === 'space.deleted' || e.type === 'space.changed'
					? REFETCH
					: d
		};
	});
	const flat = $derived(groups.data ? flattenGroups(groups.data.rows) : []);

	const r = $derived(overview.data?.rollup);
	const headerLine = $derived.by(() => {
		if (!r) return '';
		if (isTop) {
			return r.spaces > 0
				? `${plural(r.spaces, 'space')} · ${plural(r.workflows, 'workflow')}`
				: plural(r.workflows, 'workflow');
		}
		const parts: string[] = [];
		if (r.spaces) parts.push(`${r.spaces} ${r.spaces === 1 ? 'space' : 'spaces'}`);
		parts.push(`${num(r.workflows)} ${r.workflows === 1 ? 'workflow' : 'workflows'}`);
		parts.push(`${num(r.runsToday)} ${r.runsToday === 1 ? 'run' : 'runs'} today`);
		return parts.join(' · ');
	});

	async function setIcon(icon: string | null) {
		const before = space;
		replaceSpace({ ...space, icon });
		try {
			const { data } = await core.updateSpace(space.id, { icon });
			replaceSpace(data);
		} catch {
			replaceSpace(before);
			notify({ tone: 'error', title: 'The icon was not changed', text: 'Try again in a moment.' });
		}
	}
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8">
	<div class="flex flex-wrap items-start justify-between gap-6">
		<!-- The same header as the sub-spaces view (05/06): mark, name, summary line. -->
		<div class="min-w-0">
			<div class="flex min-w-0 items-center gap-3">
				{#if !isTop}
					{#if can('workflow:folder_rename')}
						<IconPicker name={space.name} icon={space.icon} size={40} onpick={setIcon} />
					{:else}
						<Monogram name={space.name} icon={space.icon} size={40} />
					{/if}
				{/if}
				<h1 class="min-w-0 workspace-heading" data-testid="space-heading">
					{isTop ? (app.workspace?.name ?? space.name) : space.name}
				</h1>
			</div>
			{#if headerLine}
				<p class="mt-2 text-secondary" data-testid="space-line">{headerLine}</p>
			{/if}
		</div>
		<div class="flex flex-wrap items-center gap-3">
			{#if isTop}
				<Segmented
					label="Group by"
					value={by}
					options={[
						{ value: 'overview', label: 'Overview' },
						...choices.map((d) => ({ value: d.id, label: `Grouped by ${d.name}` }))
					]}
					onchange={(v: string) => {
						if (v === 'overview') void goto('/');
						else groupBy(v);
					}}
				/>
			{:else if dim}
				<Segmented
					label="Group"
					value="grouped"
					options={[
						{ value: 'grouped', label: `Grouped by ${dim.name}` },
						{ value: 'sub', label: 'Sub-spaces' }
					]}
					onchange={(v) => v === 'sub' && goto(spaceHref(spaceId))}
				/>
			{/if}
			{#if can('workflow:folder_rename')}
				<Button onclick={() => openNewSpace(spaceId)} testid="new-space">
					{isTop ? 'New space' : `New space inside ${space.name}`}
				</Button>
			{/if}
			{#if can('workflow:create')}
				<Button
					variant="primary"
					href={isTop ? '/new' : `/new?space=${spaceId}`}
					testid="new-workflow"
				>
					New workflow
				</Button>
			{/if}
		</div>
	</div>

	{#if overview.data?.attention.length}
		<Attention items={overview.data.attention} />
	{/if}

	{#if groups.error && !groups.data}
		<LoadError what="This view" onretry={() => void groups.refresh()} />
	{/if}
	{#if groups.data && dim}
		<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div
			class="mt-6 overflow-x-auto rounded-container border border-hairline"
			tabindex="0"
			role="region"
			aria-label="Grouped by {dim.name}"
		>
			<table class="w-full min-w-190 text-support" data-testid="group-table">
				<thead class="bg-tint text-left text-meta text-muted">
					<tr>
						<th class="py-2 pl-4 font-medium">{dim.name}</th>
						<th class="font-medium">Last 24h</th>
						<th class="pr-4 text-right font-medium">Runs</th>
						<th class="pr-4 text-right font-medium">Workflows</th>
						<th class="font-medium">Status</th>
						<th></th>
					</tr>
				</thead>
				<tbody>
					{#each flat as { row, depth } (row.value?.id ?? 'none')}
						<GroupRowItem {row} {depth} {spaceId} />
					{/each}
				</tbody>
			</table>
		</div>
		<p class="mt-4 text-meta text-muted" data-testid="group-footnote">
			{groupFootnote(groups.data.rows, dim.noun, dim.noneLabel)}
		</p>
	{/if}
</div>
