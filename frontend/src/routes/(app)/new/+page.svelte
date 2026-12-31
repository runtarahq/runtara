<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import { app } from '#lib/app/app.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import Placeholder from '#lib/ui/Placeholder.svelte';
	import NewWorkflow from '#lib/newflow/NewWorkflow.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import { defaultLispTemplate } from '#lib/studio/studio.svelte.js';
	import Button from '#lib/ui/Button.svelte';

	// Without spaces and starts (a headless server), a new workflow is a name and an empty
	// source. It is created when the person asks, never on page load, so reloading or coming
	// back to /new does not make another one.
	let creating = $state(false);
	let createError = $state<string | null>(null);
	let name = $state('');

	const blocked = $derived(!can('workflow:create'));

	$effect(() => {
		if (app.headless || blocked) setPage({ plain: [{ label: 'New workflow' }] });
	});

	async function createAndOpenStudio() {
		if (creating) return;
		creating = true;
		createError = null;
		const wfName = name.trim() || 'Untitled workflow';
		try {
			const created = await core.createWorkflow({
				name: wfName,
				description: '',
				lispSource: defaultLispTemplate(wfName)
			});
			await goto(`/workflows/${encodeURIComponent(created.id)}/edit`, { replace: true });
		} catch (err) {
			createError =
				err instanceof ApiRequestError ? err.message : 'The workflow could not be created.';
			creating = false;
		}
	}
</script>

{#if blocked}
	<!-- Making a workflow is refused to this role: say so here, not after the first click. -->
	<Placeholder
		title="You can see the workflows but not make them."
		note="Your role here is read-only for workflows. An owner or admin can change your role."
		links={[
			{ label: 'All workflows', href: '/library/workflows' },
			{ label: 'Go to the overview', href: '/' }
		]}
	/>
{:else if app.headless}
	<form
		class="mx-auto max-w-145 px-6 pt-12"
		data-testid="new-workflow-headless"
		onsubmit={(e) => {
			e.preventDefault();
			void createAndOpenStudio();
		}}
	>
		<h1 class="page-heading">New workflow</h1>
		<label for="new-workflow-name" class="mt-6 block text-support font-medium text-ink">Name</label>
		<input
			id="new-workflow-name"
			class="mt-1.5 w-full rounded-control border border-line bg-white px-3 py-2 text-ink"
			placeholder="Untitled workflow"
			autocomplete="off"
			bind:value={name}
		/>
		{#if createError}
			<p role="alert" class="mt-3 text-support text-failed-text">{createError}</p>
		{/if}
		<div class="mt-5">
			<Button type="submit" variant="primary" disabled={creating}>
				{creating ? 'Creating…' : 'Create and edit'}
			</Button>
		</div>
	</form>
{:else}
	<NewWorkflow
		spaceId={page.url.searchParams.get('space')}
		cut={page.url.searchParams.get('cut')}
	/>
{/if}
