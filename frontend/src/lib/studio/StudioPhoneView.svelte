<script lang="ts">
	// The editor on a phone (audit item 10): editing needs a wider screen, so a phone reads the
	// workflow instead — its steps in words and its recent runs, each run opening its own page.
	import { core } from '#lib/api/client.js';
	import type { RunSummary } from '#lib/api/types.js';
	import Status from '#lib/ui/Status.svelte';
	import { runName, runStatusWords } from './run-words';
	import type { LispStudioState } from './studio.svelte';
	import type { FlowNode } from './types';
	import { cardName } from './canvas/card-words';
	import { kindWords } from './words';

	let { store }: { store: LispStudioState } = $props();

	const graph = $derived(store.flowGraph ?? store.lastValidFlowGraph);
	const version = $derived(store.publishedVersion ?? store.version);

	/** The steps in source order, nested under their boxes; joins are not steps. */
	const steps = $derived.by(() => {
		if (!graph) return [] as { node: FlowNode; depth: number }[];
		const byId = new Map(graph.nodes.map((n) => [n.id, n] as const));
		const depthOf = (n: FlowNode): number => {
			let d = 0;
			let cur = n.parentId ? byId.get(n.parentId) : undefined;
			while (cur && d < 20) {
				d += 1;
				cur = cur.parentId ? byId.get(cur.parentId) : undefined;
			}
			return d;
		};
		return graph.nodes
			.filter((n) => n.kind !== 'Merge')
			.map((n) => ({ node: n, depth: depthOf(n) }));
	});

	/** A step inside a box sits under it. */
	const INDENT = ['', 'pl-4', 'pl-8', 'pl-12'];

	function title(n: FlowNode): string {
		if (n.kind === 'Start') return 'Starts';
		if (n.kind === 'Finish') return 'Done';
		return cardName(n);
	}

	let runs = $state.raw<RunSummary[] | null>(null);
	let runsFailed = $state(false);

	$effect(() => {
		const wfId = store.workflowId;
		if (!wfId) {
			runs = [];
			return;
		}
		let cancelled = false;
		runsFailed = false;
		core
			.runs({ workflowId: wfId, size: 10 })
			.then((res) => {
				if (!cancelled) runs = res.data.content;
			})
			.catch(() => {
				if (!cancelled) {
					runs = [];
					runsFailed = true;
				}
			});
		return () => {
			cancelled = true;
		};
	});
</script>

<div class="flex min-h-0 flex-1 flex-col overflow-y-auto bg-white" data-testid="studio-phone">
	<header class="border-b border-hairline px-4 py-4">
		{#if store.workflowId}
			<a
				href="/workflows/{encodeURIComponent(store.workflowId)}"
				class="mb-2 inline-block text-support font-medium text-link hover:text-link-hover"
			>
				← Back to workflow
			</a>
		{/if}
		<h1 class="truncate text-lead font-semibold text-ink">{store.workflowName || 'Workflow'}</h1>
		<p class="mt-0.5 text-support text-secondary">
			{#if store.isDraft && store.publishedVersion !== null}
				Draft of v{store.publishedVersion} (v{store.version})
			{:else}
				Version {version}
			{/if}
		</p>
		<p
			class="mt-3 rounded-container border border-hairline bg-tint px-3 py-2 text-support text-secondary"
			data-testid="studio-phone-note"
		>
			Editing needs a wider screen.
		</p>
	</header>

	<section class="border-b border-hairline px-4 py-4" aria-labelledby="phone-steps-title">
		<h2 id="phone-steps-title" class="text-meta font-medium text-muted">Steps</h2>
		{#if store.hasSyntaxError && steps.length === 0}
			<p class="mt-2 text-support text-failed-text" role="alert">
				This draft has a syntax error and cannot be previewed until it is fixed on a wider screen.
			</p>
		{:else if steps.length === 0}
			<p class="mt-2 text-support text-secondary">No steps yet.</p>
		{:else}
			<ol class="mt-2 space-y-1.5" data-testid="studio-phone-steps">
				{#each steps as { node, depth } (node.id)}
					<li
						class="flex items-baseline gap-2 text-support {INDENT[
							Math.min(depth, INDENT.length - 1)
						]}"
						data-testid="studio-phone-step"
					>
						<span class="min-w-0 truncate font-medium text-ink">{title(node)}</span>
						{#if node.kind !== 'Start' && node.kind !== 'Finish' && kindWords(node.kind) !== title(node)}
							<span class="shrink-0 text-meta text-muted">{kindWords(node.kind)}</span>
						{/if}
					</li>
				{/each}
			</ol>
		{/if}
	</section>

	<section class="px-4 py-4" aria-labelledby="phone-runs-title">
		<h2 id="phone-runs-title" class="text-meta font-medium text-muted">Recent runs</h2>
		{#if runs === null}
			<p class="mt-2 text-support text-secondary">Loading runs…</p>
		{:else if runs.length === 0}
			<p class="mt-2 text-support text-secondary">
				{runsFailed ? 'The runs could not be loaded.' : 'No runs yet.'}
			</p>
		{:else}
			<ul class="mt-2 divide-y divide-row rounded-container border border-hairline">
				{#each runs as r (r.id)}
					{@const label = runStatusWords(r.status)}
					<li>
						<a
							href="/runs/{encodeURIComponent(r.id)}"
							class="flex items-center gap-3 px-3 py-2.5 text-support hover:bg-tint"
							data-testid="studio-phone-run"
						>
							<Status tone={label.tone} text={label.text} />
							<span class="min-w-0 flex-1 truncate text-secondary">{runName(r)}</span>
						</a>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>
