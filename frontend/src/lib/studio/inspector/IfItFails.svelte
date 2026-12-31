<script lang="ts">
	// "If it fails" (spec 15): how many times to try again, how long between, and a time limit,
	// in human units. Closed by default with the policy as one line.
	import type { Snippet } from 'svelte';
	import { durationWords } from '../words';
	import DurationInput from './DurationInput.svelte';
	import PanelSection from './PanelSection.svelte';
	import { FIELD_CLASS, HINT_CLASS, LABEL_CLASS, parseMs, triesWords } from './panel-words';

	let {
		idPrefix,
		retries = $bindable(''),
		retryDelay = $bindable(''),
		timeLimit = $bindable(''),
		showRetries = true,
		showTimeLimit = true,
		defaultRetries = 'none',
		readonly = false,
		oninput,
		oncommit,
		children
	}: {
		idPrefix: string;
		retries?: string;
		retryDelay?: string;
		timeLimit?: string;
		showRetries?: boolean;
		showTimeLimit?: boolean;
		/** What happens when retries is left empty: "3", "none". */
		defaultRetries?: string;
		readonly?: boolean;
		oninput: () => void;
		oncommit: () => void;
		children?: Snippet;
	} = $props();

	const summary = $derived.by(() => {
		const r = retries.trim() === '' ? null : Number(retries);
		const words = triesWords({
			maxRetries: showRetries && r !== null && Number.isFinite(r) ? r : null,
			retryDelayMs: parseMs(retryDelay),
			timeoutMs: showTimeLimit ? parseMs(timeLimit) : null,
			durationWords
		});
		if (words === 'stops the run' && showRetries && defaultRetries !== 'none') {
			return `${defaultRetries} retries · default`;
		}
		return words;
	});

	let open = $state(false);
</script>

<PanelSection title="If it fails" collapsible bind:open {summary} testid="inspector-if-it-fails">
	{#if showRetries}
		<div class="grid grid-cols-2 gap-2">
			<div>
				<label for="{idPrefix}-retries" class={LABEL_CLASS}>Tries again</label>
				<input
					id="{idPrefix}-retries"
					type="text"
					inputmode="numeric"
					disabled={readonly}
					placeholder={defaultRetries === 'none' ? 'no' : `${defaultRetries} (default)`}
					bind:value={retries}
					{oninput}
					onblur={oncommit}
					class={FIELD_CLASS}
				/>
				<p class={HINT_CLASS}>times</p>
			</div>
			<DurationInput
				id="{idPrefix}-retry-delay"
				label="Time between tries"
				bind:value={retryDelay}
				{readonly}
				{oninput}
				{oncommit}
			/>
		</div>
	{/if}
	{#if showTimeLimit}
		<DurationInput
			id="{idPrefix}-time-limit"
			label="Time limit"
			placeholder="none"
			bind:value={timeLimit}
			{readonly}
			{oninput}
			{oncommit}
		/>
	{/if}
	{@render children?.()}
</PanelSection>
