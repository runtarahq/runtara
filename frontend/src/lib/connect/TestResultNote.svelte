<script lang="ts">
	import type { ConnectionTestResult } from '#lib/api/types.js';
	import Status from '#lib/ui/Status.svelte';

	// What testing a connection found (SYN-981), in runtara's words.
	let {
		result,
		error = null
	}: {
		result: ConnectionTestResult | null;
		/** The test could not run (not testable, too soon after the last one, ...). */
		error?: string | null;
	} = $props();

	const HEADS: Record<ConnectionTestResult['result'], string> = {
		ok: 'It works',
		refused: 'The key was refused',
		unreachable: 'Could not reach it',
		failed: 'The test failed'
	};
	const TONES = {
		ok: 'ok',
		refused: 'failed',
		unreachable: 'waiting',
		failed: 'failed'
	} as const;
</script>

<div class="flex flex-col gap-0.5 text-support" aria-live="polite" data-testid="test-result">
	{#if result}
		<span data-result={result.result} data-testid="test-result-head">
			<Status tone={TONES[result.result]} text={HEADS[result.result]} />
		</span>
		<span class="text-secondary" data-testid="test-result-message">{result.message}</span>
	{:else if error}
		<span class="text-secondary" role="alert" data-testid="test-result-error">{error}</span>
	{/if}
</div>
