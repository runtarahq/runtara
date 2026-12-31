<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { can, canManageWorkspace } from '#lib/app/session.svelte.js';
	import { core, onboarding } from '#lib/api/client.js';
	import type {
		ConnectionSummary,
		GettingStarted,
		LiveEvent,
		Rollup,
		SpaceOverview,
		WorkflowSummary
	} from '#lib/api/types.js';
	import { app, addSpace, replaceSpace, scopeHref, spaceTree } from '#lib/app/app.svelte.js';
	import { withSpace } from '#lib/domain/spaces.js';
	import { num, plural } from '#lib/domain/format.js';
	import { capSection } from '#lib/domain/sections.js';
	import {
		filterSpaces,
		needsAttention,
		sortSpaces,
		type SpaceShow,
		type SpaceSort
	} from '#lib/domain/spaces.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import { openNewSpace } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Figure from '#lib/ui/Figure.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Attention from './Attention.svelte';
	import GettingStartedBox from './GettingStarted.svelte';
	import ConnectionRow from './ConnectionRow.svelte';
	import SpaceCard from './SpaceCard.svelte';
	import SpaceTableRow from './SpaceTableRow.svelte';
	import Welcome from './Welcome.svelte';
	import WorkflowRows from './WorkflowRows.svelte';

	// The top space's Overview (05): the same page fresh and busy.
	const tree = $derived(spaceTree());
	const top = $derived(tree.top);

	function upsert<T extends { id: string }>(list: T[], item: T, belongs: boolean): T[] {
		const i = list.findIndex((x) => x.id === item.id);
		if (!belongs) return i === -1 ? list : list.filter((x) => x.id !== item.id);
		if (i === -1) return [...list, item];
		const next = [...list];
		next[i] = item;
		return next;
	}

	const overview = useLive<SpaceOverview>(() => ({
		topics: [
			topics.rollup({ spaceId: top.id }),
			topics.contents({ spaceId: top.id }),
			topics.activity({ spaceId: top.id }),
			topics.decisions('me'),
			topics.decisions('team')
		],
		active: !app.noSpaces,
		load: () => core.overview({ spaceId: top.id }),
		apply: (d, e: LiveEvent) => {
			if (e.type === 'rollup.changed') {
				return e.data.rollup.scope.spaceId === top.id && !e.data.rollup.scope.cut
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
				return REFETCH;
			}
			if (e.type === 'workflow.changed') {
				return {
					...d,
					workflows: upsert(d.workflows, e.data.workflow, e.data.workflow.spaceId === top.id)
				};
			}
			if (e.type === 'workflow.deleted') {
				const workflows = d.workflows.filter((w) => w.id !== e.data.workflowId);
				const attention = d.attention.filter(
					(a) => !(a.kind === 'failure' && a.workflowId === e.data.workflowId)
				);
				return workflows.length === d.workflows.length && attention.length === d.attention.length
					? d
					: { ...d, workflows, attention };
			}
			if (e.type === 'connection.changed') {
				return {
					...d,
					connections: upsert(
						d.connections,
						e.data.connection,
						e.data.connection.spaceId === top.id
					)
				};
			}
			if (e.type === 'connection.deleted') {
				const connections = d.connections.filter((c) => c.id !== e.data.connectionId);
				return connections.length === d.connections.length ? d : { ...d, connections };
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

	let getting = $state<GettingStarted | null>(null);
	$effect(() => {
		if (app.headless) return;
		void onboarding
			.gettingStarted()
			.then((r) => (getting = r.data))
			.catch(() => undefined);
	});

	// Show, sort and view are kept in the address, so a reload or a shared link keeps them.
	const q = $derived(page.url.searchParams);
	const show = $derived<SpaceShow>(q.get('show') === 'attention' ? 'attention' : 'all');
	const sort = $derived<SpaceSort>(
		q.get('sort') === 'runs' ? 'runs' : q.get('sort') === 'name' ? 'name' : 'attention'
	);
	const view = $derived<'cards' | 'table'>(q.get('layout') === 'table' ? 'table' : 'cards');
	function setParam(key: string, value: string, fallback: string) {
		const u = new URL(page.url.href);
		if (value === fallback) u.searchParams.delete(key);
		else u.searchParams.set(key, value);
		void goto(u, { replace: true, reset: false });
	}
	/** Latest roll-ups reported by visible cards. */
	let fresh = $state<Record<string, Rollup>>({});

	const rows = $derived(
		(overview.data?.children ?? []).map((row) => ({
			...row,
			rollup: fresh[row.space.id] ?? row.rollup
		}))
	);
	const visibleRows = $derived(sortSpaces(filterSpaces(rows, show), sort));
	const attentionCount = $derived(rows.filter((r) => needsAttention(r.rollup)).length);
	const r = $derived(overview.data?.rollup);
	const hasSpaces = $derived(rows.length > 0);
	const report = (id: string) => (x: Rollup) => (fresh[id] = x);
	const topScope = $derived({ spaceId: top.id });
	const cleanWorkflows = $derived(
		overview.data
			? capSection<WorkflowSummary>(overview.data.workflows, {
					isProblem: (w) => w.needsAttention,
					activeAt: (w) => w.lastRun?.at ?? null
				})
			: null
	);
	const cleanConns = $derived(
		overview.data
			? capSection<ConnectionSummary>(overview.data.connections, {
					isProblem: (c) => c.needsAttention,
					activeAt: () => null
				})
			: null
	);
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8">
	<div class="flex flex-wrap items-start justify-between gap-6">
		<div>
			<h1 class="workspace-heading" data-testid="space-heading">{app.workspace?.name}</h1>
			{#if r}
				<p class="mt-2 text-secondary" data-testid="space-line">
					{hasSpaces
						? `${plural(r.spaces, 'space')} · ${plural(r.workflows, 'workflow')}`
						: plural(r.workflows, 'workflow')}
				</p>
			{:else if !overview.error}
				<p class="invisible mt-2 text-secondary" aria-hidden="true">&nbsp;</p>
			{/if}
			<div class="mt-4 flex gap-2">
				{#if can('workflow:create')}<Button variant="primary" href="/new" testid="new-workflow">
						New workflow
					</Button>{/if}
				{#if !app.noSpaces && can('workflow:folder_rename')}<Button
						onclick={() => openNewSpace(top.id)}
						testid="new-space"
					>
						New space
					</Button>{/if}
			</div>
		</div>
		{#if r}
			<section
				aria-label="Today, in four numbers"
				class="grid grid-cols-2 gap-x-8 gap-y-4 sm:flex sm:flex-wrap"
				data-testid="numbers"
			>
				<Figure label="Runs today" value={r.runsToday} href="/activity" testid="n-runs" />
				<!-- The runs counted, by runtara's same rule (SYN-970). -->
				<Figure
					label="Hand-offs"
					value={r.handoffsToday}
					href="/activity?handoffs=1"
					hint="Runs one space's workflows handed to another space"
					testid="n-handoffs"
				/>
				<Figure
					label="Waiting on people"
					value={r.waiting}
					tone="waiting"
					href="/waiting?everyone=1"
					hint="Questions waiting for someone to answer"
					testid="n-waiting"
				/>
				<Figure
					label={r.failing === 1 ? 'Workflow failing' : 'Workflows failing'}
					value={r.failing}
					tone="failed"
					href="/activity?show=failed"
					hint="Workflows whose last run failed"
					testid="n-failing"
				/>
			</section>
		{/if}
	</div>

	<!-- Getting started is the setup checklist: it is for whoever runs the workspace. -->
	{#if canManageWorkspace() && getting && !getting.dismissed}
		<GettingStartedBox data={getting} onchange={(g: GettingStarted) => (getting = g)} />
	{:else if !canManageWorkspace()}
		<Welcome />
	{/if}

	{#if app.noSpaces}
		<section
			class="mt-8 max-w-section rounded-container border border-hairline bg-tint p-6"
			data-testid="headless-overview"
		>
			<h2 class="text-title font-semibold tracking-subhead">Work in this workspace</h2>
			<p class="mt-2 text-support text-secondary">
				Spaces are not enabled on this server. Browse workflows, connections, and runs from Library
				and Activity.
			</p>
			<div class="mt-4 flex flex-wrap gap-2">
				<Button variant="secondary" href="/library/workflows">Library</Button>
				<Button variant="secondary" href="/activity">Activity</Button>
			</div>
		</section>
	{:else if overview.error && !overview.data}
		<LoadError what="The overview" onretry={() => void overview.refresh()} />
	{/if}
	{#if overview.data}
		{#if hasSpaces}
			<section class="mt-10" aria-labelledby="spaces-title">
				<div class="flex flex-col gap-3 sm:flex-row sm:flex-wrap sm:items-center">
					<h2 id="spaces-title" class="text-lead font-semibold sm:mr-auto">Spaces</h2>
					<div class="flex flex-wrap items-center gap-2 sm:gap-3">
						<Segmented
							label="Show"
							value={show}
							onchange={(v: string) => setParam('show', v, 'all')}
							options={[
								{ value: 'all', label: `All · ${rows.length}` },
								{ value: 'attention', label: `Needs attention · ${attentionCount}` }
							]}
						/>
						<Segmented
							label="Sort"
							value={sort}
							onchange={(v: string) => setParam('sort', v, 'attention')}
							options={[
								{ value: 'attention', label: 'Attention' },
								{ value: 'runs', label: 'Runs' },
								{ value: 'name', label: 'A–Z' }
							]}
						/>
						<Segmented
							label="View"
							value={view}
							onchange={(v: string) => setParam('layout', v, 'cards')}
							options={[
								{ value: 'cards', label: 'Cards' },
								{ value: 'table', label: 'Table' }
							]}
						/>
					</div>
				</div>
				{#if show === 'attention' && visibleRows.length === 0}
					<p class="mt-4 text-secondary" data-testid="spaces-attention-empty">
						No spaces need attention right now.
					</p>
				{:else if view === 'cards'}
					<div
						class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4"
						data-testid="space-cards"
					>
						{#each visibleRows as row (row.space.id)}
							<SpaceCard {row} onrollup={report(row.space.id)} />
						{/each}
						{#if can('workflow:folder_rename')}
							<button
								type="button"
								class="flex min-h-14 items-center justify-center rounded-container border border-dashed border-border-strong text-support text-secondary hover:text-ink sm:min-h-45"
								onclick={() => openNewSpace(top.id)}
							>
								+ New space
							</button>
						{/if}
					</div>
				{:else}
					<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
					<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
					<div
						class="mt-4 overflow-x-auto rounded-container border border-hairline"
						tabindex="0"
						role="region"
						aria-label="Spaces"
					>
						<table class="w-full min-w-215 text-support">
							<thead class="bg-tint text-left text-meta text-muted">
								<tr>
									<th class="py-2 pr-4 pl-4 font-medium">Space</th>
									<th class="pr-4 font-medium">Last 24h</th>
									<th class="pr-4 text-right font-medium">Runs</th>
									<th class="pr-4 text-right font-medium">Workflows</th>
									<th class="pr-4 font-medium">Hands work to</th>
									<th class="pr-4 font-medium">Status</th>
								</tr>
							</thead>
							<tbody>
								{#each visibleRows as row (row.space.id)}
									<SpaceTableRow {row} onrollup={report(row.space.id)} />
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
				<p class="mt-4 text-meta text-muted">
					Spaces inside a space are counted in it. Open a space to see them.
				</p>
			</section>
			{#if cleanWorkflows && cleanWorkflows.total}
				<!-- Workflows in no space count in the workspace's total, so they are shown too. -->
				<section class="mt-10" aria-labelledby="loose-title" data-testid="loose-workflows">
					<div class="flex items-baseline justify-between">
						<h2 id="loose-title" class="text-lead font-semibold">
							Not in a space · {num(cleanWorkflows.total)}
						</h2>
						{#if cleanWorkflows.hasMore}
							<a
								class="inline-flex min-h-7 items-center text-support link"
								href={scopeHref(topScope, 'library', 'workflows')}
							>
								All {num(cleanWorkflows.total)} →
							</a>
						{/if}
					</div>
					<WorkflowRows workflows={cleanWorkflows.shown} class="mt-3" />
				</section>
			{/if}
			{#if overview.data.attention.length}
				<Attention items={overview.data.attention} />
			{/if}
		{:else}
			<!-- Start clean: no Spaces section; attention, workflows and connections live directly at top level (05). -->
			{#if overview.data.attention.length}
				<Attention items={overview.data.attention} />
			{/if}
			<section class="mt-10" aria-labelledby="wf-title" data-testid="clean-workflows">
				<div class="flex items-baseline justify-between">
					<h2 id="wf-title" class="text-lead font-semibold">
						Workflows{cleanWorkflows && cleanWorkflows.total
							? ` · ${num(cleanWorkflows.total)}`
							: ''}
					</h2>
					{#if cleanWorkflows?.hasMore}
						<a
							class="inline-flex min-h-7 items-center text-support link"
							href={scopeHref(topScope, 'library', 'workflows')}
						>
							All {cleanWorkflows.total} →
						</a>
					{/if}
				</div>
				{#if cleanWorkflows && cleanWorkflows.total}
					<WorkflowRows workflows={cleanWorkflows.shown} class="mt-3" />
				{:else}
					<p class="mt-2 text-secondary">No workflows in {app.workspace?.name} yet.</p>
				{/if}
			</section>
			{#if cleanConns && cleanConns.total}
				<section class="mt-8" aria-labelledby="clean-conn-title" data-testid="clean-connections">
					<div class="flex items-baseline justify-between">
						<h2 id="clean-conn-title" class="text-lead font-semibold">
							Connections · {num(cleanConns.total)}
						</h2>
						{#if cleanConns.hasMore}
							<a
								class="inline-flex min-h-7 items-center text-support link"
								href={scopeHref(topScope, 'library', 'connections')}
							>
								All {cleanConns.total} →
							</a>
						{/if}
					</div>
					<ul class="mt-3 rounded-container border border-hairline">
						{#each cleanConns.shown as c (c.id)}
							<ConnectionRow connection={c} connectSpace={top.id} />
						{/each}
					</ul>
				</section>
			{/if}
		{/if}
	{/if}
</div>
