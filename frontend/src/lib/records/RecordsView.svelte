<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { SchemaField } from '#lib/api/types.js';
	import { can } from '#lib/app/session.svelte.js';
	import { num, plural } from '#lib/domain/format.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import { Stale, ask, isBusy, stateSchemaOf } from './ask';
	import { cellOf, numberText, str } from './cells';
	import FilterBuilder from './FilterBuilder.svelte';
	import type { Filter } from './filters';
	import { describeFilter, refusalWords } from './filters';
	import { watchWorkflowRuns } from './live';
	import NeedsYou from './NeedsYou.svelte';
	import Popover from './Popover.svelte';
	import {
		countKey,
		groupQuery,
		rowObjects,
		rowsQuery,
		runCountQuery,
		skippedQuery,
		statusQuery
	} from './query';
	import RecordsTable from './RecordsTable.svelte';
	import type { Column } from './schema';
	import {
		filterableColumns,
		groupable,
		recordColumns,
		unnestItemColumns,
		unnestableColumns,
		valueAt
	} from './schema';
	import StartRunDialog from './StartRunDialog.svelte';
	import type { RecordStatus } from './status';
	import { countsByStatus, recordStatusLabel } from './status';
	import type { AggregateFn, PageSize, RecordsView } from './view';
	import { PAGE_SIZES, isNarrowed, parseView, viewParams, withChange } from './view';

	// A workflow's records (16): one row per label, its latest run's state as the record.
	let {
		workflowId,
		workflowName,
		spaceId,
		timeZone
	}: { workflowId: string; workflowName: string; spaceId: string; timeZone?: string } = $props();

	// ---------------------------------------------------------------- the view, in the address
	const view = $derived(parseView(page.url.searchParams));
	let pendingHref: string | null = null;
	function setView(change: Partial<RecordsView>) {
		const base = pendingHref ? parseView(new URL(pendingHref).searchParams) : view;
		const next = withChange(base, change);
		// eslint-disable-next-line svelte/prefer-svelte-reactivity -- a one-off address to navigate to
		const u = new URL(pendingHref ?? page.url.href);
		u.search = viewParams(next).toString();
		const href = u.href;
		pendingHref = href;
		void goto(u, { replace: true, reset: false }).finally(() => {
			if (pendingHref === href) pendingHref = null;
		});
	}

	// Find a label: waits 300 ms after the last key before it asks (16).
	let searchText = $state(untrack(() => view.q));
	let lastUrlQ = untrack(() => view.q);
	$effect(() => {
		const q = view.q;
		if (q !== lastUrlQ) {
			const prev = lastUrlQ;
			lastUrlQ = q;
			if (searchText.trim() === prev.trim()) searchText = q;
		}
	});
	$effect(() => {
		const v = searchText;
		if (v.trim() === untrack(() => view.q).trim()) return;
		const t = setTimeout(() => {
			lastUrlQ = v.trim();
			setView({ q: v.trim() });
		}, 300);
		return () => clearTimeout(t);
	});

	// ---------------------------------------------------------------- what the records are
	let schema = $state<Record<string, SchemaField> | null>(null);
	let schemaError = $state<unknown>(null);
	const cols = $derived<Column[]>(recordColumns(schema));
	const shown = $derived(cols.filter((c) => !view.hidden.includes(c.path)));
	const filterCols = $derived<Column[]>(filterableColumns(schema, view.unnest));
	const unnestOpts = $derived(unnestableColumns(schema));
	const itemCols = $derived(view.unnest ? unnestItemColumns(schema, view.unnest) : []);
	const tableCols = $derived(
		itemCols.length ? [...itemCols, ...shown.filter((c) => c.path !== view.unnest)] : shown
	);
	$effect(() => {
		const id = workflowId;
		schema = null;
		schemaError = null;
		stateSchemaOf(id)
			.then((s) => (schema = s))
			.catch((e: unknown) => {
				schemaError = e;
			});
	});

	// Live: a run of this workflow started or changed.
	let tick = $state(0);
	$effect(() => watchWorkflowRuns(spaceId, workflowId, () => tick++));

	let busy = $state(false);
	const onBusy = (b: boolean) => (busy = b);

	// ---------------------------------------------------------------- What needs you
	let counts = $state<Partial<Record<RecordStatus, number>> | null>(null);
	const recordTotal = $derived(
		counts ? Object.values(counts).reduce((a, n) => a + (n ?? 0), 0) : null
	);
	$effect(() => {
		void tick;
		const id = workflowId;
		ask(id, statusQuery(), { onBusy })
			.then((r) => (counts = countsByStatus(r.rows)))
			.catch(() => {});
	});

	// How many runs, when there are no records yet.
	let runCount = $state<number | null>(null);
	$effect(() => {
		if (recordTotal !== 0) return;
		ask(workflowId, runCountQuery(), { onBusy })
			.then((r) => (runCount = r.total ?? 0))
			.catch(() => (runCount = null));
	});

	// ---------------------------------------------------------------- rows or groups
	type Group = { values: unknown[]; count: number; value: unknown; skipped: number };
	let rows = $state<Record<string, unknown>[] | null>(null);
	let groups = $state<Group[] | null>(null);
	let total = $state<number | null>(null);
	let loading = $state(false);
	let error = $state<unknown>(null);
	let gen = 0;
	let countedFor: string | null = null;

	$effect(() => {
		const v = view;
		const fCols = filterCols;
		const t = tick;
		if (schema === null) return;
		const id = workflowId;
		const g = ++gen;
		const stale = () => g !== gen;
		loading = true;
		error = null;
		const key = `${countKey(v)}#${t}`;
		const done = () => {
			if (!stale()) loading = false;
		};
		const fail = (e: unknown) => {
			if (e instanceof Stale || stale()) return;
			error = e;
		};
		if (v.group.length) {
			const skipped = skippedQuery(v, fCols);
			Promise.all([
				ask(id, groupQuery(v, fCols), { onBusy, stale }),
				skipped ? ask(id, skipped, { onBusy, stale }) : Promise.resolve(null)
			])
				.then(([r, s]) => {
					if (stale()) return;
					const n = v.group.length;
					const skips = new Map(
						(s?.rows ?? []).map((row) => [JSON.stringify(row.slice(0, n)), Number(row[n])])
					);
					groups = r.rows.map((row) => ({
						values: row.slice(0, n),
						count: Number(row[n] ?? 0),
						value: v.agg ? row[n + 1] : null,
						skipped: skips.get(JSON.stringify(row.slice(0, n))) ?? 0
					}));
					rows = null;
				})
				.catch(fail)
				.finally(done);
			return;
		}
		const wantCount = countedFor !== key;
		ask(id, rowsQuery(v, fCols, wantCount), { onBusy, stale })
			.then((r) => {
				if (stale()) return;
				rows = rowObjects(r);
				groups = null;
				if (r.total !== undefined) {
					total = r.total;
					countedFor = key;
				}
			})
			.catch(fail)
			.finally(done);
	});

	const refused = $derived(
		error instanceof ApiRequestError && error.status === 400 ? refusalWords(error.message) : null
	);

	// ---------------------------------------------------------------- acting from a row
	const mayAct = $derived(can('workflow:execute'));
	const mayDelete = $derived(can('invocation_history:delete'));
	let retrying = $state<string[]>([]);
	let note = $state<{ tone: 'running' | 'failed'; text: string } | null>(null);
	let selectedLabels = $state<string[]>([]);
	let removeOpen = $state(false);
	let removeLabels = $state<string[]>([]);
	let removePurge = $state(false);
	let removing = $state(false);
	let removeError = $state<string | null>(null);

	function toggleSelectLabel(label: string) {
		selectedLabels = selectedLabels.includes(label)
			? selectedLabels.filter((l) => l !== label)
			: [...selectedLabels, label];
	}

	function toggleSelectAllLabels(pageLabels: string[]) {
		const allSelected =
			pageLabels.length > 0 && pageLabels.every((l) => selectedLabels.includes(l));
		if (allSelected) {
			selectedLabels = selectedLabels.filter((l) => !pageLabels.includes(l));
		} else {
			const merged = new Set([...selectedLabels, ...pageLabels]);
			selectedLabels = [...merged];
		}
	}

	function openRemoveDialog(labels: string[]) {
		if (!mayDelete || labels.length === 0) return;
		removeLabels = labels;
		removePurge = false;
		removeError = null;
		removeOpen = true;
	}

	async function confirmRemove() {
		if (!mayDelete || removing || removeLabels.length === 0) return;
		removing = true;
		removeError = null;
		note = null;
		try {
			const res = await core.removeRecords({
				workflow: workflowId,
				labels: removeLabels,
				purge: removePurge
			});
			const removedSet = new Set(removeLabels);
			selectedLabels = selectedLabels.filter((l) => !removedSet.has(l));
			removeOpen = false;
			const draining = res.removed.reduce((sum, x) => sum + x.draining, 0);
			note = {
				tone: 'running',
				text:
					draining > 0
						? `Removed ${plural(res.removed.length, 'record')} (${plural(draining, 'active run')} finishing).`
						: `Removed ${plural(res.removed.length, 'record')}.`
			};
			tick++;
		} catch (e) {
			removeError =
				e instanceof ApiRequestError
					? e.message
					: 'The records could not be removed right now. Try again in a moment.';
		} finally {
			removing = false;
		}
	}
	async function retry(r: Record<string, unknown>) {
		const id = String(r.runId);
		const label = String(r.label);
		retrying = [...retrying, id];
		note = null;
		try {
			const { data } = await core.run(id);
			if (data.failedStep === null) {
				retrying = retrying.filter((x) => x !== id);
				note = {
					tone: 'failed',
					text: `${label} has no failed step to retry from. Open the run to inspect or replay it.`
				};
				return;
			}
			await core.retry(id, data.failedStep);
			note = {
				tone: 'running',
				text: `Retrying ${label} from the step that failed. The steps before it keep what they did.`
			};
			tick++;
			// Evict optimistic Running badge after a bounded window in case a retry fails fast.
			setTimeout(() => {
				retrying = retrying.filter((x) => x !== id);
			}, 10_000);
		} catch {
			retrying = retrying.filter((x) => x !== id);
			note = {
				tone: 'failed',
				text: `${label} could not be retried right now. Try again in a moment.`
			};
		}
	}
	// A retried record shows Running until the server says otherwise.
	$effect(() => {
		if (!rows || !retrying.length) return;
		const failedNow = new Set(
			rows.filter((r) => r.status !== 'failed').map((r) => String(r.runId))
		);
		if (retrying.some((id) => failedNow.has(id)))
			retrying = retrying.filter((id) => !failedNow.has(id));
	});

	// ---------------------------------------------------------------- toolbar pieces
	let filterOpen = $state(false);
	let groupOpen = $state(false);
	let columnsOpen = $state(false);
	let startOpen = $state(false);

	function addFilter(f: Filter) {
		setView({ filters: [...view.filters, f] });
		filterOpen = false;
	}
	function removeFilter(i: number) {
		setView({ filters: view.filters.filter((_, j) => j !== i) });
	}
	function clearAll() {
		searchText = '';
		lastUrlQ = '';
		setView({ filters: [], q: '', need: null, match: 'all' });
	}
	const byPath = $derived(new Map(filterCols.map((c) => [c.path, c])));
	const groupCols = $derived(
		groupable([...itemCols, ...cols.filter((c) => c.path !== view.unnest)])
	);
	const scalarCols = $derived(
		[...itemCols, ...cols.filter((c) => c.path !== view.unnest)].filter(
			(c) => c.kind !== 'object' && c.kind !== 'textList' && c.kind !== 'objectList'
		)
	);
	const numberCols = $derived(scalarCols.filter((c) => c.kind === 'number'));
	const AGG_WORDS: Record<AggregateFn, string> = {
		count_distinct: 'Distinct count',
		sum: 'Sum',
		avg: 'Average',
		min: 'Lowest',
		max: 'Highest'
	};
	const availableAggFns = $derived(
		(Object.entries(AGG_WORDS) as [AggregateFn, string][]).filter(
			([fn]) => fn === 'count_distinct' || numberCols.length > 0
		)
	);
	const aggTargetCols = $derived(view.agg?.fn === 'count_distinct' ? scalarCols : numberCols);

	function toggleGroup(path: string) {
		const has = view.group.includes(path);
		const group = has ? view.group.filter((p) => p !== path) : [...view.group, path];
		setView({ group, agg: group.length ? view.agg : null });
	}
	function setAgg(fn: string, path: string | undefined) {
		if (!fn) {
			setView({ agg: null });
			return;
		}
		const aggFn = fn as AggregateFn;
		const pool = aggFn === 'count_distinct' ? scalarCols : numberCols;
		const validPath = path && pool.some((c) => c.path === path) ? path : pool[0]?.path;
		setView({ agg: validPath ? { fn: aggFn, path: validPath } : null });
	}
	function toggleSort(path: string) {
		const cur = view.sort;
		if (!cur || cur.path !== path) {
			setView({ sort: { path, desc: true } });
		} else if (cur.desc) {
			setView({ sort: { path, desc: false } });
		} else {
			setView({ sort: null });
		}
	}
	function setUnnest(nextUnnest: string) {
		const val = nextUnnest || null;
		const isItemPath = (p: string) => p === 'item' || p.startsWith('item.');
		setView({
			unnest: val,
			sort: view.sort && isItemPath(view.sort.path) ? null : view.sort,
			group: view.group.filter((p) => !isItemPath(p)),
			agg: view.agg && isItemPath(view.agg.path) ? null : view.agg,
			filters: view.filters.filter((f) => !isItemPath(f.path))
		});
	}

	const groupWords = (v: unknown, c: Column | undefined) => {
		if (v === null || v === undefined) return '(not set)';
		if (v === '') return '(empty)';
		if (typeof v === 'boolean') return v ? 'Yes' : 'No';
		return c?.options.find((o) => o.value === str(v))?.label ?? str(v);
	};
	/** A group's row opens its records: its values become filters and grouping ends (16). */
	function openGroup(g: Group) {
		const filters: Filter[] = view.group.map((path, i) => {
			const v = g.values[i];
			const c = byPath.get(path);
			if (v === null || v === undefined) return { path, op: 'notset' };
			if (v === '') return { path, op: 'empty' };
			if (c?.kind === 'boolean') return { path, op: v ? 'yes' : 'no' };
			return { path, op: 'is', value: str(v) };
		});
		setView({
			filters: [...(view.match === 'all' ? view.filters : []), ...filters],
			match: 'all',
			group: [],
			agg: null
		});
	}
	const aggText = (g: Group) => {
		if (!view.agg || g.value === null || g.value === undefined) return '—';
		const c = byPath.get(view.agg.path);
		return typeof g.value === 'number'
			? numberText(g.value, !!c?.integer && view.agg.fn !== 'avg')
			: str(g.value);
	};

	// ---------------------------------------------------------------- the count and paging
	const noun = $derived(view.unnest ? 'item' : view.every ? 'run' : 'record');
	const countLine = $derived.by(() => {
		if (groups) {
			const n = groups.reduce((a, g) => a + g.count, 0);
			return `${plural(groups.length, 'group')} · ${plural(n, noun)}`;
		}
		if (total === null || (total === 0 && isNarrowed(view))) return '';
		return isNarrowed(view) && total > 0
			? `${plural(total, noun)} ${total === 1 ? 'matches' : 'match'}`
			: plural(total, noun);
	});
	const from = $derived(view.page * view.size + 1);
	const to = $derived(Math.min((view.page + 1) * view.size, total ?? 0));
	const pages = $derived(total ? Math.ceil(total / view.size) : 1);

	const narrowedWords = $derived([
		...(view.need ? [`Status: ${recordStatusLabel(view.need).text}`] : []),
		...(view.q.trim() ? [`Label contains “${view.q.trim()}”`] : []),
		...view.filters.map((f) => describeFilter(f, byPath.get(f.path)))
	]);
	// The legend explains only what the page shows.
	const legend = $derived.by(() => {
		let none = false;
		let other = false;
		for (const r of rows ?? [])
			for (const c of tableCols) {
				const raw =
					c.path === 'item'
						? r.item
						: c.path.startsWith('item.')
							? valueAt(r.item, c.keys)
							: valueAt(r.state, c.keys);
				const k = cellOf(raw, c, timeZone).kind;
				if (k === 'none') none = true;
				else if (k === 'other') other = true;
			}
		return { none, other };
	});
	const firstLoad = $derived(schema === null || (rows === null && groups === null));
	const empty = $derived(recordTotal === 0 && !view.every);
</script>

<div class="mt-6 flex flex-col gap-3" data-testid="records">
	{#if schemaError}
		<LoadError what="These records" onretry={() => location.reload()} />
	{:else if empty}
		<section
			class="mt-2 max-w-section rounded-container border border-hairline px-6 py-8"
			data-testid="records-empty"
		>
			<h2 class="text-title font-semibold tracking-subhead">No records yet.</h2>
			<p class="mt-2 text-secondary">
				A record is everything one label's runs saved: each run that carries a label, like an order
				number, updates that label's record, and its latest run holds it.
			</p>
			{#if runCount}
				<p class="mt-2 text-secondary" data-testid="unlabelled-runs">
					This workflow has run {plural(runCount, 'time')}, all without a label.
				</p>
			{/if}
			<p class="mt-2 text-secondary">
				Whoever starts a run gives it its label: Run now, the API or MCP with <span class="mono">
					runLabel
				</span>, or a workflow's Start a run step. Schedules and webhooks start runs without one.
			</p>
			{#if mayAct}
				<div class="mt-5">
					<Button variant="primary" onclick={() => (startOpen = true)} testid="run-with-label">
						Run now with a label
					</Button>
				</div>
			{/if}
		</section>
	{:else}
		{#if counts && recordTotal}
			<NeedsYou
				{counts}
				total={recordTotal}
				need={view.need}
				onneed={(need: RecordStatus | null) => setView({ need })}
			/>
		{/if}

		<div class="flex flex-wrap items-center gap-2" data-testid="records-toolbar">
			<Segmented
				label="Rows"
				value={view.every ? 'every' : 'latest'}
				onchange={(v: 'latest' | 'every') => setView({ every: v === 'every' })}
				options={[
					{ value: 'latest', label: 'Latest' },
					{ value: 'every', label: 'Every run' }
				]}
			/>
			<input
				class="h-8 w-full rounded-control border border-hairline px-3 text-support focus:border-border-focus sm:w-52"
				placeholder="Find a label"
				aria-label="Find a label"
				bind:value={searchText}
				data-testid="find-label"
			/>
			{#if filterCols.length}
				<Popover label="Add a filter" bind:open={filterOpen} testid="add-filter">
					{#snippet button()}+ Filter{/snippet}
					<FilterBuilder columns={filterCols} onadd={addFilter} />
				</Popover>
				{#if unnestOpts.length}
					<select
						class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support"
						aria-label="Expand list"
						value={view.unnest ?? ''}
						onchange={(e) => setUnnest(e.currentTarget.value)}
						data-testid="unnest-select"
					>
						<option value="">One row per record</option>
						{#each unnestOpts as u (u.path)}
							<option value={u.path}>Expand {u.label}</option>
						{/each}
					</select>
				{/if}
				{#if groupCols.length}
					<Popover
						label="Group"
						bind:open={groupOpen}
						pressed={view.group.length > 0}
						testid="group"
						width={300}
					>
						{#snippet button()}Group{view.group.length ? ` · ${view.group.length}` : ''}{/snippet}
						<p class="text-meta text-muted">Rows become one per group, with its count.</p>
						<ul class="mt-2 flex max-h-60 flex-col overflow-y-auto">
							{#each groupCols as c (c.path)}
								<li>
									<label class="flex min-h-8 items-center gap-2.5">
										<input
											type="checkbox"
											class="size-4"
											checked={view.group.includes(c.path)}
											onchange={() => toggleGroup(c.path)}
											data-testid="group-{c.path}"
										/>
										{c.parent ? `${c.parent} · ${c.label}` : c.label}
									</label>
								</li>
							{/each}
						</ul>
						{#if view.group.length && scalarCols.length}
							<div class="mt-3 flex items-center gap-2 border-t border-row pt-3">
								<select
									class="h-8 rounded-control border border-hairline bg-white px-2 text-support"
									aria-label="Also show"
									value={view.agg?.fn ?? ''}
									onchange={(e) => setAgg(e.currentTarget.value, view.agg?.path)}
									data-testid="agg-fn"
								>
									<option value="">Count only</option>
									{#each availableAggFns as [fn, w] (fn)}<option value={fn}>
											{w}
										</option>{/each}
								</select>
								{#if view.agg}
									<span class="text-muted">of</span>
									<select
										class="h-8 min-w-0 flex-1 rounded-control border border-hairline bg-white px-2 text-support"
										aria-label="Aggregate field"
										value={view.agg.path}
										onchange={(e) =>
											setAgg(view.agg?.fn ?? 'count_distinct', e.currentTarget.value)}
										data-testid="agg-path"
									>
										{#each aggTargetCols as c (c.path)}<option value={c.path}>
												{c.parent ? `${c.parent} · ${c.label}` : c.label}
											</option>{/each}
									</select>
								{/if}
							</div>
						{/if}
					</Popover>
				{/if}
				<Popover label="Columns" bind:open={columnsOpen} testid="columns" width={300}>
					{#snippet button()}Columns{view.hidden.length
							? ` · ${cols.length - shown.length} hidden`
							: ''}{/snippet}
					<p class="text-meta text-muted">Hidden columns stay filterable.</p>
					<ul class="mt-2 flex max-h-72 flex-col overflow-y-auto">
						{#each cols as c (c.path)}
							<li>
								<label class="flex min-h-8 items-center gap-2.5">
									<input
										type="checkbox"
										class="size-4"
										checked={!view.hidden.includes(c.path)}
										onchange={() =>
											setView({
												hidden: view.hidden.includes(c.path)
													? view.hidden.filter((p) => p !== c.path)
													: [...view.hidden, c.path]
											})}
										data-testid="column-{c.path}"
									/>
									<span class="min-w-0 flex-1 truncate">{c.label}</span>
									<span class="mono text-micro text-muted">{c.keys.join('.')}</span>
								</label>
							</li>
						{/each}
					</ul>
				</Popover>
			{/if}
			{#if mayDelete && !view.every && selectedLabels.length > 0}
				<Button
					variant="danger"
					onclick={() => openRemoveDialog(selectedLabels)}
					testid="remove-selected-records"
				>
					Remove ({selectedLabels.length})
				</Button>
			{/if}
			<span class="ml-auto text-support text-secondary tabular-nums" data-testid="records-count">
				{countLine}
			</span>
		</div>

		{#if view.filters.length}
			<div class="flex flex-wrap items-center gap-1.5" data-testid="filter-chips">
				{#if view.filters.length > 1}
					<button
						type="button"
						class="inline-flex h-7 items-center rounded-full border border-ink px-2.5 text-meta font-medium"
						onclick={() => setView({ match: view.match === 'all' ? 'any' : 'all' })}
						data-testid="match"
						title="Switch between records matching every filter and any one"
					>
						{view.match === 'all' ? 'Match all' : 'Match any'}
					</button>
				{/if}
				{#each view.filters as f, i (i)}
					<span
						class="inline-flex h-7 max-w-full items-center gap-1 rounded-full border border-hairline bg-tint pr-1 pl-2.5 text-meta"
						data-testid="filter-chip"
					>
						<span class="min-w-0 truncate">{describeFilter(f, byPath.get(f.path))}</span>
						<button
							type="button"
							class="inline-flex size-5 items-center justify-center rounded-full text-muted hover:bg-row-2 hover:text-ink"
							aria-label="Remove {describeFilter(f, byPath.get(f.path))}"
							onclick={() => removeFilter(i)}
						>
							×
						</button>
					</span>
				{/each}
				<button
					type="button"
					class="ml-1 inline-flex h-7 items-center text-meta text-secondary hover:text-ink"
					onclick={clearAll}
					data-testid="clear-filters"
				>
					Clear filters
				</button>
			</div>
		{/if}

		{#if busy}
			<div
				class="flex items-center gap-2.5 rounded-control border border-waiting-border bg-waiting-surface px-3 py-2 text-support text-waiting-text"
				role="status"
				data-testid="busy"
			>
				<span
					class="size-3.5 animate-spin rounded-full border-2 border-waiting-border border-t-waiting"
					aria-hidden="true"
				></span>
				Too many queries right now, retrying…
			</div>
		{/if}
		{#if note}
			<div
				class="rounded-control border px-3 py-2 text-support {note.tone === 'running'
					? 'border-hairline bg-selected text-running-text'
					: 'border-hairline bg-failed-surface text-failed-text'}"
				role="status"
				data-testid="row-note"
			>
				{note.text}
			</div>
		{/if}
		{#if schema && !cols.length}
			<div
				class="flex flex-wrap items-center gap-3 rounded-control border border-hairline bg-tint px-3 py-2.5 text-support"
				data-testid="no-fields"
			>
				<p class="min-w-0 flex-1 text-secondary">
					This workflow hasn't said which fields its runs save, so each record shows its label and
					status. Declare its state fields and each becomes a column.
				</p>
				{#if can('workflow:update')}
					<Button href="/workflows/{workflowId}/edit">Choose fields</Button>
				{/if}
			</div>
		{/if}

		{#if refused}
			<p class="text-support text-failed-text" role="alert" data-testid="refused">{refused}</p>
		{:else if error && !isBusy(error)}
			<LoadError what="These records" onretry={() => tick++} />
		{/if}

		{#if groups}
			{#if groups.length === 0}
				{@render nothing()}
			{:else}
				<div
					class="overflow-x-auto rounded-container border border-hairline transition-opacity {loading
						? 'opacity-55'
						: ''}"
				>
					<table class="w-full text-support" data-testid="groups-table">
						<thead class="bg-tint text-left text-meta text-muted">
							<tr>
								{#each view.group as p (p)}
									<th class="py-2 pr-6 pl-4 font-medium first:pl-4">{byPath.get(p)?.label ?? p}</th>
								{/each}
								<th class="pr-6 text-right font-medium">{view.every ? 'Runs' : 'Records'}</th>
								{#if view.agg}
									<th class="pr-4 text-right font-medium">
										{AGG_WORDS[view.agg.fn]} of {byPath.get(view.agg.path)?.label ?? ''}
									</th>
								{/if}
							</tr>
						</thead>
						<tbody>
							{#each groups as g, i (i)}
								<tr
									class="cursor-pointer border-t border-row hover:bg-tint"
									onclick={() => openGroup(g)}
									data-testid="group-row"
								>
									{#each view.group as p, j (p)}
										<td class="py-2.5 pr-6 pl-4">
											{#if j === 0}
												<button
													type="button"
													class="text-left font-medium hover:underline {g.values[j] === null ||
													g.values[j] === ''
														? 'text-muted'
														: ''}"
													onclick={(e) => {
														e.stopPropagation();
														openGroup(g);
													}}
												>
													{groupWords(g.values[j], byPath.get(p))}
												</button>
											{:else}
												<span
													class={g.values[j] === null || g.values[j] === '' ? 'text-muted' : ''}
												>
													{groupWords(g.values[j], byPath.get(p))}
												</span>
											{/if}
										</td>
									{/each}
									<td class="pr-6 text-right tabular-nums">{num(g.count)}</td>
									{#if view.agg}
										<td class="pr-4 text-right whitespace-nowrap tabular-nums">
											{aggText(g)}{#if g.skipped}<span
													class="text-muted"
													title="Values saved as text are left out."
												>
													· {g.skipped} skipped
												</span>{/if}
										</td>
									{/if}
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		{:else if rows}
			{#if rows.length === 0 && view.page > 0}
				<section class="rounded-container border border-hairline px-6 py-8" data-testid="no-match">
					<h2 class="font-semibold">Nothing on page {view.page + 1}.</h2>
					<p class="mt-2 text-secondary">There are fewer pages than this address asks for.</p>
					<div class="mt-4 flex gap-2">
						<Button onclick={() => setView({ page: 0 })}>First page</Button>
						<Button onclick={() => setView({ page: Math.max(0, view.page - 1) })}>Previous</Button>
					</div>
				</section>
			{:else if rows.length === 0 && (isNarrowed(view) || view.every)}
				{@render nothing()}
			{:else if rows.length}
				<RecordsTable
					{workflowId}
					columns={shown}
					itemColumns={itemCols}
					unnest={view.unnest}
					{rows}
					every={view.every}
					{timeZone}
					{mayAct}
					canDelete={mayDelete}
					{selectedLabels}
					{retrying}
					sort={view.sort}
					dim={loading || busy}
					onretry={(r: Record<string, unknown>) => void retry(r)}
					onsort={toggleSort}
					ontoggleselect={toggleSelectLabel}
					ontoggleselectall={toggleSelectAllLabels}
					onremove={(r: Record<string, unknown>) => openRemoveDialog([str(r.label)])}
				/>
				{#if legend.none || legend.other}
					<p
						class="flex flex-wrap items-center gap-x-5 gap-y-1 text-meta text-muted"
						data-testid="legend"
					>
						{#if legend.none}<span>
								<span class="mr-1.5 text-border-focus">—</span>No value yet
							</span>{/if}
						{#if legend.other}
							<span>
								<span class="mr-1.5 rounded-sm bg-waiting-surface-strong px-1 text-ink">
									12.50
								</span>Saved as another type by an older version, so sums and number filters skip it
							</span>
						{/if}
					</p>
				{/if}
				{#if total !== null && (total > view.size || view.page > 0)}
					<nav
						class="flex flex-wrap items-center gap-3 text-support"
						aria-label="Pages"
						data-testid="paging"
					>
						<span class="text-secondary tabular-nums" data-testid="page-range">
							{num(from)}–{num(to)} of {num(total)}
						</span>
						<select
							class="h-8 rounded-control border border-hairline bg-white px-2 text-support"
							aria-label="Rows a page"
							value={view.size}
							onchange={(e) => setView({ size: Number(e.currentTarget.value) as PageSize })}
							data-testid="page-size"
						>
							{#each PAGE_SIZES as s (s)}<option value={s}>{num(s)} a page</option>{/each}
						</select>
						<span class="ml-auto flex gap-2">
							<Button
								disabled={view.page === 0}
								onclick={() => setView({ page: view.page - 1 })}
								testid="page-prev"
							>
								Previous
							</Button>
							<Button
								disabled={view.page + 1 >= pages}
								onclick={() => setView({ page: view.page + 1 })}
								testid="page-next"
							>
								Next
							</Button>
						</span>
					</nav>
				{/if}
			{/if}
		{:else if firstLoad && !error}
			<div class="h-40 rounded-container border border-hairline bg-tint" aria-busy="true"></div>
		{/if}
	{/if}
</div>

{#snippet nothing()}
	<section class="rounded-container border border-hairline px-6 py-8" data-testid="no-match">
		<h2 class="font-semibold">
			{view.every ? 'No runs match these filters.' : 'No records match these filters.'}
		</h2>
		{#if narrowedWords.length}
			<ul class="mt-2 flex flex-col gap-0.5 text-secondary">
				{#each narrowedWords as w, i (i)}<li>{w}</li>{/each}
			</ul>
			{#if view.filters.length > 1}
				<p class="mt-2 text-support text-muted">
					{view.match === 'all'
						? 'A record has to match every filter.'
						: 'A record has to match any one filter.'}
				</p>
			{/if}
			<div class="mt-4">
				<Button onclick={clearAll} testid="clear-filters-empty">Clear filters</Button>
			</div>
		{/if}
	</section>
{/snippet}

<StartRunDialog
	bind:open={startOpen}
	{workflowId}
	{workflowName}
	onstarted={(_: string, label: string) =>
		void goto(`/workflows/${encodeURIComponent(workflowId)}/records/${encodeURIComponent(label)}`)}
/>

<Dialog
	bind:open={removeOpen}
	title={removeLabels.length === 1
		? `Remove record “${removeLabels[0]}”?`
		: `Remove ${removeLabels.length} records?`}
	onclose={() => {
		removeError = null;
	}}
>
	<div class="mt-3 flex flex-col gap-4 text-support" data-testid="remove-records-dialog">
		<p class="text-secondary">
			{removeLabels.length === 1
				? `This removes “${removeLabels[0]}” from this workflow's records.`
				: `This removes ${removeLabels.length} selected labels from this workflow's records.`}
		</p>
		<label class="flex items-start gap-2.5 text-support">
			<input
				type="checkbox"
				class="mt-0.5 size-4"
				bind:checked={removePurge}
				disabled={removing}
				data-testid="remove-records-purge"
			/>
			<span>
				Also delete their runs when they finish
				<span class="block text-meta text-muted">
					Active runs finish first; once they stop, their run history is purged.
				</span>
			</span>
		</label>
		{#if removeError}
			<p class="text-failed-text" role="alert" data-testid="remove-records-error">{removeError}</p>
		{/if}
		<div class="flex justify-end gap-2">
			<Button onclick={() => (removeOpen = false)} disabled={removing}>Cancel</Button>
			<Button
				variant="danger"
				disabled={removing}
				onclick={() => void confirmRemove()}
				testid="confirm-remove-records"
			>
				{removing ? 'Removing…' : 'Remove'}
			</Button>
		</div>
	</div>
</Dialog>
