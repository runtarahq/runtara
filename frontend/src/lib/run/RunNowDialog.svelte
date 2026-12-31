<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { RunPermissions } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { runLabelFromDraft } from '#lib/studio/inspector/records-words.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import {
		focusFirstProblem,
		loadConnectionOptions,
		usesConnections,
		type ConnectionOption
	} from './connection-options';
	import { checkInputs, initialDrafts, isNeeded, payloadOf, type Drafts } from './run-inputs';
	import { isUnbuiltWorkflowError, type RunPlan } from './run-plan';
	import RunInputsForm from './RunInputsForm.svelte';
	import RunPermissionsEditor from './RunPermissionsEditor.svelte';

	// Run now, for a workflow that takes inputs (audit H1): a form from what it says it takes,
	// checked before anything is sent. What it must have comes first; the rest waits under
	// "More options", left to the workflow's own defaults unless someone fills it in.
	let {
		open = $bindable(false),
		workflowId,
		workflowName,
		plan
	}: {
		open: boolean;
		workflowId: string;
		workflowName: string;
		plan: RunPlan;
	} = $props();

	let drafts = $state<Drafts>({});
	let errors = $state<Record<string, string>>({});
	let labelDraft = $state('');
	let labelError = $state<string | null>(null);
	let serverError = $state<string | null>(null);
	let sending = $state(false);
	let moreOpen = $state(false);
	let connections = $state<ConnectionOption[]>([]);
	let permissions = $state<RunPermissions | null>(null);

	// A fresh form each time it opens: the defaults the workflow gives, nothing left over.
	let lastPlan: RunPlan | null = null;
	$effect.pre(() => {
		if (!open || lastPlan === plan) return;
		lastPlan = plan;
		drafts = initialDrafts(plan.inputs);
		errors = {};
		labelDraft = '';
		labelError = null;
		serverError = null;
		moreOpen = false;
		permissions = null;
	});
	$effect(() => {
		if (!open) lastPlan = null;
	});

	// The connections a `connection` input can take: every one in the workspace.
	$effect(() => {
		if (!open || !usesConnections(plan.inputs)) return;
		void loadConnectionOptions(spaceTree().top.id).then(
			(c) => (connections = c),
			() => (connections = [])
		);
	});

	const neededCount = $derived(
		Object.values(plan.inputs).filter((f) => isNeeded(f, plan.inputs, drafts)).length
	);

	function onedit(path: string) {
		serverError = null;
		if (!Object.keys(errors).some((k) => k === path || k.startsWith(`${path}.`))) return;
		errors = Object.fromEntries(
			Object.entries(errors).filter(([k]) => k !== path && !k.startsWith(`${path}.`))
		);
	}

	/** The server's words, without its prefixes: "text is required" → "Text is required." */
	function serverWords(message: string): string {
		const s = message
			.replace(/^validation error:\s*/i, '')
			.replace(/^input validation failed:\s*/i, '')
			.trim();
		if (!s) return '';
		const out = s.charAt(0).toUpperCase() + s.slice(1);
		return /[.!?]$/.test(out) ? out : `${out}.`;
	}

	async function start(e: SubmitEvent) {
		e.preventDefault();
		if (sending) return;
		const label = runLabelFromDraft(labelDraft, plan.label.required);
		labelError = plan.label.asks ? (label.error ?? null) : null;
		errors = checkInputs(plan.inputs, drafts);
		const firstBad = Object.keys(errors)[0];
		if (firstBad) {
			// An error inside the folded options opens them, so it can be seen.
			const top = plan.inputs[firstBad.split('.')[0]];
			if (top && !isNeeded(top, plan.inputs, drafts)) moreOpen = true;
			focusFirstProblem(firstBad);
			return;
		}
		if (labelError) {
			document.getElementById('run-now-label')?.focus();
			return;
		}
		sending = true;
		serverError = null;
		try {
			const res = await core.executeWorkflow(
				workflowId,
				{
					inputs: { data: payloadOf(plan.inputs, drafts), variables: {} },
					...(plan.label.asks && label.runLabel ? { runLabel: label.runLabel } : {}),
					...(permissions ? { permissions } : {})
				},
				plan.version
			);
			open = false;
			void goto(`/runs/${encodeURIComponent(res.instanceId)}`);
		} catch (err) {
			serverError =
				err instanceof ApiRequestError && err.status === 403
					? `You can see ${workflowName} but not start it.`
					: err instanceof ApiRequestError &&
						  (err.status === 400 || err.status === 422) &&
						  isUnbuiltWorkflowError(err.message, err.code)
						? `${workflowName} did not build. Open it in the editor and fix its problems first.`
						: err instanceof ApiRequestError && err.status === 400
							? `${workflowName} did not accept these inputs. ${serverWords(err.message)}`.trim()
							: 'The run could not be started right now. Try again in a moment.';
		} finally {
			sending = false;
		}
	}
</script>

<Dialog bind:open title="Run {workflowName}" width={520}>
	<form class="mt-4 flex flex-col gap-4" onsubmit={start} novalidate data-testid="run-now-dialog">
		<p class="text-support text-secondary">
			{neededCount
				? `${workflowName} needs ${neededCount === 1 ? 'this' : 'these'} to start.`
				: `Everything here is optional: ${workflowName} uses its own defaults for what you leave empty.`}
		</p>

		{#if plan.label.asks}
			<div data-path="__label">
				<div class="mb-1 flex items-baseline gap-1 text-support">
					<label for="run-now-label" class="font-medium text-ink">Label</label>
					{#if !plan.label.required}<span class="text-muted">· optional</span>{/if}
				</div>
				<input
					id="run-now-label"
					class="h-9 w-full rounded-control border bg-white px-3 mono text-support text-ink {labelError
						? 'border-failed'
						: 'border-hairline focus:border-border-focus'}"
					placeholder="order-4711"
					autocomplete="off"
					spellcheck="false"
					aria-invalid={labelError ? 'true' : undefined}
					aria-describedby="run-now-label-hint"
					bind:value={labelDraft}
					oninput={() => (labelError = null)}
				/>
				<p
					id="run-now-label-hint"
					class="mt-1 text-meta {labelError ? 'text-failed-text' : 'text-muted'}"
				>
					{labelError ?? plan.label.hint}
				</p>
			</div>
		{/if}

		<RunInputsForm
			schema={plan.inputs}
			bind:drafts
			{errors}
			{connections}
			disabled={sending}
			bind:moreOpen
			{onedit}
		/>

		<div class="border-t border-row pt-3">
			<RunPermissionsEditor bind:value={permissions} disabled={sending} />
		</div>

		{#if serverError}
			<p class="text-support text-failed-text" role="alert" data-testid="run-now-error">
				{serverError}
			</p>
		{/if}

		<div class="flex justify-end gap-2 border-t border-row pt-3">
			<Button variant="text" onclick={() => (open = false)}>Cancel</Button>
			<Button variant="primary" type="submit" disabled={sending} testid="run-now-start">
				{sending ? 'Starting…' : 'Start the run'}
			</Button>
		</div>
	</form>
</Dialog>
