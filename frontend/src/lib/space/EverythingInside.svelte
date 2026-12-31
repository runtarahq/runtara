<script lang="ts">
	import LoadError from '#lib/ui/LoadError.svelte';
	import { core } from '#lib/api/client.js';
	import type { Page, Scope, WorkflowSummary } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import WorkflowRows from './WorkflowRows.svelte';

	// Everything inside (06): every workflow at every depth, labelled with where it lives.
	let { scope }: { scope: Scope } = $props();
	const spaceName = $derived(spaceTree().get(scope.spaceId)?.name ?? '');

	const data = useLive<{ workflows: Page<WorkflowSummary> }>(() => ({
		topics: [topics.contentsDeep(scope)],
		load: async () => {
			const w = await core.workflows({
				spaceId: scope.spaceId,
				cut: scope.cut,
				deep: true,
				size: 200
			});
			return { data: { workflows: w.data }, cursor: w.cursor };
		},
		apply: () => REFETCH
	}));
</script>

{#if data.error && !data.data}
	<LoadError what="This list" onretry={() => void data.refresh()} />
{/if}
{#if data.data}
	<section class="mt-8" data-testid="everything-inside">
		{#if !data.data.workflows.content.length}
			<p class="text-secondary" data-testid="everything-empty">
				No workflows inside {spaceName} yet.
			</p>
		{:else}
			<h2 class="text-micro font-semibold tracking-eyebrow text-muted">
				WORKFLOWS · {data.data.workflows.totalElements}
			</h2>
			<WorkflowRows workflows={data.data.workflows.content} showWhere {spaceName} class="mt-2" />
		{/if}
	</section>
{/if}
