<script lang="ts">
	import { untrack } from 'svelte';
	import { can } from '#lib/app/session.svelte.js';
	import { goto } from '$app/navigation';
	import { core, type LibraryQuery } from '#lib/api/client.js';
	import type { ConnectionSummary, Page, Scope, WorkflowSummary } from '#lib/api/types.js';
	import { scopeHref, spaceTree } from '#lib/app/app.svelte.js';
	import { ago, num } from '#lib/domain/format.js';
	import { capSection } from '#lib/domain/sections.js';
	import { topics } from '#lib/domain/topics.js';
	import { minCursor } from '#lib/live/resource.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import ConnectionRow from '#lib/space/ConnectionRow.svelte';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Status from '#lib/ui/Status.svelte';
	import Switch from '#lib/ui/Switch.svelte';
	import {
		countRecordStores,
		fieldsWords,
		loadRecordStores,
		type RecordSort,
		type RecordStore,
		type RecordStoreCache
	} from './record-stores';

	// The complete inventory of a space or cut (08). Kinds always in this order. Records are the
	// workflows that keep records (16): their runs carry a label and save what they know.
	// The console no longer shows tables; an old …/library/tables link opens Records.
	type Kind = 'workflows' | 'connections' | 'records';
	let { scope, kind: kindParam }: { scope: Scope; kind: string } = $props();
	const kind = $derived<Kind>(
		kindParam === 'connections'
			? 'connections'
			: kindParam === 'records' || kindParam === 'tables'
				? 'records'
				: 'workflows'
	);
	const tree = $derived(spaceTree());
	const space = $derived(tree.get(scope.spaceId)!);
	const isTop = $derived(scope.spaceId === tree.top.id);

	// On by default at the top space (it holds little directly) and in a cut (08).
	let deep = $state(untrack(() => isTop || !!scope.cut));
	let q = $state('');
	let flag = $state('all');
	let sort = $state('default');
	let debounced = $state('');
	/** Rows shown; "Show more" adds 50. */
	let size = $state(50);
	$effect(() => {
		const v = q;
		const t = setTimeout(() => (debounced = v), 150);
		return () => clearTimeout(t);
	});
	let lastKind = untrack(() => kind);
	$effect(() => {
		if (kind !== lastKind) {
			lastKind = kind;
			size = 50;
			flag = 'all';
			sort = 'default';
			q = '';
			debounced = '';
		}
	});

	const cfg = {
		workflows: {
			flag: 'attention',
			flagLabel: 'Needs attention',
			sorts: [
				['default', 'Last run'],
				['name', 'A–Z']
			],
			primary: 'New workflow',
			needs: 'workflow:create',
			search: 'Search workflows'
		},
		connections: {
			flag: 'attention',
			flagLabel: 'Needs attention',
			sorts: [
				['default', 'Health'],
				['name', 'A–Z']
			],
			primary: 'Connect an app',
			needs: 'connection:create',
			search: 'Search connections'
		},
		records: {
			flag: null,
			flagLabel: null,
			sorts: [
				['default', 'Last updated'],
				['name', 'A–Z'],
				['records', 'Most records']
			],
			primary: null,
			needs: null,
			search: 'Search records'
		}
	} as const;
	const c = $derived(cfg[kind]);

	const query = $derived<LibraryQuery>({
		spaceId: scope.spaceId,
		cut: scope.cut,
		deep,
		q: debounced || undefined,
		flag: flag === 'flag' && c.flag ? c.flag : undefined,
		// Workflows' default is "Last run": the server sorts A–Z unless asked for that.
		sort: sort === 'name' ? 'name' : kind === 'workflows' ? 'lastRun' : undefined,
		size: kind === 'workflows' && flag === 'agents' ? Math.max(size, 200) : size
	});
	const liveTopic = $derived(
		deep || scope.cut ? topics.contentsDeep(scope) : topics.contents(scope)
	);

	// Per-instance dedupe cache shared between counts and list loads.
	const recordStoreCache: RecordStoreCache = {};

	// Counts for the kind tabs, with the same Everything inside setting.
	const counts = useLive<{ workflows: number; connections: number; records: number | null }>(() => {
		const base = { spaceId: scope.spaceId, cut: scope.cut, deep, size: 1 };
		return {
			topics: kind === 'records' ? [liveTopic, topics.activity(scope)] : [liveTopic],
			load: async () => {
				const [w, cn, r] = await Promise.all([
					core.workflows(base),
					core.connections(base),
					countRecordStores(base, recordStoreCache).catch(() => null)
				]);
				return {
					data: {
						workflows: w.data.totalElements,
						connections: cn.data.totalElements,
						records: r ? r.data : null
					},
					cursor: minCursor(w.cursor, cn.cursor, r?.cursor)
				};
			},
			// Avoid N+1 record-store count storms on every live run event while browsing workflows/connections.
			apply: (d, e) =>
				e.type === 'workflow.changed' ||
				e.type === 'workflow.deleted' ||
				e.type === 'connection.changed' ||
				e.type === 'connection.deleted' ||
				e.type === 'space.created' ||
				e.type === 'space.deleted' ||
				(kind === 'records' && (e.type === 'run.started' || e.type === 'run.changed'))
					? REFETCH
					: d
		};
	});

	function upsert<T extends { id: string }>(p: Page<T>, item: T): Page<T> | typeof REFETCH {
		const i = p.content.findIndex((x) => x.id === item.id);
		if (i === -1) return REFETCH;
		const content = [...p.content];
		content[i] = item;
		return { ...p, content };
	}

	function prune<T extends { id: string }>(p: Page<T>, id: string): Page<T> | typeof REFETCH {
		const has = p.content.some((x) => x.id === id);
		if (p.totalElements > p.content.length) return REFETCH;
		if (!has) return p;
		const content = p.content.filter((x) => x.id !== id);
		return {
			...p,
			content,
			totalElements: Math.max(0, p.totalElements - 1),
			numberOfElements: content.length
		};
	}

	type TaggedList =
		| { kind: 'workflows'; page: Page<WorkflowSummary> }
		| { kind: 'connections'; page: Page<ConnectionSummary> }
		| { kind: 'records'; page: Page<RecordStore> };

	const list = useLive<TaggedList>(() => {
		const k = kind;
		const qq = query;
		const recordSort = sort as RecordSort;
		return {
			key: k,
			topics: k === 'records' ? [liveTopic, topics.activity(scope)] : [liveTopic],
			load: async () => {
				if (k === 'workflows') {
					const r = await core.workflows(qq);
					return { data: { kind: k, page: r.data }, cursor: r.cursor };
				}
				if (k === 'connections') {
					const r = await core.connections(qq);
					return { data: { kind: k, page: r.data }, cursor: r.cursor };
				}
				const r = await loadRecordStores(qq, recordSort, recordStoreCache);
				return { data: { kind: k, page: r.data }, cursor: r.cursor };
			},
			apply: (d, e) => {
				if (d.kind !== k) return d;
				if (d.kind === 'workflows' && e.type === 'workflow.changed') {
					const next = upsert(d.page, e.data.workflow);
					return next === REFETCH ? REFETCH : { kind: 'workflows', page: next };
				}
				if (d.kind === 'workflows' && e.type === 'workflow.deleted') {
					const next = prune(d.page, e.data.workflowId);
					return next === REFETCH ? REFETCH : { kind: 'workflows', page: next };
				}
				if (d.kind === 'connections' && e.type === 'connection.changed') {
					const next = upsert(d.page, e.data.connection);
					return next === REFETCH ? REFETCH : { kind: 'connections', page: next };
				}
				if (d.kind === 'connections' && e.type === 'connection.deleted') {
					const next = prune(d.page, e.data.connectionId);
					return next === REFETCH ? REFETCH : { kind: 'connections', page: next };
				}
				if (
					d.kind === 'records' &&
					(e.type === 'workflow.changed' ||
						e.type === 'workflow.deleted' ||
						e.type === 'run.started' ||
						e.type === 'run.changed')
				) {
					return REFETCH;
				}
				return d;
			}
		};
	});

	function switchKind(k: Kind) {
		size = 50;
		flag = 'all';
		sort = 'default';
		q = '';
		debounced = '';
		lastKind = k;
		void goto(scopeHref(scope, 'library', k), { reset: false });
	}
	const kinds: [Kind, string][] = [
		['workflows', 'Workflows'],
		['connections', 'Connections'],
		['records', 'Records']
	];
	let tabEls = $state<(HTMLButtonElement | undefined)[]>([]);
	function onTabKeyDown(e: KeyboardEvent, index: number) {
		let next: number | null = null;
		if (e.key === 'ArrowRight') next = (index + 1) % kinds.length;
		else if (e.key === 'ArrowLeft') next = (index - 1 + kinds.length) % kinds.length;
		else if (e.key === 'Home') next = 0;
		else if (e.key === 'End') next = kinds.length - 1;
		if (next !== null) {
			e.preventDefault();
			switchKind(kinds[next][0]);
			tabEls[next]?.focus();
		}
	}
	const empty: Record<Kind, string> = $derived({
		workflows: `No workflows in ${space.name} yet.`,
		connections:
			'No connections yet. You connect an app the first time a workflow needs one, and it is kept here.',
		records:
			'No records here yet. A record is what a workflow remembers about one thing, such as an order or a customer, across all of its runs. A run names its thing with a label (the order number, say), and runs with the same label update the same record. Turn it on under Workflow settings › Records in the editor.'
	});
	const primaryHref = $derived(
		kind === 'workflows'
			? `/new?space=${encodeURIComponent(scope.spaceId)}${scope.cut ? `&cut=${encodeURIComponent(scope.cut)}` : ''}`
			: `/connect?space=${encodeURIComponent(scope.spaceId)}`
	);
	// Connections in the top space itself, in no space below it: pinned above the
	// connections list while it shows everything inside, so they are not lost among the rest.
	const showLoose = $derived(
		isTop &&
			!scope.cut &&
			kind === 'connections' &&
			(tree.children.get(tree.top.id)?.length ?? 0) > 0
	);
	const loose = useLive<ConnectionSummary[]>(() => {
		const top = tree.top.id;
		return {
			active: showLoose && deep,
			topics: [topics.contents({ spaceId: top })],
			load: async () => {
				const r = await core.connections({ spaceId: top, deep: false, size: 200 });
				return { data: r.data.content, cursor: r.cursor };
			},
			apply: (d, e) => {
				if (e.type === 'connection.changed') return REFETCH;
				if (e.type === 'connection.deleted') {
					const next = d.filter((cn) => cn.id !== e.data.connectionId);
					return next.length === d.length ? d : next;
				}
				return d;
			}
		};
	});
	const looseConns = $derived(
		loose.data
			? capSection(loose.data, { isProblem: (c) => c.needsAttention, activeAt: () => null })
			: null
	);
	const currentList = $derived(list.data?.kind === kind ? list.data.page : null);
	const filtered = $derived(!!debounced || flag !== 'all');
	// When the pinned section shows, the list below holds only the connections inside spaces,
	// so none is listed twice. A search or filter shows one list again, with every match.
	const pinLoose = $derived(showLoose && deep && !filtered && !!looseConns && looseConns.total > 0);
	const rows = $derived.by(() => {
		const all = currentList?.content ?? [];
		if (kind === 'workflows' && flag === 'agents') {
			return (all as WorkflowSummary[]).filter((w) => Boolean(w.publishedAgent));
		}
		if (!pinLoose || kind !== 'connections') return all;
		const top = tree.top.id;
		return (all as ConnectionSummary[]).filter((cn) => cn.spaceId !== top);
	});
	/** Rows the server has sent; "Show more" compares this, not the rows left after the split. */
	const loaded = $derived(currentList?.content.length ?? 0);
	const inSpacesTotal = $derived(
		pinLoose && currentList && looseConns
			? Math.max(0, currentList.totalElements - looseConns.total)
			: null
	);
	const tableAriaLabel = $derived(
		kind === 'workflows' ? 'Workflows' : kind === 'connections' ? 'Connections' : 'Records'
	);
</script>

<div class="mx-auto max-w-page px-4 pt-6 pb-16 sm:px-8">
	<h1 class="sr-only">Library · {tableAriaLabel}</h1>
	<div class="flex flex-wrap items-center justify-between gap-4">
		<div class="flex gap-1" role="tablist" aria-label="Kind">
			{#each kinds as [k, label], i (k)}
				<button
					bind:this={tabEls[i]}
					id="library-tab-{k}"
					type="button"
					role="tab"
					aria-selected={kind === k}
					aria-controls="library-panel"
					tabindex={kind === k ? 0 : -1}
					class="h-8 rounded-control px-3 text-support {kind === k
						? 'bg-row-2 font-medium text-ink'
						: 'text-secondary hover:text-ink'}"
					onclick={() => switchKind(k)}
					onkeydown={(e) => onTabKeyDown(e, i)}
					data-testid="kind-{k}"
				>
					{label}
					<span class="text-secondary">
						{counts.data && counts.data[k] !== null ? num(counts.data[k]) : ''}
					</span>
				</button>
			{/each}
		</div>
		<Switch label="Everything inside" bind:checked={deep} />
	</div>

	<div id="library-panel" role="tabpanel" aria-labelledby="library-tab-{kind}">
		{#if pinLoose && looseConns}
			<section class="mt-4" aria-labelledby="loose-conns-title" data-testid="loose-connections">
				<div class="flex items-baseline justify-between">
					<h2 id="loose-conns-title" class="text-micro font-semibold tracking-eyebrow text-muted">
						NOT IN A SPACE · {num(looseConns.total)}
					</h2>
					{#if looseConns.hasMore}
						<button
							type="button"
							class="inline-flex min-h-7 items-center text-support link"
							onclick={() => (deep = false)}
						>
							All {num(looseConns.total)} →
						</button>
					{/if}
				</div>
				<ul class="mt-2 rounded-container border border-hairline">
					{#each looseConns.shown as cn (cn.id)}
						<ConnectionRow connection={cn} where={cn.app} />
					{/each}
				</ul>
			</section>
		{/if}
		<div class="mt-4 flex flex-wrap items-center gap-3">
			<input
				class="h-8 w-full rounded-control border border-hairline px-3 text-support focus:border-border-focus sm:w-65"
				placeholder={c.search}
				aria-label={c.search}
				bind:value={q}
				data-testid="library-search"
			/>
			{#if c.flagLabel}
				<div class="flex items-center gap-2">
					<span class="text-meta text-muted sm:sr-only">Show</span>
					<Segmented
						label="Show"
						bind:value={flag}
						options={kind === 'workflows'
							? [
									{ value: 'all', label: 'All' },
									{ value: 'agents', label: 'Agents' },
									{ value: 'flag', label: c.flagLabel }
								]
							: [
									{ value: 'all', label: 'All' },
									{ value: 'flag', label: c.flagLabel }
								]}
					/>
				</div>
			{/if}
			<div class="flex items-center gap-2">
				<span class="text-meta text-muted sm:sr-only">Sort</span>
				<Segmented
					label="Sort"
					bind:value={sort}
					options={c.sorts.map(([value, label]) => ({ value, label }))}
				/>
			</div>
			{#if c.primary && c.needs && can(c.needs)}
				<div class="ml-auto"><Button variant="primary" href={primaryHref}>{c.primary}</Button></div>
			{/if}
		</div>

		{#if list.error && !currentList}
			<LoadError what="This list" onretry={() => void list.refresh()} />
		{:else if currentList}
			{#if inSpacesTotal !== null}
				<h2
					id="in-spaces-title"
					class="mt-6 text-micro font-semibold tracking-eyebrow text-muted"
					data-testid="in-spaces-heading"
				>
					IN SPACES · {num(inSpacesTotal)}
				</h2>
			{/if}
			{#if rows.length === 0 && inSpacesTotal !== null}
				{#if loaded >= currentList.totalElements}
					<p class="mt-2 text-secondary" data-testid="library-empty">
						No connections inside a space yet.
					</p>
				{/if}
			{:else if rows.length === 0}
				<p class="mt-10 text-secondary" data-testid="library-empty">
					{filtered
						? debounced
							? `Nothing here matches “${debounced}”.`
							: `No ${kind} like that in ${space.name}.`
						: empty[kind]}
				</p>
			{:else}
				<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
				<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
				<div
					class="{inSpacesTotal !== null
						? 'mt-2'
						: 'mt-4'} overflow-x-auto rounded-container border border-hairline"
					tabindex="0"
					role="region"
					aria-label={inSpacesTotal !== null ? 'Connections in spaces' : tableAriaLabel}
				>
					<table class="w-full min-w-215 text-support" data-testid="library-table">
						<thead class="bg-tint text-left text-meta text-muted">
							<tr>
								<th class="py-2 pl-4 font-medium">Name</th>
								{#if deep}<th class="font-medium">Lives in</th>{/if}
								{#if kind === 'workflows'}
									<th class="font-medium">Starts</th><th class="font-medium">Last run</th><th
										class="pr-4 font-medium"
									>
										Status
									</th>
								{:else if kind === 'connections'}
									<th class="font-medium">App</th><th class="font-medium">Used by</th><th
										class="font-medium"
									>
										Credentials
									</th><th class="pr-4 font-medium"> Health </th>
								{:else}
									<th class="pr-6 text-right font-medium">Records</th><th class="font-medium">
										Saves
									</th><th class="pr-4 font-medium">Last updated</th>
								{/if}
							</tr>
						</thead>
						<tbody>
							{#if kind === 'workflows'}
								{#each rows as WorkflowSummary[] as w (w.id)}
									<tr
										class="border-t border-row align-top sm:align-middle"
										data-testid="library-row"
										data-name={w.name}
									>
										<td class="py-2.5 pr-4 pl-4 font-medium">
											<a
												class="inline-flex min-h-7 items-center hover:underline"
												href="/workflows/{w.id}"
											>
												{w.name}
											</a>{#if w.publishedAgent}<span
													class="ml-2 inline-flex items-center rounded-control border border-hairline bg-tint px-1.5 py-0.5 text-2xs font-medium text-secondary"
													data-testid="workflow-agent-pill"
												>
													Agent
												</span>{/if}{#if w.latestFailedRunId}<a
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
										{#if deep}<td class="pr-4 text-secondary">{w.spacePath || space.name}</td>{/if}
										<td class="pr-4 text-secondary">{w.start?.label ?? '—'}</td>
										<td class="pr-4 text-secondary">{w.lastRun ? ago(w.lastRun.at) : 'Never'}</td>
										<td class="pr-4"><Status tone={w.status.tone} text={w.status.text} /></td>
									</tr>
								{/each}
							{:else if kind === 'connections'}
								{#each rows as ConnectionSummary[] as cn (cn.id)}
									<tr
										class="border-t border-row align-top sm:align-middle"
										data-testid="library-row"
										data-name={cn.title}
									>
										<td class="py-2.5 pr-4 pl-4 font-medium">
											<a
												class="inline-flex min-h-7 items-center hover:underline"
												href="/connections/{cn.id}"
											>
												{cn.title}
											</a>
											<div class="mt-0.5 font-normal sm:hidden" aria-hidden="true">
												<Status tone={cn.health.tone} text={cn.health.text} />
											</div>
										</td>
										{#if deep}<td class="pr-4 text-secondary">{cn.spacePath || space.name}</td>{/if}
										<td class="pr-4 text-secondary">{cn.app}</td>
										<td class="pr-4 text-secondary">
											{cn.usedBy}
											{cn.usedBy === 1 ? 'workflow' : 'workflows'}
										</td>
										<td class="pr-4 text-secondary">{cn.credentials}</td>
										<td class="pr-4"><Status tone={cn.health.tone} text={cn.health.text} /></td>
									</tr>
								{/each}
							{:else}
								{#each rows as RecordStore[] as r (r.workflow.id)}
									<tr
										class="border-t border-row align-top sm:align-middle"
										data-testid="library-row"
										data-name={r.workflow.name}
									>
										<td class="py-2.5 pr-4 pl-4 font-medium">
											<a
												class="inline-flex min-h-7 items-center hover:underline"
												href="/workflows/{r.workflow.id}/records"
											>
												{r.workflow.name}
											</a>
										</td>
										{#if deep}<td class="pr-4 text-secondary">
												{r.workflow.spacePath || space.name}
											</td>{/if}
										<td
											class="pr-6 text-right text-secondary tabular-nums"
											data-testid="record-count"
										>
											{r.records === null ? '—' : num(r.records)}
										</td>
										<td class="pr-4 text-secondary">{fieldsWords(r.fields) || '—'}</td>
										<td class="pr-4 text-secondary">{r.updatedAt ? ago(r.updatedAt) : '—'}</td>
									</tr>
								{/each}
							{/if}
						</tbody>
					</table>
				</div>
			{/if}
			{#if rows.length > 0 || inSpacesTotal !== null}
				{#if currentList.totalElements > loaded}
					<button
						type="button"
						class="mt-3 inline-flex min-h-8 items-center text-support text-secondary hover:text-ink"
						onclick={() => (size += 50)}
						data-testid="show-more"
					>
						Show more
					</button>
				{/if}
			{/if}
		{/if}
	</div>
</div>
