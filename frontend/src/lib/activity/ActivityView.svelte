<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { core } from '#lib/api/client.js';
	import type {
		ExecutionSummary,
		Page,
		RunFilter,
		RunQuery,
		RunRange,
		RunSummary,
		Scope
	} from '#lib/api/types.js';
	import { effectiveTimeZone, spaceTree } from '#lib/app/app.svelte.js';
	import {
		applyRun,
		customRange,
		matchesQuery,
		noMatches,
		rangeBounds,
		runHref
	} from '#lib/domain/activity.js';
	import { isEvalOutput, isEvalWorkflow } from '#lib/domain/eval-run.js';
	import { clockSeconds, duration } from '#lib/domain/format.js';
	import { runStatusLabel } from '#lib/domain/status.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Figure from '#lib/ui/Figure.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Status from '#lib/ui/Status.svelte';
	import ActivityAiStrip from './ActivityAiStrip.svelte';
	import LabelStatus from '#lib/run/LabelStatus.svelte';
	import {
		isWaitingTurn,
		keepForShow,
		serverShow,
		starterColumn,
		turnedAway,
		turnedAwayReason,
		waitingLine,
		type ActivityShow,
		type LabelledRun
	} from '#lib/run/run-label.js';

	// Every run in a scope, newest first (09). Filters live in the URL, so a filtered view is a link.
	let { scope }: { scope: Scope } = $props();
	const tree = $derived(spaceTree());
	const space = $derived(tree.get(scope.spaceId)!);
	const cut = $derived(scope.cut ? tree.get(scope.cut) : null);
	const tz = $derived(effectiveTimeZone());

	const params = $derived(page.url.searchParams);
	const SHOWS: ActivityShow[] = [
		'all',
		'failed',
		'turned_away',
		'suspended',
		'running',
		'completed',
		'cancelled',
		'evals'
	];
	const RANGES: RunRange[] = ['today', 'yesterday', '7d', 'custom'];
	// Links from before the API took the engine's words still open the same list.
	const OLD_SHOWS: Record<string, ActivityShow> = {
		waiting: 'suspended',
		finished: 'completed',
		stopped: 'cancelled'
	};
	const show = $derived<ActivityShow>(
		SHOWS.find((x) => x === params.get('show')) ?? OLD_SHOWS[params.get('show') ?? ''] ?? 'all'
	);
	const range = $derived<RunRange>(RANGES.find((x) => x === params.get('range')) ?? 'today');
	const search = $derived(params.get('q') ?? '');
	const workflowId = $derived(params.get('workflow') ?? '');
	const runLabel = $derived(params.get('label') ?? '');
	const from = $derived(params.get('from') ?? '');
	const to = $derived(params.get('to') ?? '');
	// Only the runs this scope's workflows handed to another space (SYN-970): what Overview's
	// Hand-offs counts, by runtara's one rule for both.
	const handoffs = $derived(params.get('handoffs') === '1');
	let size = $state(50);
	// What is typed, kept in step with the URL without overwriting in-flight typing.
	let searchText = $state(untrack(() => search));
	let lastUrlSearch = untrack(() => search);

	// Changes made in quick succession build on each other, not on a URL still being replaced.
	let pendingHref: string | null = null;
	function setParams(next: Record<string, string | null>) {
		const u = new URL(pendingHref ?? page.url.href);
		for (const [k, v] of Object.entries(next)) {
			if (
				v === null ||
				v === '' ||
				(k === 'show' && v === 'all') ||
				(k === 'range' && v === 'today')
			)
				u.searchParams.delete(k);
			else u.searchParams.set(k, v);
		}
		size = 50;
		const href = u.href;
		pendingHref = href;
		void goto(u, { replace: true, reset: false }).finally(() => {
			if (pendingHref === href) pendingHref = null;
		});
	}
	$effect(() => {
		if (search !== lastUrlSearch) {
			const prev = lastUrlSearch;
			lastUrlSearch = search;
			if (searchText.trim() === prev.trim()) searchText = search;
		}
	});
	$effect(() => {
		const v = searchText;
		if (v.trim() === search.trim()) return;
		const t = setTimeout(() => {
			const nextQ = v.trim() || null;
			lastUrlSearch = nextQ ?? '';
			setParams({ q: nextQ });
		}, 250);
		return () => clearTimeout(t);
	});

	// A space's hand-offs run in other spaces: they are read across the
	// workspace, from the space that handed them over.
	const runsScope = $derived<Scope>(handoffs ? { spaceId: spaceTree().top.id } : scope);
	const query = $derived<RunQuery>({
		spaceId: runsScope.spaceId,
		cut: runsScope.cut,
		range,
		search: search || undefined,
		workflowId: workflowId || undefined,
		runLabel: runLabel || undefined,
		...(range === 'custom' ? customRange(from, to, tz) : {}),
		...(handoffs ? { handoffFromSpaceId: scope.spaceId, handoffCut: scope.cut } : {})
	});
	const filtered = $derived(
		!!(search || workflowId || runLabel || handoffs || show !== 'all' || range !== 'today')
	);

	// The workflows in scope, for the workflow filter and eval detection.
	let workflows = $state<{ id: string; name: string; slug?: string | null; tags: string[] }[]>([]);
	let workflowsReady = $state(false);
	let initialRunsSettled = $state(false);
	$effect(() => {
		workflowsReady = false;
		void core
			.workflows({
				spaceId: runsScope.spaceId,
				cut: runsScope.cut,
				deep: true,
				sort: 'name',
				size: 200
			})
			.then(
				(r) =>
					(workflows = r.data.content.map((w) => ({
						id: w.id,
						name: w.name,
						slug: w.slug,
						tags: w.tags ?? []
					})))
			)
			.catch(() => (workflows = []))
			.finally(() => {
				workflowsReady = true;
			});
	});
	$effect(() => {
		if (!runs.loading || runs.data !== null || runs.error !== null) {
			initialRunsSettled = true;
		}
	});
	const evalWorkflowIds = $derived(
		new Set(workflows.filter((w) => isEvalWorkflow(w, tree)).map((w) => w.id))
	);

	const runs = useLive<Page<RunSummary>>(() => {
		const singleEvalWorkflow =
			show === 'evals' && !query.workflowId && evalWorkflowIds.size === 1
				? [...evalWorkflowIds][0]
				: undefined;
		const q = singleEvalWorkflow ? { ...query, workflowId: singleEvalWorkflow } : query;
		const onlyHandoffs = handoffs;
		const sh: RunFilter = serverShow(show);
		const n = show === 'evals' ? Math.max(size, 50) : size;
		const liveBounds = rangeBounds(range, from, to, tz);
		return {
			topics: [topics.activity(runsScope)],
			load: () => core.runs({ ...q, show: sh, size: n }),
			apply: (d, e) => {
				if (e.type !== 'run.started' && e.type !== 'run.changed') return d;
				if (q.range === 'yesterday') return d;
				const run = e.data.run;
				const known = d.content.some((x) => x.id === run.id);
				// Whether a new run is a hand-off is runtara's to say: ask it again.
				if (!known && onlyHandoffs) return e.type === 'run.started' ? REFETCH : d;
				if (!known && !matchesQuery(run, { ...q, ...liveBounds, show: sh })) return d;
				const content = applyRun(d.content, run, sh, e.type === 'run.started');
				const added = content.length - d.content.length;
				return {
					...d,
					content,
					totalElements: d.totalElements + added,
					numberOfElements: content.length
				};
			}
		};
	});

	function openRow(e: MouseEvent, href: string) {
		if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
		if ((e.target as HTMLElement | null)?.closest('a, button, input, select, textarea')) return;
		if (window.getSelection()?.toString()) return;
		void goto(href);
	}
	const summary = useLive<ExecutionSummary>(() => {
		const q = query;
		return {
			topics: [topics.activity(runsScope)],
			load: () => core.runSummary(q),
			apply: () => REFETCH
		};
	});

	let copied = $state<string | null>(null);
	async function copyId(id: string) {
		try {
			await navigator.clipboard.writeText(id);
			copied = id;
			setTimeout(() => (copied = copied === id ? null : copied), 1500);
		} catch {
			copied = null;
		}
	}
	const runsLabel = $derived(
		range === 'today'
			? 'Runs today'
			: range === 'yesterday'
				? 'Runs yesterday'
				: range === '7d'
					? 'Runs in 7 days'
					: 'Runs in these dates'
	);

	const line = $derived(
		handoffs
			? `Runs that workflows in ${cut ? `${space.name} tagged ${cut.name}` : space.name} handed to another space.`
			: cut
				? `Every run tagged ${space.name} and ${cut.name}.`
				: `Every run in ${space.name} and the spaces inside it.`
	);
	const s = $derived(summary.data);
	const list = $derived(runs.data);
	let evalChecked = $state<Record<string, boolean | null>>({});
	$effect(() => {
		if (show !== 'evals' || !list?.content?.length) return;
		const unknownCompleted = list.content
			.filter(
				(r) =>
					r.status === 'completed' &&
					!evalWorkflowIds.has(r.workflowId) &&
					!(r.id in untrack(() => evalChecked))
			)
			.slice(0, 10);
		for (const r of unknownCompleted) {
			evalChecked = { ...untrack(() => evalChecked), [r.id]: null };
			void core
				.run(r.id)
				.then((res) => {
					evalChecked = { ...evalChecked, [r.id]: isEvalOutput(res.data.outputs) };
				})
				.catch(() => {
					evalChecked = { ...evalChecked, [r.id]: false };
				});
		}
	});
	/** The rows this view shows: turned-away runs are not failures; Evals keeps eval workflows/outputs. */
	const rows = $derived<LabelledRun[]>(
		(list?.content ?? []).filter(
			(r) =>
				keepForShow(r as LabelledRun, show) &&
				(show !== 'evals' || evalWorkflowIds.has(r.workflowId) || evalChecked[r.id] === true)
		)
	);

	// What a waiting or turned-away row is about, looked up once per run and kept.
	let holders = $state<Record<string, RunSummary | null>>({});
	let usedOn = $state<Record<string, string | null>>({});
	$effect(() => {
		for (const r of rows) {
			const holder = isWaitingTurn(r) ? r.waitingFor?.holder : null;
			if (holder && !(holder in untrack(() => holders))) {
				holders = { ...untrack(() => holders), [holder]: null };
				void core
					.run(holder)
					.then((res) => (holders = { ...holders, [holder]: res.data }))
					.catch(() => {});
			}
			const away = turnedAway(r);
			const key = away?.why === 'used' ? `${r.workflowId}\u0000${away.label}` : null;
			if (away && key && !(key in untrack(() => usedOn))) {
				usedOn = { ...untrack(() => usedOn), [key]: null };
				void core
					.runs({
						workflowId: r.workflowId,
						runLabel: away.label,
						show: 'completed',
						range: 'custom',
						size: 1
					})
					.then((res) => (usedOn = { ...usedOn, [key]: res.data.content[0]?.startedAt ?? null }))
					.catch(() => {});
			}
		}
	});
	function awayReason(r: LabelledRun): string | null {
		const away = turnedAway(r);
		if (!away) return null;
		return turnedAwayReason(away, usedOn[`${r.workflowId}\u0000${away.label}`] ?? null, tz);
	}
	function waitLine(r: LabelledRun): string {
		const holder = r.waitingFor?.holder;
		return waitingLine(holder ? (holders[holder] ?? null) : null, r.waitingFor?.ahead ?? 0, tz);
	}
</script>

<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8">
	<div class="flex flex-wrap items-start justify-between gap-6">
		<div>
			<h1 class="page-heading">Activity</h1>
			<p class="mt-2 text-secondary">{line}</p>
		</div>
		{#if s}
			<section
				aria-label="Runs"
				class="grid grid-cols-2 gap-x-8 gap-y-4 sm:flex sm:flex-wrap"
				data-testid="activity-numbers"
			>
				{#if handoffs}
					<Figure
						label={range === 'today' ? 'Hand-offs today' : 'Hand-offs'}
						value={s.total}
						testid="a-handoffs"
					/>
				{:else}
					<Figure label={runsLabel} value={s.total} testid="a-runs" />
				{/if}
				<Figure label="Failed" value={s.byDisplayStatus.failed} tone="failed" testid="a-failed" />
				<Figure
					label="Waiting"
					value={s.byDisplayStatus.suspended + s.byDisplayStatus.paused}
					tone="waiting"
					testid="a-waiting"
				/>
				<Figure
					label="Running now"
					value={s.byDisplayStatus.running + s.byDisplayStatus.retrying}
					tone="running"
					testid="a-running"
				/>
			</section>
		{/if}
	</div>

	<div class="mt-6 flex flex-wrap items-center gap-3" data-testid="activity-filters">
		<!-- Seven statuses do not fit a phone's width: there, a list to pick from. -->
		<select
			class="h-8 w-full rounded-control border border-hairline bg-white px-2.5 text-support sm:hidden"
			value={show}
			onchange={(e) => setParams({ show: e.currentTarget.value })}
			aria-label="Show"
			data-testid="show-select"
		>
			<option value="all">All</option>
			<option value="failed">Failed</option>
			<option value="turned_away">Turned away — runs a workflow turned down</option>
			<option value="suspended">Waiting</option>
			<option value="running">Running</option>
			<option value="completed">Finished</option>
			<option value="cancelled">Stopped</option>
			<option value="evals">Evals</option>
		</select>
		<div class="hidden max-w-full overflow-x-auto sm:flex" data-testid="show-filter">
			<Segmented
				label="Show"
				value={show}
				onchange={(v: ActivityShow) => setParams({ show: v })}
				options={[
					{ value: 'all', label: 'All' },
					{ value: 'failed', label: 'Failed' },
					{
						value: 'turned_away',
						label: 'Turned away',
						title: 'Runs skipped or rejected because another run for the same record was active'
					},
					{ value: 'suspended', label: 'Waiting' },
					{ value: 'running', label: 'Running' },
					{ value: 'completed', label: 'Finished' },
					{ value: 'cancelled', label: 'Stopped' },
					{ value: 'evals', label: 'Evals' }
				]}
			/>
		</div>
		<select
			class="h-8 w-full rounded-control border border-hairline bg-white px-2.5 text-support sm:w-auto"
			value={range}
			onchange={(e) =>
				setParams({
					range: e.currentTarget.value,
					...(e.currentTarget.value === 'custom' ? {} : { from: null, to: null })
				})}
			aria-label="Time range"
			data-testid="range"
		>
			<option value="today">Today</option>
			<option value="yesterday">Yesterday</option>
			<option value="7d">Last 7 days</option>
			<option value="custom">Custom dates</option>
		</select>
		{#if range === 'custom'}
			<label class="flex items-center gap-1.5 text-support text-secondary">
				From
				<input
					type="date"
					class="h-8 rounded-control border border-hairline px-2"
					value={from}
					onchange={(e) => setParams({ from: e.currentTarget.value })}
					data-testid="from"
				/>
			</label>
			<label class="flex items-center gap-1.5 text-support text-secondary">
				To
				<input
					type="date"
					class="h-8 rounded-control border border-hairline px-2"
					value={to}
					onchange={(e) => setParams({ to: e.currentTarget.value })}
					data-testid="to"
				/>
			</label>
		{/if}
		<select
			class="h-8 w-full rounded-control border border-hairline bg-white px-2.5 text-support sm:w-auto sm:max-w-60"
			value={workflowId}
			onchange={(e) => setParams({ workflow: e.currentTarget.value || null })}
			aria-label="Workflow"
			data-testid="workflow-filter"
		>
			<option value="">All workflows</option>
			{#each workflows as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
		</select>
		<input
			class="h-8 w-full rounded-control border border-hairline px-3 text-support focus:border-border-focus sm:max-w-52 sm:min-w-44 sm:flex-1"
			placeholder="Search label, workflow or run id"
			aria-label="Search runs"
			bind:value={searchText}
			data-testid="run-search"
		/>
		{#if filtered}
			<Button
				variant="text"
				onclick={() => {
					searchText = '';
					setParams({
						show: null,
						range: null,
						from: null,
						to: null,
						workflow: null,
						label: null,
						handoffs: null,
						q: null
					});
				}}
				testid="clear-activity-filters"
			>
				Clear filters
			</Button>
		{/if}
		{#if handoffs}
			<span
				class="inline-flex h-8 max-w-full items-center gap-1.5 rounded-full border border-hairline px-3 text-support"
				data-testid="handoffs-filter"
			>
				<span class="min-w-0 truncate">Handed to another space</span>
				<button
					type="button"
					class="inline-flex size-7 shrink-0 items-center justify-center rounded-full text-muted hover:text-ink"
					aria-label="Show every run, not only hand-offs"
					onclick={() => setParams({ handoffs: null })}
				>
					<span aria-hidden="true">×</span>
				</button>
			</span>
		{/if}
		{#if runLabel}
			<span
				class="inline-flex h-8 max-w-full items-center gap-1.5 rounded-full border border-hairline px-3 text-support"
				data-testid="label-filter"
			>
				<span class="min-w-0 truncate">Label: {runLabel}</span>
				<button
					type="button"
					class="inline-flex size-7 shrink-0 items-center justify-center rounded-full text-muted hover:text-ink"
					aria-label="Clear the label filter"
					onclick={() => setParams({ label: null })}
				>
					<span aria-hidden="true">×</span>
				</button>
			</span>
		{/if}
	</div>

	<ActivityAiStrip
		scope={runsScope}
		{range}
		{from}
		{to}
		timeZone={tz}
		workflowId={workflowId || undefined}
		{workflows}
		workflowsReady={workflowsReady && initialRunsSettled}
	/>

	{#if show === 'turned_away'}
		<p class="mt-3 text-support text-secondary" data-testid="turned-away-explained">
			Turned away runs are starts a workflow turned down without running: another run for the same
			record was still under way, or that record had already run and the workflow runs each record
			only once. Nothing ran and nothing changed, so these are not failures.
		</p>
	{/if}

	{#if runs.error && !runs.data}
		<LoadError what="Activity" onretry={() => void runs.refresh()} />
	{/if}
	{#if list}
		{#if rows.length === 0 && (show === 'evals' || list.totalElements === 0 || list.totalElements <= list.content.length)}
			<p class="mt-10 text-secondary" data-testid="activity-empty">
				{!filtered && (s?.total ?? 0) === 0
					? 'No runs yet. A run appears here the moment something starts a workflow.'
					: noMatches(range)}
			</p>
		{:else}
			<!-- Scrollable table must be reachable by keyboard (WCAG scrollable-region-focusable). -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				class="rhythm-16 relative overflow-x-auto rounded-container border border-hairline"
				tabindex="0"
				role="region"
				aria-label="Activity"
			>
				<!-- On a phone: time, workflow (with its status under it); the rest from sm up. -->
				<table class="w-full text-support sm:min-w-225" data-testid="activity-table">
					<thead class="bg-tint text-left text-meta text-muted">
						<tr>
							<th class="py-2 pl-4 font-medium" title="Times are in the workspace's time zone">
								Time · {tz ?? 'local'}
							</th>
							<th class="font-medium">Workflow</th>
							<th class="hidden font-medium sm:table-cell">Lives in</th>
							<th class="hidden font-medium sm:table-cell">Started by</th>
							<th class="hidden pr-6 text-right font-medium sm:table-cell">Took</th>
							<th class="hidden pr-4 font-medium sm:table-cell">Status</th>
							<th class="hidden pr-4 sm:table-cell"><span class="sr-only">Run id</span></th>
						</tr>
					</thead>
					<tbody>
						{#each rows as r (r.id)}
							{@const label = runStatusLabel(r.status)}
							{@const reason = awayReason(r)}
							{@const waits = isWaitingTurn(r)}
							{@const datePrefix =
								range !== 'today'
									? new Intl.DateTimeFormat('en-GB', {
											day: 'numeric',
											month: 'short',
											timeZone: tz
										}).format(new Date(r.startedAt))
									: null}
							{@const timeText = clockSeconds(r.startedAt, tz)}
							{@const visibleTime = datePrefix ? `${datePrefix} ${timeText}` : timeText}
							<tr
								class="cursor-pointer border-t border-row align-top hover:bg-tint sm:align-middle {reason !==
								null
									? 'text-muted'
									: ''}"
								data-testid="run-row"
								data-run={r.id}
								data-status={r.status}
								data-turned-away={reason !== null ? '' : undefined}
								data-waiting-turn={waits ? '' : undefined}
								onclick={(e) => openRow(e, runHref(r))}
							>
								<td class="py-2.5 pr-4 pl-4 mono whitespace-nowrap text-secondary">
									<a
										href={runHref(r)}
										class="inline-block min-h-7 leading-7 hover:underline"
										aria-label="Open {r.workflowName} at {visibleTime}"
									>
										{#if datePrefix}<span class="font-sans text-muted">
												{datePrefix}
											</span>{/if}{datePrefix ? ` ${timeText}` : timeText}
									</a>
								</td>
								<td class="max-w-70 pr-4">
									<span class="font-medium break-words">{r.workflowName}</span>
									{#if r.runLabel}
										<button
											type="button"
											class="ml-1.5 inline-flex min-h-7 items-center text-left mono text-meta break-words text-muted hover:text-ink"
											title="The record's key. Show only runs with this label."
											onclick={() => setParams({ label: r.runLabel ?? null })}
											data-testid="run-label"
										>
											{r.runLabel}
										</button>
									{/if}
									<!-- On phones the status column is off to the side: say it under the name. -->
									<div class="mt-0.5 sm:hidden">
										{#if reason !== null}
											<LabelStatus kind="turned-away" />
										{:else if waits}
											<LabelStatus kind="waiting-turn" />
										{:else}
											<Status
												tone={label.tone}
												text={r.status === 'failed' ? label.text : r.statusText || label.text}
											/>
										{/if}
									</div>
								</td>
								<td class="hidden max-w-50 truncate pr-4 text-secondary sm:table-cell">
									<!-- Where the run's workflow lives: a run at the top lives in the workspace, so it reads
									     the workspace's name, as the connection's Used by does (SYN-984). -->
									{r.spacePath || (r.spaceId ? tree.get(r.spaceId)?.name : null) || space.name}
								</td>
								<td class="hidden max-w-55 truncate pr-4 text-secondary sm:table-cell">
									{starterColumn(r)}
								</td>
								<td
									class="hidden pr-6 text-right whitespace-nowrap text-secondary tabular-nums sm:table-cell"
								>
									{r.status === 'running' ||
									r.status === 'retrying' ||
									r.status === 'suspended' ||
									waits ||
									reason !== null
										? '—'
										: duration(r.durationMs)}
								</td>
								<td class="hidden py-1.5 pr-4 sm:table-cell" data-testid="run-status">
									{#if reason !== null}
										<LabelStatus kind="turned-away" />
										<div class="mt-0.5 text-meta text-muted" data-testid="turned-away-reason">
											{reason}
										</div>
									{:else if waits}
										<LabelStatus kind="waiting-turn" />
										<div class="mt-0.5 text-meta text-waiting-text" data-testid="waiting-line">
											{waitLine(r)}
										</div>
									{:else}
										<Status
											tone={label.tone}
											text={r.status === 'failed' ? label.text : r.statusText || label.text}
										/>
									{/if}
								</td>
								<td class="hidden pr-4 text-right sm:table-cell">
									<button
										type="button"
										class="inline-flex min-h-7 items-center text-meta text-muted hover:text-ink"
										aria-label="Copy id {r.id}"
										onclick={() => void copyId(r.id)}
										data-testid="copy-run-id"
									>
										{copied === r.id ? 'Copied' : 'Copy id'}
									</button>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if list.totalElements > list.content.length}
				<button
					type="button"
					class="mt-3 inline-flex min-h-8 items-center text-support text-secondary hover:text-ink"
					onclick={() => (size += 50)}
				>
					Show more
				</button>
			{/if}
		{/if}
	{/if}
</div>

<style>
	.rhythm-16 {
		margin-top: 16px;
	}
</style>
