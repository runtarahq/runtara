<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Decision } from '#lib/api/types.js';
	import { effectiveTimeZone } from '#lib/app/app.svelte.js';
	import { personName } from '#lib/app/people.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import {
		buildFormPayload,
		deadlineLine,
		validateFormValues,
		WAITING_OPTIMISTIC_SETTLED_EVENT,
		whenWords
	} from '#lib/domain/decisions.js';
	import Button from '#lib/ui/Button.svelte';
	import DecisionForm from '#lib/waiting/DecisionForm.svelte';

	// Waiting for your answer (16, "A record"): the question as the workflow asks it, its answers
	// as buttons, and once answered, what was said.
	let { decision, onanswered }: { decision: Decision; onanswered?: (label: string) => void } =
		$props();

	let sending = $state(false);
	let error = $state<string | null>(null);
	let answered = $state<string | null>(null);
	let latestDecision = $state<Decision | null>(null);
	let note = $state('');
	let values = $state<Record<string, unknown>>({});
	let showErrors = $state(false);
	const mayAnswer = $derived(can('workflow:execute'));
	const activeDecision = $derived(
		latestDecision && latestDecision.id === decision.id ? latestDecision : decision
	);
	const timeZone = $derived(effectiveTimeZone());
	const deadline = $derived(
		deadlineLine(
			activeDecision,
			(iso) => `${whenWords(iso, timeZone)}${timeZone ? ` ${timeZone}` : ''}`
		)
	);

	async function send(payload: Record<string, unknown>, label: string) {
		if (sending) return;
		sending = true;
		error = null;
		try {
			const trimmedNote = note.trim();
			if (trimmedNote) {
				await core.answer(activeDecision, payload, trimmedNote);
			} else {
				await core.answer(activeDecision, payload);
			}
			answered = label;
			window.dispatchEvent(new CustomEvent(WAITING_OPTIMISTIC_SETTLED_EVENT));
			onanswered?.(label);
		} catch (e) {
			if (e instanceof ApiRequestError && e.code === 'INPUT_ALREADY_ANSWERED') {
				error = 'Someone answered this already.';
				try {
					latestDecision = (await core.decision(activeDecision.id)).data;
				} catch {
					// Keep conflict message even if refresh fails.
				}
			} else {
				error =
					e instanceof ApiRequestError
						? e.message
						: 'The answer could not be sent right now. Try again in a moment.';
			}
		} finally {
			sending = false;
		}
	}
	const formErrors = $derived(
		activeDecision.answer.kind === 'form'
			? validateFormValues(activeDecision.answer.schema, values)
			: {}
	);
	function sendForm() {
		if (activeDecision.answer.kind !== 'form') return;
		showErrors = true;
		const payload = buildFormPayload(activeDecision.answer.schema, values);
		if (payload) void send(payload, '');
	}
</script>

{#if answered !== null || activeDecision.status === 'answered'}
	<div
		class="rounded-container border border-ok-border bg-ok-surface px-5 py-4 text-ok-text"
		role="status"
		data-testid="answered"
	>
		<span aria-hidden="true" class="mr-1 text-ok">✓</span>
		{#if answered !== null}
			{answered
				? `You answered “${answered}”. The run carries on from here.`
				: 'Answer sent. The run carries on from here.'}
		{:else}
			{personName(activeDecision.answered?.by) ?? 'Someone'} answered “{activeDecision.answered
				?.label ?? ''}”. The run carries on from here.
		{/if}
	</div>
{:else}
	<section
		class="rounded-container border border-waiting-border bg-waiting-surface px-5 py-4"
		aria-label="Waiting for your answer"
		data-testid="answer-card"
	>
		<p class="text-micro font-semibold tracking-eyebrow text-waiting-text">
			WAITING FOR YOUR ANSWER
		</p>
		<h2 class="mt-1.5 text-title font-semibold tracking-subhead" data-testid="question">
			{activeDecision.question}
		</h2>
		{#if activeDecision.why}<p class="mt-1 text-support text-secondary">
				{activeDecision.why}
			</p>{/if}
		{#if activeDecision.assignee?.kind === 'team'}
			<p class="mt-1 text-support text-muted">Waiting on {activeDecision.assignee.teamName}</p>
		{/if}
		{#if activeDecision.warning}
			<p
				class="mt-3 rounded-control border border-waiting-border bg-white px-3 py-2 text-support text-waiting-text"
				data-testid="decision-warning"
			>
				{activeDecision.warning}
			</p>
		{/if}
		{#if activeDecision.facts.length}
			<dl class="mt-3 grid grid-cols-kv-sm gap-x-4 gap-y-1 text-support sm:grid-cols-kv-md">
				{#each activeDecision.facts as f, i (i)}
					<dt class="text-muted">{f.label}</dt>
					<dd class="min-w-0 break-words">{f.value}</dd>
				{/each}
			</dl>
		{/if}
		{#if !mayAnswer}
			<p class="mt-4 text-support text-secondary">You can see this question but not answer it.</p>
		{:else}
			{#if activeDecision.answer.kind === 'choice'}
				{@const ans = activeDecision.answer}
				<div class="mt-4 flex flex-wrap gap-2.5" role="group" aria-label="Answers">
					{#each ans.options as o, i (i)}
						<button
							type="button"
							class="flex max-w-72 min-w-40 flex-col items-start rounded-container border border-waiting-border bg-white px-3.5 py-2.5 text-left hover:border-waiting disabled:opacity-60"
							disabled={sending}
							onclick={() => void send({ [ans.field]: o.value }, o.label)}
							data-testid="answer-option"
						>
							<span class="text-support font-semibold">{o.label}</span>
							{#if o.effect}<span class="mt-0.5 text-meta text-secondary">{o.effect}</span>{/if}
						</button>
					{/each}
				</div>
			{:else}
				<DecisionForm
					schema={activeDecision.answer.schema}
					bind:values
					errors={formErrors}
					{showErrors}
					disabled={sending}
				/>
			{/if}
			<label class="mt-4 flex flex-col gap-1">
				<span class="text-meta font-medium text-secondary">
					Note <span class="font-normal text-muted">(optional, kept with the run)</span>
				</span>
				<textarea
					maxlength={2000}
					disabled={sending}
					rows={2}
					class="rounded-control border border-waiting-border bg-white px-3 py-1.5 text-support"
					bind:value={note}></textarea>
			</label>
			{#if activeDecision.answer.kind === 'form'}
				<div class="mt-4">
					<Button variant="primary" disabled={sending} onclick={sendForm}>Send the answer</Button>
				</div>
			{/if}
		{/if}
		{#each deadline as line (line)}
			<p class="mt-3 text-meta text-muted" data-testid="deadline">{line}</p>
		{/each}
		{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}
	</section>
{/if}
