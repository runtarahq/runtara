<script lang="ts">
	import { ago } from '#lib/domain/format.js';
	import Status from '#lib/ui/Status.svelte';
	import { fullTime, str } from './cells';
	import RecordCell from './RecordCell.svelte';
	import type { Column } from './schema';
	import { isSortableColumn, valueAt } from './schema';
	import { recordStatus, recordStatusLabel } from './status';
	import type { RecordsSort } from './view';

	// The Records table (16): the label, one column per declared field, the latest run's status
	// with Retry or Answer where one applies, and when it last changed. No run ids, paths or types.
	let {
		workflowId,
		columns,
		itemColumns = [],
		unnest = null,
		rows,
		every = false,
		timeZone,
		mayAct = false,
		canDelete = false,
		selectedLabels = [],
		retrying = [],
		sort = null,
		dim = false,
		onretry,
		onsort,
		ontoggleselect,
		ontoggleselectall,
		onremove
	}: {
		workflowId: string;
		columns: Column[];
		itemColumns?: Column[];
		unnest?: string | null;
		rows: Record<string, unknown>[];
		every?: boolean;
		timeZone?: string;
		mayAct?: boolean;
		canDelete?: boolean;
		selectedLabels?: string[];
		retrying?: string[];
		sort?: RecordsSort | null;
		dim?: boolean;
		onretry?: (row: Record<string, unknown>) => void;
		onsort?: (path: string) => void;
		ontoggleselect?: (label: string) => void;
		ontoggleselectall?: (labels: string[]) => void;
		onremove?: (row: Record<string, unknown>) => void;
	} = $props();

	const displayColumns = $derived(
		itemColumns.length ? [...itemColumns, ...columns.filter((c) => c.path !== unnest)] : columns
	);

	function cellValue(row: Record<string, unknown>, c: Column): unknown {
		if (c.path === 'item') return row.item;
		if (c.path.startsWith('item.')) return valueAt(row.item, c.keys);
		return valueAt(row.state, c.keys);
	}

	function sortDir(path: string): 'ascending' | 'descending' | 'none' {
		if (sort?.path !== path) return 'none';
		return sort.desc ? 'descending' : 'ascending';
	}

	const showRemove = $derived(canDelete && !every);
	const pageLabels = $derived([
		...new Set(rows.map((r) => str(r.label)).filter((l) => l.length > 0))
	]);
	const allSelected = $derived(
		pageLabels.length > 0 && pageLabels.every((l) => selectedLabels.includes(l))
	);
	const someSelected = $derived(!allSelected && pageLabels.some((l) => selectedLabels.includes(l)));

	const recordHref = (label: unknown) =>
		`/workflows/${encodeURIComponent(workflowId)}/records/${encodeURIComponent(String(label))}`;
	const when = (r: Record<string, unknown>) =>
		str(every ? r.startedAt : r.updatedAt) || str(r.createdAt);
	const whenPath = $derived(every ? 'startedAt' : 'updatedAt');
	const numeric = (c: Column) => c.kind === 'number';
	// A field named like a run column (a "Status" the workflow saves) keeps its name; the run's
	// own column says whose status it is.
	const taken = $derived(new Set(displayColumns.map((c) => c.label.toLowerCase())));
	const statusHead = $derived(taken.has('status') ? 'Run status' : 'Status');
	const whenHead = $derived.by(() => {
		const w = every ? 'Started' : 'Updated';
		return taken.has(w.toLowerCase()) ? `Run ${w.toLowerCase()}` : w;
	});
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
	class="relative overflow-x-auto rounded-container border border-hairline transition-opacity {dim
		? 'opacity-55'
		: ''}"
	tabindex="0"
	role="region"
	aria-label="Records"
	aria-busy={dim}
>
	<table class="w-full text-support" data-testid="records-table">
		<thead class="bg-tint text-left text-meta text-muted">
			<tr>
				{#if showRemove}
					<th class="w-10 py-2 pr-2 pl-4">
						<input
							type="checkbox"
							class="size-4"
							aria-label="Select all records on this page"
							checked={allSelected}
							indeterminate={someSelected}
							onchange={() => ontoggleselectall?.(pageLabels)}
							data-testid="select-all-records"
						/>
					</th>
				{/if}
				<th
					class="py-2 pr-6 {showRemove ? 'pl-2' : 'pl-4'} font-medium whitespace-nowrap"
					title="The record's key"
					aria-sort={sortDir('label')}
				>
					{#if onsort}
						<button
							type="button"
							class="inline-flex items-center gap-1 hover:text-ink"
							onclick={() => onsort('label')}
							data-testid="sort-label"
						>
							Label
							{#if sort?.path === 'label'}
								<span aria-hidden="true">{sort.desc ? '↓' : '↑'}</span>
							{/if}
						</button>
					{:else}
						Label
					{/if}
				</th>
				{#each displayColumns as c (c.path)}
					<th
						class="pr-6 font-medium whitespace-nowrap {numeric(c) ? 'text-right' : ''}"
						title={c.description ?? undefined}
						aria-sort={isSortableColumn(c) ? sortDir(c.path) : undefined}
					>
						{#if onsort && isSortableColumn(c)}
							<button
								type="button"
								class="inline-flex items-center gap-1 hover:text-ink"
								onclick={() => onsort(c.path)}
								data-testid="sort-{c.path}"
							>
								<span class={c.description ? 'underline decoration-dotted underline-offset-3' : ''}>
									{c.label}
								</span>
								{#if sort?.path === c.path}
									<span aria-hidden="true">{sort.desc ? '↓' : '↑'}</span>
								{/if}
							</button>
						{:else}
							<span class={c.description ? 'underline decoration-dotted underline-offset-3' : ''}>
								{c.label}
							</span>
						{/if}
					</th>
				{/each}
				<th class="pr-6 font-medium whitespace-nowrap" aria-sort={sortDir('status')}>
					{#if onsort}
						<button
							type="button"
							class="inline-flex items-center gap-1 hover:text-ink"
							onclick={() => onsort('status')}
							data-testid="sort-status"
						>
							{statusHead}
							{#if sort?.path === 'status'}
								<span aria-hidden="true">{sort.desc ? '↓' : '↑'}</span>
							{/if}
						</button>
					{:else}
						{statusHead}
					{/if}
				</th>
				<th class="pr-4 font-medium whitespace-nowrap" aria-sort={sortDir(whenPath)}>
					{#if onsort}
						<button
							type="button"
							class="inline-flex items-center gap-1 hover:text-ink"
							onclick={() => onsort(whenPath)}
							data-testid="sort-{whenPath}"
						>
							{whenHead}
							{#if sort?.path === whenPath}
								<span aria-hidden="true">{sort.desc ? '↓' : '↑'}</span>
							{/if}
						</button>
					{:else}
						{whenHead}
					{/if}
				</th>
				{#if showRemove}
					<th class="pr-4 font-medium whitespace-nowrap"><span class="sr-only">Actions</span></th>
				{/if}
			</tr>
		</thead>
		<tbody>
			{#each rows as r, i (`${str(r.runId)}:${i}`)}
				{@const st = retrying.includes(String(r.runId)) ? 'running' : recordStatus(r.status)}
				{@const label = recordStatusLabel(st)}
				{@const at = when(r)}
				{@const rowLabel = str(r.label)}
				<tr class="border-t border-row align-middle hover:bg-tint" data-testid="record-row">
					{#if showRemove}
						<td class="py-2 pr-2 pl-4">
							<input
								type="checkbox"
								class="size-4"
								aria-label="Select {rowLabel}"
								checked={selectedLabels.includes(rowLabel)}
								onchange={() => ontoggleselect?.(rowLabel)}
								data-testid="select-record"
							/>
						</td>
					{/if}
					<td class="py-2 pr-6 {showRemove ? 'pl-2' : 'pl-4'} whitespace-nowrap">
						<a
							href={recordHref(r.label)}
							class="inline-flex min-h-7 items-center mono font-medium text-ink hover:underline"
							data-testid="record-label"
						>
							{str(r.label)}
						</a>
					</td>
					{#each displayColumns as c (c.path)}
						<td class="pr-6 whitespace-nowrap {numeric(c) ? 'text-right' : ''}">
							<RecordCell value={cellValue(r, c)} column={c} {timeZone} />
						</td>
					{/each}
					<td class="pr-6 whitespace-nowrap">
						<span class="inline-flex items-center gap-2">
							<Status tone={label.tone} text={label.text} />
							{#if every && str(r.runId)}
								<a
									href="/runs/{encodeURIComponent(str(r.runId))}"
									class="text-meta font-medium text-link hover:text-link-hover"
									data-testid="open-run"
								>
									Open run
								</a>
							{:else if mayAct && st === 'failed' && !every}
								<button
									type="button"
									class="inline-flex h-6 items-center rounded-control border border-hairline bg-white px-2 text-meta font-medium text-ink hover:bg-tint"
									onclick={() => onretry?.(r)}
									data-testid="retry"
								>
									Retry
								</button>
							{:else if st === 'waiting' && !every}
								<a
									href={recordHref(r.label)}
									class="inline-flex h-6 items-center rounded-control border border-waiting-border bg-waiting-surface px-2 text-meta font-medium text-waiting-strong hover:bg-waiting-surface-strong"
									data-testid="answer"
								>
									Answer
								</a>
							{/if}
						</span>
					</td>
					<td
						class="pr-4 whitespace-nowrap text-secondary"
						title={at ? fullTime(at, timeZone) : ''}
					>
						{at ? ago(at) : '—'}
					</td>
					{#if showRemove}
						<td class="pr-4 text-right whitespace-nowrap">
							<button
								type="button"
								class="inline-flex h-6 items-center rounded-control border border-hairline bg-white px-2 text-meta font-medium text-failed-text hover:bg-tint"
								onclick={() => onremove?.(r)}
								data-testid="remove-record"
							>
								Remove
							</button>
						</td>
					{/if}
				</tr>
			{/each}
		</tbody>
	</table>
</div>
