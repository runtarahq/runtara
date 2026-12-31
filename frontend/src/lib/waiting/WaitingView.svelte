<script lang="ts">
	import { untrack } from 'svelte';
	import { personName } from '#lib/app/people.svelte.js';
	import { answerWords, tidyDecision } from '#lib/domain/decision-words.js';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Decision, DecisionsResponse } from '#lib/api/types.js';
	import { effectiveTimeZone, hasTree, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { WAITING_OPTIMISTIC_SETTLED_EVENT } from '#lib/domain/decisions.js';
	import { ago } from '#lib/domain/format.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH } from '#lib/live/resource.js';
	import { useLive } from '#lib/live/use-live.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import DecisionView from './DecisionView.svelte';
	import {
		nothingElseWaiting,
		nothingWaiting,
		setWhose,
		whoseFrom,
		whoseHeading,
		whoseOptions,
		whoseQuery,
		whoseTopic,
		type Whose
	} from './whose';

	// Human decisions a run is waiting for, across all spaces (11).
	const who = $derived<Whose>(whoseFrom(page.url.searchParams));
	const heading = $derived(whoseHeading(who));
	const selectedId = $derived(page.url.searchParams.get('d'));
	$effect(() => {
		setPage({ plain: [{ label: heading }] });
	});

	const inbox = useLive<DecisionsResponse>(() => {
		const w = who;
		return {
			key: w,
			topics: [topics.decisions(whoseTopic(w)), topics.waitingCount()],
			load: () => core.decisions(w),
			apply: (d, e) => {
				if (e.type === 'waiting.count') {
					if (w === 'all') return REFETCH;
					return { ...d, counts: { ...d.counts, ...e.data } };
				}
				if (e.type === 'decision.created') {
					const created = tidyDecision(e.data.decision);
					return d.items.some((x) => x.id === created.id && x.runId === created.runId)
						? d
						: { ...d, items: [...d.items, created] };
				}
				// Answered items turn green, closed ones grey; both drop off the next time the list loads.
				if (e.type === 'decision.answered' || e.type === 'decision.closed') {
					const settled = tidyDecision(e.data.decision);
					syncSettledDecision(settled);
					return {
						...d,
						items: d.items.map((x) =>
							x.id === settled.id && (!settled.runId || x.runId === settled.runId) ? settled : x
						)
					};
				}
				return d;
			}
		};
	});

	let decision = $state<Decision | null>(null);
	let decisionLoadError = $state(false);
	let pinnedId = $state<string | null>(null);
	let error = $state<string | null>(null);
	let sending = $state(false);
	let detailEl = $state<HTMLElement | null>(null);
	let listEl = $state<HTMLElement | null>(null);
	let sidePreviewActive = $state(false);
	let retrySeq = $state(0);
	const selfAnsweredIds: Record<string, boolean> = {};
	let activeRequestSeq = 0;
	let seenInInboxId: string | null = null;
	let lastCheckedInboxData: DecisionsResponse | null = null;

	function syncSettledDecision(settled: Decision) {
		const cur = untrack(() => decision);
		if (!cur || cur.id !== settled.id || (settled.runId && cur.runId !== settled.runId)) return;
		if (cur.status !== settled.status || cur.answered?.at !== settled.answered?.at) {
			if (cur.status === 'open' && settled.status === 'answered' && !selfAnsweredIds[settled.id]) {
				error = 'Someone answered this already.';
			}
			decision = settled;
		}
	}

	$effect(() => {
		void retrySeq;
		const id =
			selectedId ?? pinnedId ?? inbox.data?.items.find((x) => x.status === 'open')?.id ?? null;
		if (!id) {
			activeRequestSeq++;
			seenInInboxId = null;
			lastCheckedInboxData = inbox.data;
			decision = null;
			decisionLoadError = false;
			sidePreviewActive = false;
			return;
		}
		if (!selectedId && !pinnedId) pinnedId = id;
		const fromList = inbox.data?.items.find((x) => x.id === id);
		if (fromList) {
			seenInInboxId = id;
			lastCheckedInboxData = inbox.data;
		}
		if (decision?.id === id) {
			decisionLoadError = false;
			// P0-08: Sync live SSE decision.answered into the open decision pane.
			if (fromList) {
				syncSettledDecision(fromList);
			} else if (
				decision.status === 'open' &&
				inbox.data &&
				inbox.data !== lastCheckedInboxData &&
				(seenInInboxId === id || who === 'all')
			) {
				// If a refetch/resync dropped this open decision from the inbox list, fetch its
				// current state so an external answer or closure is never missed.
				lastCheckedInboxData = inbox.data;
				const seq = ++activeRequestSeq;
				void core
					.decision(id)
					.then((r) => {
						const currentTarget =
							selectedId ??
							pinnedId ??
							inbox.data?.items.find((x) => x.status === 'open')?.id ??
							null;
						if (seq !== activeRequestSeq || currentTarget !== id) return;
						syncSettledDecision(r.data);
					})
					.catch(() => {});
			}
			return;
		}
		seenInInboxId = fromList ? id : null;
		lastCheckedInboxData = inbox.data;
		decision = fromList ?? null;
		decisionLoadError = false;
		error = null;
		if (!fromList) {
			const seq = ++activeRequestSeq;
			void core
				.decision(id)
				.then((r) => {
					const currentTarget =
						selectedId ??
						pinnedId ??
						inbox.data?.items.find((x) => x.status === 'open')?.id ??
						null;
					if (seq !== activeRequestSeq || currentTarget !== id) return;
					decision = r.data;
					decisionLoadError = false;
				})
				.catch(() => {
					const currentTarget =
						selectedId ??
						pinnedId ??
						inbox.data?.items.find((x) => x.status === 'open')?.id ??
						null;
					if (seq !== activeRequestSeq || currentTarget !== id) return;
					decision = null;
					decisionLoadError = true;
				});
		} else {
			activeRequestSeq++;
		}
	});

	async function answer(payload: Record<string, unknown>, note: string) {
		if (!decision) return;
		const target = decision;
		sending = true;
		error = null;
		pinnedId = target.id;
		selfAnsweredIds[target.id] = true;
		try {
			const res = await core.answer(target, payload, note);
			decision = res.data.decision;
			if (inbox.data) {
				const wasOpen = inbox.data.items.some((x) => x.id === decision!.id && x.status === 'open');
				inbox.data.items = inbox.data.items.map((x) => (x.id === decision!.id ? decision! : x));
				if (wasOpen) {
					if (who === 'me') inbox.data.counts.me = Math.max(0, inbox.data.counts.me - 1);
					else if (who === 'team') inbox.data.counts.team = Math.max(0, inbox.data.counts.team - 1);
					if (inbox.data.counts.all !== undefined) {
						inbox.data.counts.all = Math.max(0, inbox.data.counts.all - 1);
					}
				}
			}
			window.dispatchEvent(new CustomEvent(WAITING_OPTIMISTIC_SETTLED_EVENT));
		} catch (e) {
			if (e instanceof ApiRequestError && e.code === 'INPUT_ALREADY_ANSWERED') {
				error = 'Someone answered this already.';
				const latest = (await core.decision(target.id)).data;
				decision = latest;
				if (inbox.data) {
					inbox.data.items = inbox.data.items.map((x) => (x.id === latest.id ? latest : x));
				}
			} else {
				delete selfAnsweredIds[target.id];
				error = e instanceof ApiRequestError ? e.message : 'The answer could not be sent.';
			}
		} finally {
			sending = false;
		}
	}

	function select(id: string) {
		pinnedId = null;
		const u = new URL(page.url.href);
		u.searchParams.set('d', id);
		void goto(u, { replace: true, reset: false });
		if (typeof window !== 'undefined' && window.innerWidth < 1024) {
			queueMicrotask(() => {
				detailEl?.scrollIntoView({ block: 'start', behavior: 'auto' });
			});
		}
	}

	function setWho(w: Whose) {
		pinnedId = null;
		seenInInboxId = null;
		lastCheckedInboxData = null;
		decision = null;
		error = null;
		for (const k of Object.keys(selfAnsweredIds)) delete selfAnsweredIds[k];
		const u = new URL(page.url.href);
		u.searchParams.delete('d');
		setWhose(u, w);
		void goto(u, { replace: true, reset: false });
	}

	function setMode(mode: 'one' | 'question') {
		if (mode === 'question') {
			void goto(`/waiting/questions${whoseQuery(who)}`);
		}
	}

	const pathLink = (d: Decision) =>
		hasTree() && spaceTree().get(d.spaceId) ? spaceHref(d.spaceId) : null;
</script>

<div
	class="mx-auto px-4 pt-8 pb-16 sm:px-8 {sidePreviewActive ? 'max-w-360' : 'max-w-page'}"
	data-testid="waiting-shell"
>
	<div class="flex flex-wrap items-center justify-between gap-3">
		<h1 id="inbox-title" class="page-heading">{heading}</h1>
		<Segmented
			label="View mode"
			value="one"
			onchange={setMode}
			options={[
				{ value: 'one', label: 'One by one' },
				{ value: 'question', label: 'By question' }
			]}
		/>
	</div>

	<div
		class="mt-4 grid grid-cols-1 gap-8 {sidePreviewActive
			? 'hitl-split-shell lg:gap-6'
			: 'lg:grid-cols-master-detail'}"
	>
		<section bind:this={listEl} aria-labelledby="inbox-title" data-testid="inbox">
			<div>
				<Segmented
					label="Whose"
					value={who}
					onchange={setWho}
					options={whoseOptions(inbox.data?.counts)}
				/>
			</div>
			{#if inbox.error && !inbox.data}
				<LoadError what="The inbox" onretry={() => void inbox.refresh()} />
			{/if}
			{#if inbox.data}
				{#if inbox.data.items.length === 0}
					<p class="mt-8 text-secondary" data-testid="inbox-empty">
						{nothingWaiting(who)}
					</p>
				{:else}
					{#if (who === 'all' ? inbox.data.counts.all : inbox.data.counts[who]) === 0}
						<!-- Everything here is answered: say so before the answered rows. -->
						<p class="mt-4 text-support text-secondary" data-testid="inbox-done">
							{nothingElseWaiting(who)}
						</p>
					{/if}
					<ul class="mt-4 rounded-container border border-hairline">
						{#each inbox.data.items as d (`${d.runId}:${d.id}`)}
							<li>
								<button
									type="button"
									aria-current={decision?.id === d.id ? 'true' : undefined}
									class="flex w-full items-start gap-3 border-t border-row px-4 py-3 text-left first:border-t-0 {decision?.id ===
									d.id
										? 'bg-selected'
										: 'hover:bg-tint'}"
									onclick={() => select(d.id)}
									data-testid="inbox-row"
									data-status={d.status}
								>
									<span
										class="mt-1.5 size-1.75 shrink-0 rounded-full {d.status === 'answered'
											? 'bg-ok'
											: d.status === 'closed'
												? 'bg-muted'
												: 'bg-waiting'}"
										aria-hidden="true"
									></span>
									<span class="min-w-0 flex-1">
										<span class="block font-medium">
											{d.question}{#if d.runLabel}<span class="font-normal text-secondary">
													{` · ${d.runLabel}`}
												</span>{/if}
										</span>
										{#if d.facts && d.facts.length > 0}
											<span
												class="mt-0.5 block truncate text-meta text-secondary"
												data-testid="inbox-row-facts"
											>
												{d.facts
													.slice(0, 2)
													.map((f) => `${f.label}: ${f.value}`)
													.join(' · ')}
											</span>
										{/if}
										<span class="block text-support text-muted">
											{[
												d.spacePath,
												d.status === 'answered'
													? `${d.answered ? answerWords(d.answered).label : 'Answered'}${personName(d.answered?.by) ? ` by ${personName(d.answered?.by)}` : ''}`
													: d.status === 'closed'
														? 'Closed'
														: ago(d.askedAt)
											]
												.filter(Boolean)
												.join(' · ')}
										</span>
									</span>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			{/if}
		</section>

		<section
			bind:this={detailEl}
			class="scroll-mt-4"
			aria-label="The decision"
			data-testid="decision"
		>
			{#if decisionLoadError && !decision}
				<LoadError what="This decision" onretry={() => retrySeq++} />
			{:else if decision}
				{#if decision.status !== 'open'}
					<button
						type="button"
						class="mb-3 inline-block text-support font-medium text-link hover:text-link-hover lg:hidden"
						onclick={() => listEl?.scrollIntoView({ block: 'start', behavior: 'smooth' })}
					>
						← Back to list
					</button>
				{/if}
				<DecisionView
					{decision}
					spaceHref={pathLink(decision)}
					timeZone={effectiveTimeZone()}
					{sending}
					{error}
					onsubmit={answer}
					onsidepreviewchange={(active: boolean) => {
						sidePreviewActive = active;
					}}
				/>
			{/if}
		</section>
	</div>
</div>

<style>
	@media (width >= 64rem) {
		.hitl-split-shell {
			grid-template-columns: 300px minmax(0, 1fr);
		}
	}
</style>
