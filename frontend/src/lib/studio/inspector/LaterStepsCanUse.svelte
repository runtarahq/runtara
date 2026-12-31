<script lang="ts">
	// "Later steps can use" (spec 15): the step's outputs, named, each with its schema type and
	// its value from the run the panel is showing — or saying plainly that none was recorded.
	import type { RunStep } from '#lib/api/types.js';
	import { copyText } from '#lib/ui/clipboard.js';
	import type { FlowGraphView, FlowNode } from '../types';
	import { stepName } from '../words';
	import { readPath, stepOutputs, valueWords } from './panel-words';

	let {
		node,
		flowGraph,
		runStep
	}: {
		node: FlowNode;
		flowGraph: FlowGraphView;
		runStep?: RunStep;
	} = $props();

	const outputs = $derived(stepOutputs(node, flowGraph));
	const name = $derived(stepName(node));
	const bindingTarget = $derived.by(() => {
		if (node.detail.kind === 'start') return node.detail.dataParam || 'data';
		const firstWrite = node.writes?.find((w) => w && w !== '_');
		return firstWrite ?? null;
	});
	let copiedName = $state<string | null>(null);

	function exprForOutput(path: string[]): string | null {
		if (!bindingTarget) return null;
		if (path.length === 0) return bindingTarget;
		if (path.length === 1) return `(:${path[0]} ${bindingTarget})`;
		return `(get-in ${bindingTarget} [${path.map((p) => `:${p}`).join(' ')}])`;
	}

	async function copyExpr(outName: string, path: string[]) {
		const expr = exprForOutput(path);
		if (!expr) return;
		await copyText(expr);
		copiedName = outName;
		setTimeout(() => {
			if (copiedName === outName) copiedName = null;
		}, 1200);
	}

	function recorded(path: string[]): { has: boolean; text: string } {
		if (!runStep) return { has: false, text: '' };
		const v = path.length === 0 ? runStep.outputs : readPath(runStep.outputs, path);
		if (v === undefined) return { has: false, text: '' };
		return { has: true, text: valueWords(v) };
	}
</script>

{#if outputs.length > 0}
	<section
		class="px-4 py-3"
		aria-labelledby="later-steps-title"
		data-testid="inspector-later-steps"
	>
		<h3 id="later-steps-title" class="text-meta font-medium text-muted">Later steps can use</h3>
		<ul class="mt-2 space-y-1.5">
			{#each outputs as out (out.name)}
				{@const value = recorded(out.path)}
				{@const expr = exprForOutput(out.path)}
				<li
					data-testid="inspector-output"
					data-output-name={out.name}
					class="flex items-baseline justify-between gap-2 rounded-control bg-tint px-2.5 py-1.5 text-support"
					title={out.description}
				>
					<div class="flex min-w-0 items-baseline gap-1.5">
						<span class="min-w-0 truncate text-ink">{name} › {out.name}</span>
						{#if out.typeLabel}
							<span class="shrink-0 text-2xs text-muted">
								{out.typeLabel}{out.nullable ? ' · optional' : ''}
							</span>
						{/if}
					</div>
					<div class="flex min-w-0 shrink-0 items-baseline gap-2">
						<span class="max-w-36 truncate text-meta {value.has ? 'text-secondary' : 'text-muted'}">
							{value.has
								? value.text
								: runStep
									? 'not recorded in this run'
									: 'no value recorded yet'}
						</span>
						{#if expr && !runStep}
							<button
								type="button"
								class="text-2xs text-link hover:text-link-hover"
								title={`Copy ${expr}`}
								onclick={() => void copyExpr(out.name, out.path)}
							>
								{copiedName === out.name ? 'Copied' : 'Copy'}
							</button>
						{/if}
					</div>
				</li>
			{/each}
		</ul>
	</section>
{/if}
