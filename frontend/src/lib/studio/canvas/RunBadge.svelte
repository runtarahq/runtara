<script lang="ts">
	// A step in a run: its status as a dot, and its time (spec 15, "A run on the canvas").
	import type { RunStep } from '#lib/api/types.js';
	import { stepStatusWords, stepTime } from '../run-words';

	let { step, class: cls = '' }: { step: RunStep; class?: string } = $props();

	const label = $derived(stepStatusWords(step.status));
	const dot: Record<string, string> = {
		ok: 'bg-ok',
		waiting: 'bg-waiting',
		failed: 'bg-failed',
		running: 'bg-running',
		muted: 'border border-border-focus bg-transparent'
	};
	const words: Record<string, string> = {
		ok: 'text-secondary',
		waiting: 'text-waiting-text',
		failed: 'text-failed-text',
		running: 'text-running-text',
		muted: 'text-muted'
	};
</script>

<span
	data-testid="studio-node-run-badge"
	data-status={step.status}
	title={label.text}
	class="inline-flex shrink-0 items-center gap-1.5 text-meta whitespace-nowrap tabular-nums {words[
		label.tone
	]} {cls}"
>
	<span class="size-1.75 shrink-0 rounded-full {dot[label.tone]}" aria-hidden="true"></span>
	<span>{stepTime(step)}</span>
	{#if step.iterationStats && step.iterationStats.total > 1}
		<span
			class="rounded bg-row-2 px-1 text-2xs font-medium text-secondary"
			data-testid="studio-node-run-iterations"
		>
			×{step.iterationStats.total}
		</span>
	{/if}
</span>
