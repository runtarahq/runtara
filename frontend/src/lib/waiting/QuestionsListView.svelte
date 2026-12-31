<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { core } from '#lib/api/client.js';
	import type { DecisionQuestion } from '#lib/api/types.js';
	import { maskQuestionTemplate, questionHref, shortAge } from '#lib/domain/decisions.js';
	import { topics } from '#lib/domain/topics.js';
	import { minCursor, REFETCH } from '#lib/live/resource.js';
	import { useLive } from '#lib/live/use-live.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import {
		nothingWaiting,
		setWhose,
		whoseFrom,
		whoseHeading,
		whoseOptions,
		whoseQuery,
		whoseTopic,
		type Whose
	} from './whose';

	interface QuestionsData {
		items: DecisionQuestion[];
		counts: { me: number; team: number; all?: number };
	}

	const who = $derived<Whose>(whoseFrom(page.url.searchParams));
	const heading = $derived(whoseHeading(who));
	$effect(() => {
		setPage({ plain: [{ label: heading }] });
	});

	const live = useLive<QuestionsData>(() => {
		const w = who;
		return {
			topics: [topics.decisions(whoseTopic(w)), topics.waitingCount()],
			load: async () => {
				const [qRes, dRes] = await Promise.all([core.decisionQuestions(w), core.decisions(w)]);
				return {
					data: { items: qRes.data.items, counts: dRes.data.counts },
					cursor: minCursor(qRes.cursor, dRes.cursor)
				};
			},
			apply: (d, e) => {
				if (e.type === 'waiting.count') {
					if (w === 'all') return REFETCH;
					return { ...d, counts: { ...d.counts, ...e.data } };
				}
				if (
					e.type === 'decision.created' ||
					e.type === 'decision.answered' ||
					e.type === 'decision.closed'
				)
					return REFETCH;
				return d;
			}
		};
	});

	function setWho(w: Whose) {
		const u = new URL(page.url.href);
		setWhose(u, w);
		void goto(u, { replace: true, reset: false });
	}

	function setMode(mode: 'one' | 'question') {
		if (mode === 'one') {
			void goto(`/waiting${whoseQuery(who)}`);
		}
	}
</script>

<div class="mx-auto max-w-reading px-4 pt-8 pb-16 sm:px-8" data-testid="questions-list">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<h1 class="page-heading">{heading}</h1>
		<Segmented
			label="View mode"
			value="question"
			onchange={setMode}
			options={[
				{ value: 'one', label: 'One by one' },
				{ value: 'question', label: 'By question' }
			]}
		/>
	</div>

	<div class="mt-4">
		<Segmented
			label="Whose"
			value={who}
			onchange={setWho}
			options={whoseOptions(live.data?.counts)}
		/>
	</div>

	{#if live.error && !live.data}
		<LoadError what="Waiting questions" onretry={() => void live.refresh()} />
	{/if}

	{#if live.data}
		{#if live.data.items.length === 0}
			<p class="mt-8 text-secondary" data-testid="questions-empty">
				{nothingWaiting(who)}
			</p>
		{:else}
			<section class="mt-6" aria-label="Questions">
				<h2 class="text-micro font-semibold tracking-eyebrow text-muted uppercase">
					QUESTIONS · {live.data.items.length}
				</h2>
				<ul class="mt-2 rounded-container border border-hairline">
					{#each live.data.items as q (q.key)}
						<li class="border-t border-row first:border-t-0">
							<a
								href={questionHref(q.key, who)}
								class="flex items-center gap-3 px-4 py-3 text-left transition-colors hover:bg-tint"
								data-testid="question-row"
							>
								<span class="size-1.75 shrink-0 rounded-full bg-waiting" aria-hidden="true"></span>
								<span class="min-w-0 flex-1">
									<span class="block font-medium text-ink">
										{maskQuestionTemplate(q.question)}
									</span>
									<span class="block text-support text-muted">
										{[q.workflowName, q.spacePath].filter(Boolean).join(' · ')}
									</span>
								</span>
								<span class="hidden text-support text-muted sm:inline">
									oldest {shortAge(q.oldestAt)}
								</span>
								<span class="text-support font-medium text-waiting-text">
									{q.open} waiting
								</span>
								<span class="text-muted" aria-hidden="true">›</span>
							</a>
						</li>
					{/each}
				</ul>
			</section>
			<p class="mt-4 text-support text-muted">
				One row per question a workflow asks. Open one to answer many at once.
			</p>
		{/if}
	{/if}
</div>
