<script lang="ts">
	import type { SchemaField } from '#lib/api/types.js';
	import type { ConnectionOption } from './connection-options';
	import { isNeeded, isShown, orderedFields, type Drafts } from './run-inputs';
	import RunInputField from './RunInputField.svelte';

	// A run's inputs, one control each (run-inputs.ts): what the workflow must have first, the
	// rest under "More options". Run now and Studio's Test run both start runs with it.
	let {
		schema,
		drafts = $bindable(),
		errors,
		connections,
		disabled = false,
		moreOpen = $bindable(false),
		onedit
	}: {
		schema: Record<string, SchemaField>;
		/** The drafts, by field name; fields write into it. */
		drafts: Drafts;
		errors: Record<string, string>;
		connections: ConnectionOption[];
		disabled?: boolean;
		moreOpen?: boolean;
		onedit: (path: string) => void;
	} = $props();

	const fields = $derived(orderedFields(schema).filter(([, f]) => isShown(f, schema, drafts)));
	const needed = $derived(fields.filter(([, f]) => isNeeded(f, schema, drafts)));
	const optional = $derived(fields.filter(([, f]) => !isNeeded(f, schema, drafts)));
	// With nothing it must have, the options are the form: shown, not folded away.
	const showOptional = $derived(moreOpen || needed.length === 0);
</script>

{#each needed as [key, f] (key)}
	<RunInputField
		name={key}
		field={f}
		value={drafts[key]}
		onset={(v) => {
			drafts[key] = v;
		}}
		path={key}
		needed={true}
		{errors}
		{connections}
		{disabled}
		{onedit}
	/>
{/each}

{#if optional.length}
	{#if needed.length}
		<button
			type="button"
			class="flex items-center gap-1.5 self-start text-support text-secondary hover:text-ink"
			aria-expanded={showOptional}
			onclick={() => (moreOpen = !moreOpen)}
			data-testid="run-inputs-more"
		>
			<span aria-hidden="true">{showOptional ? '▾' : '▸'}</span>
			More options · {optional.length}
		</button>
	{/if}
	{#if showOptional}
		<div
			class="flex flex-col gap-4 {needed.length ? 'border-l border-hairline pl-4' : ''}"
			data-testid="run-inputs-optional"
		>
			{#each optional as [key, f] (key)}
				<RunInputField
					name={key}
					field={f}
					value={drafts[key]}
					onset={(v) => {
						drafts[key] = v;
					}}
					path={key}
					needed={false}
					{errors}
					{connections}
					{disabled}
					{onedit}
				/>
			{/each}
		</div>
	{/if}
{/if}
