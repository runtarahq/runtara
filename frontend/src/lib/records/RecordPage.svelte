<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Decision, RunSummary, SchemaField, WorkflowOverview } from '#lib/api/types.js';
	import { effectiveTimeZone } from '#lib/app/app.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { ago, clock, duration, plural } from '#lib/domain/format.js';
	import ItemMissing from '#lib/items/ItemMissing.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Status from '#lib/ui/Status.svelte';
	import AnswerCard from './AnswerCard.svelte';
	import { ask, stateSchemaOf } from './ask';
	import { fullTime, isEmptyValue, plainValue, shortDate, str } from './cells';
	import { watchWorkflowRuns } from './live';
	import { historyQuery, recordQuery, rowObjects } from './query';
	import type { Column } from './schema';
	import { recordColumns, sentenceCase, summaryColumns, valueAt } from './schema';
	import StartRunDialog from './StartRunDialog.svelte';
	import { recordStatus, recordStatusLabel } from './status';
	import { aRun, whatItDid, whoStarted } from './words';

	// A record (16, "A record"): one label of one workflow, as its latest run left it, with what
	// needs the person first, then its data and its runs.
	let { workflowId, label }: { workflowId: string; label: string } = $props();
	const tz = $derived(effectiveTimeZone());

	let overview = $state<WorkflowOverview | null>(null);
	let overviewError = $state<unknown>(null);
	let schema = $state<Record<string, SchemaField> | null>(null);
	let record = $state<Record<string, unknown> | null | undefined>(undefined);
	let history = $state<Record<string, unknown>[] | null>(null);
	let historyTotal = $state(0);
	let runsById = $state<Map<string, RunSummary>>(new Map());
	let decision = $state<Decision | null>(null);
	let cleared = $state(false);
	let progress = $state<{ step: number; name: string } | null>(null);
	let error = $state<unknown>(null);
	let tick = $state(0);

	const cols = $derived<Column[]>(recordColumns(schema));
	const w = $derived(overview?.workflow);

	$effect(() => {
		const id = workflowId;
		core
			.workflowOverview(id)
			.then((r) => (overview = r.data))
			.catch((e: unknown) => {
				overviewError = e;
			});
		stateSchemaOf(id)
			.then((s) => (schema = s))
			.catch(() => (schema = {}));
	});
	$effect(() => {
		if (!w) return;
		setPage({
			scope: { spaceId: w.spaceId },
			extra: [
				{ label: w.name, href: `/workflows/${w.id}` },
				{ label: 'Records', href: `/workflows/${w.id}/records` },
				{ label, mono: true }
			]
		});
	});
	$effect(() => {
		if (!w) return;
		return watchWorkflowRuns(w.spaceId, workflowId, () => tick++);
	});

	$effect(() => {
		void tick;
		const id = workflowId;
		const l = label;
		error = null;
		ask(id, recordQuery(l))
			.then((r) => (record = rowObjects(r)[0] ?? null))
			.catch((e: unknown) => {
				error = e;
			});
		ask(id, historyQuery(l))
			.then((r) => {
				history = rowObjects(r);
				historyTotal = r.total ?? history.length;
			})
			.catch((e: unknown) => {
				error = e;
			});
		core
			.runs({ workflowId: id, runLabel: l, range: 'custom', show: 'all', page: 0, size: 100 })
			.then((r) => (runsById = new Map(r.data.content.map((x) => [x.id, x]))))
			.catch(() => {});
	});

	const status = $derived(record ? recordStatus(record.status) : null);
	const latestId = $derived(record ? String(record.runId) : null);

	// The latest run: still there, or cleared by the cleanup? Its question, if it asks one.
	$effect(() => {
		const id = latestId;
		const st = status;
		const wid = w?.id;
		void tick;
		if (!id) return;
		let cancelled = false;
		cleared = false;
		decision = null;
		progress = null;
		core
			.run(id)
			.then(async ({ data }) => {
				if (cancelled) return;
				if (st === 'waiting' && data.decisionId) {
					const d = await core.decision(data.decisionId);
					if (!cancelled) decision = d.data;
				}
				if (st === 'running' && wid) {
					const s = await core.steps(wid, id);
					const cur = s.data.steps.find((x) => x.status === 'running');
					if (!cancelled && cur) progress = { step: cur.number, name: cur.stepName };
				}
			})
			.catch((e) => {
				if (!cancelled && e instanceof ApiRequestError && e.status === 404) cleared = true;
			});
		return () => {
			cancelled = true;
		};
	});

	const latestRun = $derived(latestId ? runsById.get(latestId) : undefined);
	const queued = $derived(
		(history ?? []).filter(
			(h) => recordStatus(h.status) === 'queued' || recordStatus(h.status) === 'starting'
		)
	);
	const startedAt = (h: Record<string, unknown>) => str(h.startedAt) || str(h.createdAt);
	const line = $derived.by(() => {
		if (!record) return [];
		const parts = summaryColumns(cols)
			.map((c) => valueAt(record!.state, c.keys))
			.filter((v) => !isEmptyValue(v))
			.map((v) => {
				const c = summaryColumns(cols).find((x) => valueAt(record!.state, x.keys) === v);
				return c?.options.find((o) => o.value === String(v))?.label ?? plainValue(v);
			});
		const at = str(record.updatedAt) || str(record.createdAt);
		return [...parts, at ? `updated ${ago(at)}` : ''].filter(Boolean);
	});

	// History: waiting runs first, then newest first; what each did, from the run before it.
	const runs = $derived.by(() => {
		const list = history ?? [];
		const did: string[] = [];
		for (let i = 0; i < list.length; i++)
			did[i] = whatItDid(list[i + 1]?.state ?? undefined, list[i].state, cols);
		const rows = list.map((h, i) => ({ h, did: did[i] ?? '', st: recordStatus(h.status) }));
		return [...rows.filter((r) => r.st === 'queued'), ...rows.filter((r) => r.st !== 'queued')];
	});
	const when = (iso: string) => {
		if (!iso) return '';
		const today = shortDate(new Date().toISOString(), tz) === shortDate(iso, tz);
		return `${today ? 'Today' : shortDate(iso, tz)}, ${clock(iso, tz)}`;
	};
	const took = (h: Record<string, unknown>) => {
		const st = recordStatus(h.status);
		if (!h.finishedAt || st === 'running' || st === 'waiting' || st === 'queued') return '—';
		return duration(Date.parse(str(h.finishedAt)) - Date.parse(startedAt(h)));
	};

	// Fields only an older version saved.
	const older = $derived.by(() => {
		const st = record?.state;
		if (!st || typeof st !== 'object' || !schema) return [];
		return Object.entries(st as Record<string, unknown>)
			.filter(([k]) => !(k in schema!))
			.map(([k, v]) => `${sentenceCase(k)} ${plainValue(v)}`);
	});

	let tab = $state<'fields' | 'raw'>('fields');
	let answeredWith = $state<string | null>(null);
	let answeredDecisionId = $state<string | null>(null);
	let startOpen = $state(false);
	let started = $state<string | null>(null);
	const mayDelete = $derived(can('invocation_history:delete'));
	let removeOpen = $state(false);
	let removePurge = $state(false);
	let removing = $state(false);
	let removeError = $state<string | null>(null);
	const missing = $derived(
		overviewError instanceof ApiRequestError && overviewError.status === 404
	);
	const recordsHref = $derived(`/workflows/${encodeURIComponent(workflowId)}/records`);

	function openRemoveDialog() {
		if (!mayDelete) return;
		removePurge = false;
		removeError = null;
		removeOpen = true;
	}

	async function confirmRemove() {
		if (!mayDelete || removing) return;
		removing = true;
		removeError = null;
		try {
			await core.removeRecords({
				workflow: workflowId,
				labels: [label],
				purge: removePurge
			});
			removeOpen = false;
			await goto(recordsHref);
		} catch (e) {
			removeError =
				e instanceof ApiRequestError
					? e.message
					: 'The record could not be removed right now. Try again in a moment.';
		} finally {
			removing = false;
		}
	}
</script>

{#if missing}
	<ItemMissing noun="workflow" />
{:else}
	<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8" data-testid="record-page">
		{#if overviewError && !overview}
			<LoadError what="This record" onretry={() => location.reload()} />
		{/if}
		<div class="flex flex-wrap items-start justify-between gap-6">
			<div class="min-w-0">
				<p
					class="text-micro font-semibold tracking-eyebrow text-muted uppercase"
					data-testid="record-of"
				>
					Record of {w?.name ?? ''}
				</p>
				<h1 class="mt-1.5 mono page-heading text-page break-all" data-testid="record-label">
					{label}
				</h1>
				{#if record}
					<p
						class="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-secondary"
						data-testid="record-line"
					>
						{#if status}
							{@const s = recordStatusLabel(status)}
							<Status tone={s.tone} text={s.text} />
						{/if}
						<span>{line.join(' · ')}</span>
					</p>
				{/if}
			</div>
			<div class="flex flex-wrap items-center gap-3">
				<Button href={recordsHref} testid="all-records">All records</Button>
				{#if record && mayDelete}
					<Button variant="danger" onclick={openRemoveDialog} testid="remove-record-btn">
						Remove record
					</Button>
				{/if}
				{#if can('workflow:execute') && w}
					<Button variant="primary" onclick={() => (startOpen = true)} testid="start-for-label">
						Start a run for {label}
					</Button>
				{/if}
			</div>
		</div>

		<div class="mt-6 flex flex-col gap-3">
			{#if started}
				<div
					class="rounded-control border border-hairline bg-selected px-4 py-2.5 text-support text-running-text"
					role="status"
				>
					{started}
				</div>
			{/if}
			{#if status === 'waiting' && decision && decision.id !== answeredDecisionId}
				{#key decision.id}
					<AnswerCard
						{decision}
						onanswered={(l: string) => {
							answeredDecisionId = decision?.id ?? null;
							answeredWith = l;
							setTimeout(() => tick++, 600);
						}}
					/>
				{/key}
			{:else if answeredWith !== null}
				<div
					class="rounded-container border border-ok-border bg-ok-surface px-5 py-4 text-ok-text"
					role="status"
					data-testid="answered"
				>
					<span aria-hidden="true" class="mr-1 text-ok">✓</span>
					{answeredWith
						? `You answered “${answeredWith}”. The run carries on from here.`
						: 'Answer sent. The run carries on from here.'}
				</div>
			{/if}
			{#if status === 'running' || status === 'starting'}
				<div
					class="flex flex-wrap items-center gap-3 rounded-container border border-hairline bg-selected px-5 py-3.5"
					data-testid="in-progress"
				>
					<span class="size-1.75 shrink-0 rounded-full bg-running" aria-hidden="true"></span>
					<p class="min-w-0 flex-1 text-running-text">
						<span class="font-medium">In progress.</span>
						{aRun(latestRun?.startedBy, startedAt(record ?? {}) || new Date().toISOString(), tz)}
						{#if progress && overview}
							is on step {progress.step} of {overview.steps.length}, {progress.name}.
						{:else}
							is working on it.
						{/if}
						{#if queued.length}
							{plural(queued.length, 'more run')} for {label}
							{queued.length === 1 ? 'waits' : 'wait'} behind it.
						{/if}
					</p>
					{#if latestId}<Button href="/runs/{latestId}">Open the run</Button>{/if}
				</div>
			{/if}
			{#if cleared && record}
				<div
					class="rounded-container border border-hairline bg-tint px-5 py-3.5 text-support text-secondary"
					data-testid="cleared"
				>
					Its runs were cleared by the 3-day cleanup. The record's data stays, as its last run left
					it on {shortDate(str(record.updatedAt) || str(record.createdAt), tz)}; the run itself and
					its history are gone. To keep each record's latest run, turn on
					<span class="font-medium text-ink">Keep each label's latest run</span>
					in the workflow's settings.
					{#if can('workflow:update')}<a class="link" href="/workflows/{workflowId}/edit">
							Open the settings
						</a>{/if}
				</div>
			{/if}
			{#if error && record === undefined}
				<LoadError what="This record" onretry={() => tick++} />
			{/if}
		</div>

		{#if record === null}
			<section
				class="mt-8 max-w-section rounded-container border border-hairline px-6 py-8"
				data-testid="no-record"
			>
				<h2 class="font-semibold">No record called <span class="mono">{label}</span>.</h2>
				<p class="mt-2 text-secondary">
					No run of {w?.name ?? 'this workflow'} has had this label. A record appears with the first run
					that carries it.
				</p>
				<div class="mt-4"><Button href={recordsHref}>All records</Button></div>
			</section>
		{:else if record}
			<div class="mt-8 grid grid-cols-1 gap-8 lg:grid-cols-split">
				<section aria-label="Data" data-testid="record-data">
					<div class="flex min-h-8 items-center justify-between">
						<h2 class="text-micro font-semibold tracking-eyebrow text-muted">DATA</h2>
						<Segmented
							label="Show the data as"
							bind:value={tab}
							options={[
								{ value: 'fields', label: 'Fields' },
								{ value: 'raw', label: 'Raw' }
							]}
						/>
					</div>
					{#if tab === 'fields'}
						{#if cols.length}
							<dl class="mt-2 rounded-container border border-hairline" data-testid="record-fields">
								{#each cols as c (c.path)}
									{@const v = valueAt(record.state, c.keys)}
									<div
										class="grid grid-cols-kv gap-4 border-t border-row px-4 py-2.5 text-support first:border-t-0"
									>
										<dt class="text-muted" title={c.description ?? undefined}>
											{c.parent ? `${c.parent} · ${c.label}` : c.label}
										</dt>
										<dd class="min-w-0 break-words">
											{#if isEmptyValue(v)}
												<span class="text-muted">Not set</span>
											{:else if c.kind === 'textList' && Array.isArray(v)}
												<span class="flex flex-wrap gap-1">
													{#each v as x, i (i)}
														<span
															class="rounded-full border border-hairline bg-tint px-2 text-meta leading-5"
														>
															{plainValue(x)}
														</span>
													{/each}
												</span>
											{:else if c.kind === 'objectList' && Array.isArray(v)}
												<ol class="flex flex-col gap-0.5">
													{#each v as x, i (i)}<li>{plainValue(x)}</li>{/each}
												</ol>
											{:else if c.kind === 'date' && typeof v === 'string' && Number.isFinite(Date.parse(v))}
												<span title={fullTime(v, tz)}>{fullTime(v, tz)}</span>
											{:else if c.kind === 'choice'}
												{c.options.find((o) => o.value === String(v))?.label ?? plainValue(v)}
											{:else}
												<span class={c.kind === 'number' ? 'tabular-nums' : ''}>
													{plainValue(v)}
												</span>
											{/if}
										</dd>
									</div>
								{/each}
							</dl>
							{#if older.length}
								<p class="mt-2 text-support text-muted" data-testid="older-fields">
									Also saved by an older version: {older.join(', ')}. No longer a column.
								</p>
							{/if}
						{:else}
							<p class="mt-3 text-support text-muted">
								This workflow hasn't said which fields its runs save. Raw shows what the latest run
								left.
							</p>
						{/if}
					{:else}
						<pre
							class="mt-2 max-h-120 overflow-auto rounded-container border border-hairline bg-tint p-4 mono text-compact leading-relaxed"
							data-testid="record-raw">{JSON.stringify(record.state ?? null, null, 2)}</pre>
					{/if}
				</section>

				<section aria-label="History" data-testid="record-history">
					<div class="flex min-h-8 items-center">
						<h2 class="text-micro font-semibold tracking-eyebrow text-muted">
							HISTORY · {historyTotal}
							{historyTotal === 1 ? 'RUN' : 'RUNS'}, NEWEST FIRST
						</h2>
					</div>
					{#if runs.length}
						<ul class="mt-2 rounded-container border border-hairline">
							{#each runs as r (String(r.h.runId))}
								{@const s = recordStatusLabel(r.st)}
								{@const sum = runsById.get(String(r.h.runId))}
								<li
									class="flex items-center gap-4 border-t border-row px-4 py-2.5 text-support first:border-t-0 {r.st ===
									'queued'
										? 'bg-waiting-surface ring-1 ring-waiting-border ring-inset'
										: ''}"
									data-testid="history-run"
								>
									<span class="w-40 shrink-0 whitespace-nowrap">
										<Status tone={s.tone} text={s.text} />
									</span>
									<span class="min-w-0 flex-1">
										<span class="block truncate">{r.did || '—'}</span>
										<span class="block truncate text-meta text-muted">
											{sum ? `${whoStarted(sum.startedBy)} · ` : ''}{when(startedAt(r.h))}
										</span>
									</span>
									<span
										class="hidden w-16 shrink-0 text-right text-secondary tabular-nums sm:block"
									>
										{took(r.h)}
									</span>
									<a
										class="inline-flex min-h-7 shrink-0 items-center link"
										href="/runs/{String(r.h.runId)}"
									>
										Open run
									</a>
								</li>
							{/each}
						</ul>
					{:else if history}
						<p class="mt-3 text-support text-muted">No runs left to show.</p>
					{/if}
				</section>
			</div>
		{/if}
	</div>

	{#if w}
		<StartRunDialog
			bind:open={startOpen}
			workflowId={w.id}
			workflowName={w.name}
			{label}
			inProgress={status === 'running' || status === 'waiting' || status === 'starting'}
			queued={queued.length}
			hasFinished={(history ?? []).some((h) => recordStatus(h.status) === 'finished')}
			onstarted={() => {
				started = `A run for ${label} started just now. This page shows it as it goes.`;
				setTimeout(() => tick++, 500);
			}}
		/>
	{/if}

	<Dialog
		bind:open={removeOpen}
		title="Remove record “{label}”?"
		onclose={() => {
			removeError = null;
		}}
	>
		<div class="mt-3 flex flex-col gap-4 text-support" data-testid="remove-record-dialog">
			<p class="text-secondary">
				This removes “{label}” from {w?.name ?? 'this workflow'}'s records.
			</p>
			<label class="flex items-start gap-2.5 text-support">
				<input
					type="checkbox"
					class="mt-0.5 size-4"
					bind:checked={removePurge}
					disabled={removing}
					data-testid="remove-record-purge"
				/>
				<span>
					Also delete its runs when they finish
					<span class="block text-meta text-muted">
						Active runs finish first; once they stop, their run history is purged.
					</span>
				</span>
			</label>
			{#if removeError}
				<p class="text-failed-text" role="alert" data-testid="remove-record-error">{removeError}</p>
			{/if}
			<div class="flex justify-end gap-2">
				<Button onclick={() => (removeOpen = false)} disabled={removing}>Cancel</Button>
				<Button
					variant="danger"
					disabled={removing}
					onclick={() => void confirmRemove()}
					testid="confirm-remove-record"
				>
					{removing ? 'Removing…' : 'Remove'}
				</Button>
			</div>
		</div>
	</Dialog>
{/if}
