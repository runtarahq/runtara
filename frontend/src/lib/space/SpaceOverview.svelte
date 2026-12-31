<script lang="ts">
	import { can, canManageWorkspace, session } from '#lib/app/session.svelte.js';
	import { goto } from '$app/navigation';
	import { core } from '#lib/api/client.js';
	import type {
		ConnectionSummary,
		Id,
		LiveEvent,
		SpaceOverview,
		WorkflowSummary
	} from '#lib/api/types.js';
	import {
		addSpace,
		reloadSpaces,
		replaceSpace,
		scopeHref,
		spaceHref,
		spaceTree
	} from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import Welcome from './Welcome.svelte';
	import { withSpace } from '#lib/domain/spaces.js';
	import { num } from '#lib/domain/format.js';
	import { capSection } from '#lib/domain/sections.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import { openNewSpace } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import IconPicker from '#lib/ui/IconPicker.svelte';
	import Monogram from '#lib/ui/Monogram.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Switch from '#lib/ui/Switch.svelte';
	import Attention from './Attention.svelte';
	import SpaceActions from './SpaceActions.svelte';
	import EverythingInside from './EverythingInside.svelte';
	import ConnectionRow from './ConnectionRow.svelte';
	import SpaceRowItem from './SpaceRowItem.svelte';
	import WorkflowRows from './WorkflowRows.svelte';
	import AddToCutDialog from '#lib/cuts/AddToCutDialog.svelte';

	// Inside a space (06): what lives here vs below.
	let { spaceId }: { spaceId: Id } = $props();
	const tree = $derived(spaceTree());
	const space = $derived(tree.get(spaceId)!);
	// A space of the second dimension (a region): what is in it lives elsewhere and is tagged.
	const isSecondary = $derived(
		!!space.dimensionId && space.dimensionId !== tree.firstDimension()?.id
	);
	let adding = $state(false);
	const scope = $derived({ spaceId });
	const other = $derived(tree.otherDimension(spaceId));
	let everything = $state(false);

	function upsert<T extends { id: Id }>(list: T[], item: T, belongs: boolean): T[] {
		const i = list.findIndex((x) => x.id === item.id);
		if (!belongs) return i === -1 ? list : list.filter((x) => x.id !== item.id);
		if (i === -1) return [...list, item];
		const next = [...list];
		next[i] = item;
		return next;
	}

	const overview = useLive<SpaceOverview>(() => ({
		topics: [
			topics.rollup(scope),
			topics.contents(scope),
			topics.activity(scope),
			topics.decisions('me'),
			topics.decisions('team')
		],
		load: () => core.overview(scope),
		apply: (d, e: LiveEvent) => {
			switch (e.type) {
				case 'rollup.changed':
					return e.data.rollup.scope.spaceId === spaceId && !e.data.rollup.scope.cut
						? { ...d, rollup: e.data.rollup }
						: d;
				case 'workflow.changed':
					return {
						...d,
						workflows: upsert(d.workflows, e.data.workflow, e.data.workflow.spaceId === spaceId)
					};
				case 'workflow.deleted': {
					const workflows = d.workflows.filter((w) => w.id !== e.data.workflowId);
					const attention = d.attention.filter(
						(a) => !(a.kind === 'failure' && a.workflowId === e.data.workflowId)
					);
					return workflows.length === d.workflows.length && attention.length === d.attention.length
						? d
						: { ...d, workflows, attention };
				}
				case 'connection.changed':
					return {
						...d,
						connections: upsert(
							d.connections,
							e.data.connection,
							e.data.connection.spaceId === spaceId
						)
					};
				case 'connection.deleted': {
					const connections = d.connections.filter((c) => c.id !== e.data.connectionId);
					return connections.length === d.connections.length ? d : { ...d, connections };
				}
				case 'space.created':
					addSpace(e.data.space);
					return REFETCH;
				case 'space.changed': {
					// A rename or a move changes paths and addresses below it too: reload them all.
					const before = tree.get(e.data.space.id);
					if (
						before &&
						(before.name !== e.data.space.name || before.parentId !== e.data.space.parentId)
					) {
						void reloadSpaces();
						return REFETCH;
					}
					replaceSpace(e.data.space);
					return withSpace(d, e.data.space);
				}
				case 'space.deleted':
					// This space was removed (here or elsewhere): go to where its things went.
					if (e.data.spaceId === spaceId) {
						const to = e.data.parentId;
						void reloadSpaces().then(() => goto(spaceHref(to), { replaceState: true }));
						return d;
					}
					void reloadSpaces();
					return REFETCH;
				case 'decision.answered':
				case 'decision.closed': {
					const next = d.attention.filter(
						(a) => !(a.kind === 'decision' && a.decisionId === e.data.decision.id)
					);
					return next.length === d.attention.length ? d : { ...d, attention: next };
				}
				case 'decision.created':
					return tree.within(e.data.decision.spaceId, spaceId) ? REFETCH : d;
				case 'run.started':
				case 'run.changed':
					// The Needs attention block follows failures and decisions.
					return e.data.run.status === 'failed' ||
						e.data.run.status === 'suspended' ||
						needsRecheck(d, e.data.run)
						? REFETCH
						: d;
				default:
					return d;
			}
		}
	}));

	function needsRecheck(d: SpaceOverview, run: { workflowId: Id; status: string }) {
		if (d.attention.some((a) => a.kind === 'failure' && a.workflowId === run.workflowId))
			return true;
		if (run.status !== 'suspended' && d.attention.some((a) => a.kind === 'decision')) return true;
		return false;
	}

	const d = $derived(overview.data);
	const r = $derived(d?.rollup);
	const isEmpty = $derived(
		!!d &&
			!d.children.length &&
			!d.workflows.length &&
			!d.connections.length &&
			d.rollup.workflows === 0 &&
			d.rollup.connections === 0
	);
	const wf = $derived(
		d
			? capSection<WorkflowSummary>(d.workflows, {
					isProblem: (w) => w.needsAttention,
					activeAt: (w) => w.lastRun?.at ?? null
				})
			: null
	);
	const conns = $derived(
		d
			? capSection<ConnectionSummary>(d.connections, {
					isProblem: (c) => c.needsAttention,
					activeAt: () => null
				})
			: null
	);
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

	const headerLine = $derived.by(() => {
		if (!r) return '';
		const parts: string[] = [];
		if (r.spaces) parts.push(`${r.spaces} ${r.spaces === 1 ? 'space' : 'spaces'}`);
		parts.push(`${num(r.workflows)} ${r.workflows === 1 ? 'workflow' : 'workflows'}`);
		parts.push(`${num(r.runsToday)} ${r.runsToday === 1 ? 'run' : 'runs'} today`);
		return parts.join(' · ');
	});
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8">
	<div class="flex flex-wrap items-start justify-between gap-6">
		<div class="min-w-0">
			<div class="flex items-center gap-3">
				{#if can('workflow:folder_rename')}
					<IconPicker name={space.name} icon={space.icon} size={40} onpick={setIcon} />
				{:else}
					<Monogram name={space.name} icon={space.icon} size={40} />
				{/if}
				<h1 class="min-w-0 workspace-heading" data-testid="space-heading">{space.name}</h1>
			</div>
			<p class="mt-2 text-secondary" data-testid="space-line">{headerLine}</p>
		</div>
		<div class="flex flex-wrap items-center gap-3">
			{#if other && !isEmpty}
				<Segmented
					label="Group"
					value="sub"
					options={[
						{ value: 'grouped', label: `Grouped by ${other.name}` },
						{ value: 'sub', label: 'Sub-spaces' }
					]}
					onchange={(v) => v === 'grouped' && goto(`${spaceHref(spaceId)}?view=grouped`)}
				/>
			{/if}
			{#if !isEmpty}<Switch label="Everything inside" bind:checked={everything} />{/if}
			{#if can('workflow:folder_rename')}
				<Button onclick={() => openNewSpace(spaceId)} testid="new-space">
					New space inside {space.name}
				</Button>
			{/if}
			<!-- An empty space offers it once, in its empty state below. -->
			{#if !isEmpty && isSecondary && can('workflow:update')}
				<Button onclick={() => (adding = true)} testid="add-existing">
					Add existing workflows…
				</Button>
			{/if}
			{#if can('workflow:create') && !isEmpty}
				<Button
					variant="primary"
					href={isSecondary ? `/new?cut=${spaceId}` : `/new?space=${spaceId}`}
					testid="new-workflow"
				>
					New workflow
				</Button>
			{/if}
			{#if can('workflow:folder_rename') && space.parentId}
				<SpaceActions {space} />
			{/if}
		</div>
	</div>

	<!-- Someone who was invited to work here starts here, and is welcomed here. -->
	{#if session.startSpaceId === spaceId && !canManageWorkspace()}
		<Welcome startsIn={space.name} />
	{/if}

	{#if overview.error && !overview.data}
		<LoadError what="This space" onretry={() => void overview.refresh()} />
	{/if}
	{#if d}
		{#if d.attention.length}<Attention items={d.attention} />{/if}

		{#if isEmpty}
			<section class="mt-16 max-w-130" data-testid="empty-space">
				<h2 class="text-title font-semibold">Nothing in {space.name} yet.</h2>
				<p class="mt-2 text-secondary">
					Start with where its work comes from: a request, a schedule, an email or another app.
					Workflows and connections appear here as you make them.
				</p>
				<div class="mt-5 flex flex-wrap gap-2">
					{#if can('workflow:create')}
						<Button
							variant="primary"
							href={isSecondary ? `/new?cut=${spaceId}` : `/new?space=${spaceId}`}
						>
							New workflow in {space.name}
						</Button>
					{/if}
					<!-- A region holds workflows that live elsewhere: existing ones can be added. -->
					{#if isSecondary && can('workflow:update')}
						<Button onclick={() => (adding = true)} testid="add-existing">
							Add existing workflows…
						</Button>
					{/if}
				</div>
			</section>
		{:else if everything}
			<EverythingInside {scope} />
		{:else}
			{#if d.children.length}
				<section class="mt-8" aria-labelledby="sec-spaces">
					<h2 id="sec-spaces" class="text-micro font-semibold tracking-eyebrow text-muted">
						SPACES
					</h2>
					<ul class="mt-2 rounded-container border border-hairline">
						{#each d.children as row (row.space.id)}
							<SpaceRowItem {row} />
						{/each}
					</ul>
					{#if can('workflow:folder_rename')}
						<button
							type="button"
							class="mt-1 inline-flex min-h-7 items-center text-support text-secondary hover:text-ink"
							onclick={() => openNewSpace(spaceId)}
						>
							+ New space inside {space.name}
						</button>
					{/if}
				</section>
			{/if}
			{#if wf && wf.total}
				<section class="mt-8" aria-labelledby="sec-wf" data-testid="section-workflows">
					<div class="flex items-baseline justify-between">
						<h2 id="sec-wf" class="text-micro font-semibold tracking-eyebrow text-muted">
							WORKFLOWS · {wf.total} ·
							<span class="tracking-normal normal-case">directly in {space.name}</span>
						</h2>
						{#if wf.hasMore}<a
								class="inline-flex min-h-7 items-center text-support link"
								href={scopeHref(scope, 'library', 'workflows')}
							>
								All {wf.total} →
							</a>{/if}
					</div>
					<WorkflowRows workflows={wf.shown} class="mt-2" />
				</section>
			{/if}
			{#if conns && conns.total}
				<section class="mt-8" aria-labelledby="sec-conn" data-testid="section-connections">
					<div class="flex items-baseline justify-between">
						<h2 id="sec-conn" class="text-micro font-semibold tracking-eyebrow text-muted">
							CONNECTIONS · {conns.total} ·
							<span class="tracking-normal normal-case">directly in {space.name}</span>
						</h2>
						{#if conns.hasMore}<a
								class="inline-flex min-h-7 items-center text-support link"
								href={scopeHref(scope, 'library', 'connections')}
							>
								All {conns.total} →
							</a>{/if}
					</div>
					<ul class="mt-2 rounded-container border border-hairline">
						{#each conns.shown as c (c.id)}
							<ConnectionRow connection={c} usedByScope="here and below" connectSpace={spaceId} />
						{/each}
					</ul>
				</section>
			{/if}
			{#if !d.children.length && !(wf && wf.total) && !(conns && conns.total)}
				<p class="mt-8 text-secondary" data-testid="region-direct-empty">
					Nothing lives directly in {space.name}. Turn on
					<button
						type="button"
						class="inline-flex min-h-7 items-center link underline"
						onclick={() => (everything = true)}
					>
						Everything inside
					</button>
					{#if other}
						or view
						<a
							class="inline-flex min-h-7 items-center link underline"
							href={`${spaceHref(spaceId)}?view=grouped`}
						>
							Grouped by {other.name}
						</a>
					{/if}
					to see its work.
				</p>
			{/if}
		{/if}
	{/if}
</div>

{#if adding}
	<AddToCutDialog
		scope={{ spaceId: tree.top.id, cut: spaceId }}
		onclose={() => (adding = false)}
		ondone={() => void overview.refresh()}
	/>
{/if}
