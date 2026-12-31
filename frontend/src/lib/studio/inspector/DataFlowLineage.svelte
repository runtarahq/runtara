<script lang="ts">
	import { SvelteMap, SvelteSet } from 'svelte/reactivity';
	import type { DataFlowEdge, FlowGraphView, FlowNode } from '../types';
	import { stepName } from '../words';

	let {
		node,
		flowGraph,
		onSelectNode
	}: {
		node: FlowNode;
		flowGraph: FlowGraphView;
		onSelectNode: (nodeId: string) => void;
	} = $props();

	const nodeLabelById = $derived.by(() => {
		const map = new SvelteMap<string, string>();
		for (const n of flowGraph.nodes) {
			map.set(n.id, n.kind === 'Start' ? 'Workflow inputs' : stepName(n));
		}
		return map;
	});

	const producers = $derived.by(() => {
		const edges = flowGraph.dataFlowEdges ?? [];
		const seen = new SvelteSet<string>();
		const list: DataFlowEdge[] = [];
		for (const edge of edges) {
			if (edge.toNodeId !== node.id) continue;
			const key = `${edge.fromNodeId}::${edge.binding}`;
			if (seen.has(key)) continue;
			seen.add(key);
			list.push(edge);
		}
		return list;
	});

	const consumers = $derived.by(() => {
		const edges = flowGraph.dataFlowEdges ?? [];
		const seen = new SvelteSet<string>();
		const list: DataFlowEdge[] = [];
		for (const edge of edges) {
			if (edge.fromNodeId !== node.id) continue;
			const key = `${edge.toNodeId}::${edge.binding}`;
			if (seen.has(key)) continue;
			seen.add(key);
			list.push(edge);
		}
		return list;
	});
</script>

{#if producers.length > 0 || consumers.length > 0}
	<section class="border-t border-hairline px-4 py-3" aria-label="Where its values come from">
		<h3 class="mb-2 text-meta font-medium text-muted">Where its values come from and go</h3>

		{#if producers.length > 0}
			<div class="mb-2">
				<div class="mb-1 text-meta text-secondary">Uses values from</div>
				<div class="flex flex-wrap gap-1.5">
					{#each producers as edge (edge.id)}
						<button
							type="button"
							data-testid="inspector-lineage-chip"
							data-lineage-direction="producer"
							data-target-node-id={edge.fromNodeId}
							class="inline-flex items-center gap-1 rounded-full border border-dataflow-up-border bg-dataflow-up-surface px-2 py-0.5 text-meta font-medium text-link hover:bg-selected"
							onclick={() => onSelectNode(edge.fromNodeId)}
						>
							<span>←</span>
							<span>{nodeLabelById.get(edge.fromNodeId) ?? edge.fromNodeId}</span>
							<span class="text-secondary">› {edge.binding}</span>
						</button>
					{/each}
				</div>
			</div>
		{/if}

		{#if consumers.length > 0}
			<div>
				<div class="mb-1 text-meta text-secondary">Used by</div>
				<div class="flex flex-wrap gap-1.5">
					{#each consumers as edge (edge.id)}
						<button
							type="button"
							data-testid="inspector-lineage-chip"
							data-lineage-direction="consumer"
							data-target-node-id={edge.toNodeId}
							class="inline-flex items-center gap-1 rounded-full border border-dataflow-down-border bg-dataflow-down-surface px-2 py-0.5 text-meta font-medium text-waiting-strong hover:bg-waiting-surface"
							onclick={() => onSelectNode(edge.toNodeId)}
						>
							<span>→</span>
							<span>{nodeLabelById.get(edge.toNodeId) ?? edge.toNodeId}</span>
							<span class="text-secondary">uses {edge.binding}</span>
						</button>
					{/each}
				</div>
			</div>
		{/if}
	</section>
{/if}
