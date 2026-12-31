<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Id, WorkflowSummary } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';

	// Where a workflow lives (a space of the first dimension, or the top), and which spaces of
	// the other dimension it is also in ("Operations", in "North Grid" and "Coastal").
	let {
		workflow,
		onclose,
		ondone
	}: { workflow: WorkflowSummary; onclose: () => void; ondone?: (w: WorkflowSummary) => void } =
		$props();

	const tree = $derived(spaceTree());
	const first = $derived(tree.firstDimension());
	const other = $derived(tree.dimensions.find((d) => d.id !== first?.id) ?? null);
	const homes = $derived([
		tree.top,
		...tree.spaces
			.filter((s) => s.parentId !== null && s.dimensionId === (first?.id ?? null))
			.sort((a, b) => tree.fullPath(a.id).localeCompare(tree.fullPath(b.id)))
	]);
	const values = $derived(
		other
			? tree.spaces
					.filter((s) => s.parentId !== null && s.dimensionId === other.id)
					.sort((a, b) => tree.fullPath(a.id).localeCompare(tree.fullPath(b.id)))
			: []
	);

	let home = $state<Id>('');
	let tags = $state<Id[]>([]);
	let busy = $state(false);
	let error = $state<string | null>(null);
	$effect.pre(() => {
		home = workflow.spaceId;
		tags = [...workflow.tags];
	});
	const changed = $derived(
		home !== workflow.spaceId ||
			tags.length !== workflow.tags.length ||
			tags.some((t) => !workflow.tags.includes(t))
	);

	function toggle(id: Id, on: boolean) {
		tags = on ? [...tags, id] : tags.filter((t) => t !== id);
	}

	async function save() {
		if (!changed || busy) return;
		busy = true;
		error = null;
		try {
			const req: { spaceId?: string; tags?: string[] } = {};
			if (home !== workflow.spaceId) req.spaceId = home;
			if (tags.length !== workflow.tags.length || tags.some((t) => !workflow.tags.includes(t)))
				req.tags = tags;
			const w = await core.placeWorkflow(workflow.id, req);
			notify({
				tone: 'plain',
				title: `${workflow.name} moved`,
				text: `It lives in ${tree.fullPath(home) || tree.top.name}.`
			});
			ondone?.(w);
			onclose();
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'It could not be moved.';
		} finally {
			busy = false;
		}
	}
</script>

<Dialog open={true} title="Move {workflow.name}" {onclose}>
	<form
		class="mt-5 flex flex-col gap-4"
		onsubmit={(e) => {
			e.preventDefault();
			void save();
		}}
		data-testid="place-workflow"
	>
		<label class="flex flex-col gap-1.5 text-support">
			<span class="font-medium">Lives in</span>
			<select
				class="h-9 rounded-control border border-hairline bg-white px-2.5"
				bind:value={home}
				data-testid="place-home"
			>
				{#each homes as s (s.id)}
					<option value={s.id}>{s.id === tree.top.id ? tree.top.name : tree.fullPath(s.id)}</option>
				{/each}
			</select>
		</label>
		{#if other && values.length}
			<fieldset class="flex min-w-0 flex-col gap-1">
				<legend class="mb-1.5 text-support font-medium">
					Also in these {other.name.toLowerCase()}s
				</legend>
				<div class="max-h-60 overflow-y-auto rounded-control border border-hairline p-1">
					{#each values as v (v.id)}
						<label class="flex min-h-8 items-center gap-2 rounded-control px-2 py-1 hover:bg-tint">
							<input
								type="checkbox"
								checked={tags.includes(v.id)}
								onchange={(e) => toggle(v.id, e.currentTarget.checked)}
							/>
							<span class="min-w-0 truncate">{tree.fullPath(v.id)}</span>
						</label>
					{/each}
				</div>
			</fieldset>
		{/if}
		<p class="text-support text-muted">
			Its runs, starts and history stay with it. Links to it keep working.
		</p>
		{#if error}<p class="text-support text-failed-text" role="alert">{error}</p>{/if}
		<div class="flex justify-end gap-2">
			<Button variant="text" onclick={onclose}>Cancel</Button>
			<Button variant="primary" type="submit" disabled={!changed || busy} testid="place-save">
				Move
			</Button>
		</div>
	</form>
</Dialog>
