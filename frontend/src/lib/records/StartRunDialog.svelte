<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import type { RecordSettings } from './settings';
	import { recordSettings, startWords } from './settings';

	// Start a run for a label: it asks first, saying what will happen under the workflow's
	// settings (16, "A record"). Without a label given, the person names one.
	let {
		open = $bindable(false),
		workflowId,
		workflowName,
		label = null,
		inProgress = false,
		queued = 0,
		hasFinished = false,
		onstarted
	}: {
		open: boolean;
		workflowId: string;
		workflowName: string;
		label?: string | null;
		inProgress?: boolean;
		queued?: number;
		hasFinished?: boolean;
		onstarted?: (runId: string, label: string) => void;
	} = $props();

	let typed = $state('');
	let settings = $state<RecordSettings | null>(null);
	let read = $state(false);
	let sending = $state(false);
	let error = $state<string | null>(null);

	$effect(() => {
		if (!open || read) return;
		void recordSettings(workflowId).then((s) => {
			settings = s;
			read = true;
		});
	});

	const name = $derived((label ?? typed).trim());
	const words = $derived(
		name
			? startWords(read ? settings : null, { label: name, inProgress, queued, hasFinished })
			: 'The label names the record this run writes, like an order number. Runs with the same label update the same record.'
	);

	async function start() {
		if (!name || sending) return;
		sending = true;
		error = null;
		try {
			const r = await core.executeWorkflow(workflowId, { inputs: { data: {} }, runLabel: name });
			open = false;
			typed = '';
			onstarted?.(r.instanceId, name);
		} catch (e) {
			error =
				e instanceof ApiRequestError && e.status === 403
					? 'You can see this workflow but not start it.'
					: e instanceof ApiRequestError && e.status === 400
						? `${workflowName} did not accept this start. Check its inputs in the editor.`
						: 'The run could not be started right now. Try again in a moment.';
		} finally {
			sending = false;
		}
	}
</script>

<Dialog bind:open title={label ? `Start a run for ${label}?` : 'Start a run with a label'}>
	<form
		class="mt-3 flex flex-col gap-4 text-support"
		onsubmit={(e) => {
			e.preventDefault();
			void start();
		}}
		data-testid="start-run-dialog"
	>
		{#if !label}
			<label class="flex flex-col gap-1.5">
				<span class="font-medium">Label</span>
				<input
					class="h-9 rounded-control border border-hairline px-3 mono focus:border-border-focus"
					placeholder="order-4711"
					bind:value={typed}
					data-testid="start-label"
				/>
			</label>
		{/if}
		<p class="text-secondary" data-testid="start-words">{words}</p>
		{#if error}<p class="text-failed-text" role="alert">{error}</p>{/if}
		<div class="flex justify-end gap-2">
			<Button onclick={() => (open = false)}>Cancel</Button>
			<Button variant="primary" type="submit" disabled={!name || sending} testid="start-confirm">
				{sending ? 'Starting…' : 'Start the run'}
			</Button>
		</div>
	</form>
</Dialog>
