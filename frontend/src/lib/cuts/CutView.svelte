<script lang="ts">
	import { can } from '#lib/app/session.svelte.js';
	import { core } from '#lib/api/client.js';
	import type { LiveEvent, Scope, SpaceOverview, WorkflowSummary } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { cutLine, groupBySubSpace } from '#lib/domain/cuts.js';
	import { ago } from '#lib/domain/format.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import Attention from '#lib/space/Attention.svelte';
	import ConnectionRow from '#lib/space/ConnectionRow.svelte';
	import AddToCutDialog from './AddToCutDialog.svelte';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Monogram from '#lib/ui/Monogram.svelte';
	import Status from '#lib/ui/Status.svelte';

	// Narrowed to one value (07): the things carrying both tags.
	let { scope }: { scope: Scope } = $props();
	const tree = $derived(spaceTree());
	const space = $derived(tree.get(scope.spaceId)!);
	const value = $derived(tree.get(scope.cut!)!);

	const overview = useLive<SpaceOverview>(() => ({
		topics: [
			topics.rollup(scope),
			topics.contentsDeep(scope),
			topics.activity(scope),
			topics.decisions('me'),
			topics.decisions('team')
		],
		load: () => core.overview(scope),
		apply: (d, e: LiveEvent) => {
			if (e.type === 'rollup.changed') {
				return e.data.rollup.scope.spaceId === scope.spaceId &&
					e.data.rollup.scope.cut === scope.cut
					? { ...d, rollup: e.data.rollup }
					: d;
			}
			if (e.type === 'workflow.changed') {
				const i = d.workflows.findIndex((w) => w.id === e.data.workflow.id);
				if (i === -1) return REFETCH;
				const workflows = [...d.workflows];
				workflows[i] = e.data.workflow;
				return { ...d, workflows };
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
				const i = d.connections.findIndex((c) => c.id === e.data.connection.id);
				if (i === -1) return REFETCH;
				const connections = [...d.connections];
				connections[i] = e.data.connection;
				return { ...d, connections };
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
	const d = $derived(overview.data);
	// Long lists are grouped by the space's own sub-spaces (07).
	const groups = $derived(d ? groupBySubSpace(d.workflows) : null);
	let adding = $state(false);
	const tagNames = (ids: string[]) =>
		ids
			.map((id) => tree.get(id)?.name)
			.filter(Boolean)
			.join(', ');
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8">
	<div class="flex min-w-0 items-center gap-3">
		<Monogram name={space.name} icon={space.icon} size={40} />
		<h1 class="min-w-0 workspace-heading" data-testid="space-heading">
			{space.name} · {value.name}
		</h1>
	</div>
	{#if overview.error && !overview.data}
		<LoadError what="This view" onretry={() => void overview.refresh()} />
	{/if}
	{#if d}
		<p class="mt-2 text-secondary" data-testid="cut-line">
			{cutLine(space.name, value.name, d.rollup.workflows, d.rollup.runsToday)}
		</p>
		{#if d.attention.length}
			<Attention items={d.attention} />
		{/if}
		{#if !d.workflows.length && !d.connections.length}
			<p class="mt-8 text-secondary" data-testid="cut-empty">
				Nothing is tagged both {space.name} and {value.name} yet.
			</p>
		{/if}
		{#if d.workflows.length}
			<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				class="mt-6 overflow-x-auto rounded-container border border-hairline"
				tabindex="0"
				role="region"
				aria-label="Workflows tagged {space.name} and {value.name}"
			>
				<table class="w-full min-w-225 text-support" data-testid="cut-table">
					<thead class="bg-tint text-left text-meta text-muted">
						<tr>
							<th class="py-2 pl-4 font-medium">Name</th>
							<th class="font-medium">Lives in</th>
							<th class="font-medium">Starts</th>
							<th class="font-medium">Tags</th>
							<th class="font-medium">Last run</th>
							<th class="pr-4 font-medium">Status</th>
						</tr>
					</thead>
					{#snippet row(w: WorkflowSummary)}
						<tr
							class="border-t border-row align-top sm:align-middle"
							data-testid="cut-row"
							data-name={w.name}
						>
							<td class="py-2.5 pr-4 pl-4 font-medium">
								<a
									class="inline-flex min-h-7 items-center hover:underline"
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
								<!-- On phones the status column is off to the side: say it under the name. -->
								<div class="mt-0.5 font-normal sm:hidden" aria-hidden="true">
									<Status tone={w.status.tone} text={w.status.text} />
								</div>
							</td>
							<td class="pr-4 text-secondary">{w.spacePath || space.name}</td>
							<td class="pr-4 text-secondary">{w.start?.label ?? '—'}</td>
							<td class="pr-4 text-secondary">{tagNames(w.tags)}</td>
							<td class="pr-4 text-secondary">{w.lastRun ? ago(w.lastRun.at) : 'Never'}</td>
							<td class="pr-4"><Status tone={w.status.tone} text={w.status.text} /></td>
						</tr>
					{/snippet}
					{#if groups}
						{#each groups as g (g.key)}
							<tbody data-testid="cut-group" data-group={g.key || space.name}>
								<tr class="border-t border-hairline bg-tint">
									<th
										colspan="6"
										class="py-1.5 pl-4 text-left text-meta font-medium text-secondary"
									>
										{g.key ? g.key : `Directly in ${space.name}`} · {g.items.length}
									</th>
								</tr>
								{#each g.items as w (w.id)}{@render row(w)}{/each}
							</tbody>
						{/each}
					{:else}
						<tbody>
							{#each d.workflows as w (w.id)}{@render row(w)}{/each}
						</tbody>
					{/if}
				</table>
			</div>
		{/if}
		{#if d.connections.length}
			<section class="mt-8" aria-labelledby="cut-conn" data-testid="cut-connections">
				<h2 id="cut-conn" class="text-micro font-semibold tracking-eyebrow text-muted">
					CONNECTIONS · {d.connections.length}
				</h2>
				<ul class="mt-2 rounded-container border border-hairline">
					{#each d.connections as c (c.id)}
						<ConnectionRow
							connection={c}
							where={c.spacePath || space.name}
							connectSpace={scope.spaceId}
						/>
					{/each}
				</ul>
			</section>
		{/if}
		{#if can('workflow:update') || can('workflow:create')}
			<div
				class="mt-6 flex flex-wrap items-center gap-x-4 gap-y-2 rounded-container border border-hairline bg-tint px-4 py-3 text-support"
			>
				<p class="min-w-0 basis-full sm:flex-1 sm:basis-auto">
					Anything you create here is tagged {space.name} and {value.name} — it shows up in both.
				</p>
				{#if can('workflow:update')}
					<Button onclick={() => (adding = true)} testid="add-existing">
						Add existing workflows…
					</Button>
				{/if}
				{#if can('workflow:create')}
					<Button variant="primary" href="/new?space={scope.spaceId}&cut={scope.cut}">
						New workflow here
					</Button>
				{/if}
			</div>
		{/if}
	{/if}
</div>

{#if adding}
	<AddToCutDialog {scope} onclose={() => (adding = false)} ondone={() => void overview.refresh()} />
{/if}
