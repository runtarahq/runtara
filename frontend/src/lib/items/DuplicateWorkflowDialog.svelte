<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';

	// Duplicate a workflow under a new name, in the same space, then open the copy in the editor.
	// Shared by the workflow's page and the editor's ⋯ menu (SYN-980).
	let {
		workflowId,
		name,
		spaceId,
		onclose
	}: {
		workflowId: string;
		name: string;
		spaceId: string | null | undefined;
		onclose: () => void;
	} = $props();

	// The name is the user's to edit from here on: seeded once from the original.
	// svelte-ignore state_referenced_locally
	let copyName = $state(`${name} (copy)`);
	let busy = $state(false);
	let error = $state<string | null>(null);

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (busy) return;
		const trimmed = copyName.trim();
		if (!trimmed) {
			error = 'Give the copy a name.';
			return;
		}
		busy = true;
		error = null;
		try {
			const res = await core.cloneWorkflow(workflowId, { name: trimmed, spaceId });
			onclose();
			notify({ tone: 'plain', title: `Duplicated as ${trimmed}`, text: null });
			void goto(`/workflows/${res.workflowId}/edit`);
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'It could not be duplicated.';
		} finally {
			busy = false;
		}
	}
</script>

<Dialog open={true} title="Duplicate workflow" {onclose}>
	<form class="mt-3 flex flex-col gap-3" onsubmit={submit}>
		<label class="flex flex-col gap-1.5">
			<span class="text-support font-medium">New workflow name</span>
			<input
				class="h-10 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
				bind:value={copyName}
				maxlength={120}
				data-testid="duplicate-workflow-name"
			/>
		</label>
		{#if error}
			<p class="text-support text-failed-text" role="alert">{error}</p>
		{/if}
		<div class="mt-2 flex justify-end gap-2">
			<Button variant="text" onclick={onclose} disabled={busy}>Cancel</Button>
			<Button
				variant="primary"
				type="submit"
				disabled={busy || !copyName.trim()}
				testid="confirm-duplicate-workflow"
			>
				{busy ? 'Duplicating…' : 'Duplicate'}
			</Button>
		</div>
	</form>
</Dialog>
