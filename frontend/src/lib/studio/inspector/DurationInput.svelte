<script lang="ts">
	// A duration in human units: a number and seconds / minutes / hours, kept as milliseconds.
	// A duration written as code (a value or a formula) is shown and edited as that code.
	import { untrack } from 'svelte';
	import {
		type DurationUnit,
		durationParts,
		durationToMs,
		isDurationExpression
	} from './panel-words';

	let {
		id,
		label,
		value = $bindable(''),
		placeholder = '',
		readonly = false,
		firstSetting = false,
		oninput,
		oncommit
	}: {
		id: string;
		label: string;
		/** Milliseconds as text ("60000"), code, or '' for none. */
		value: string;
		placeholder?: string;
		readonly?: boolean;
		firstSetting?: boolean;
		oninput?: () => void;
		oncommit?: () => void;
	} = $props();

	let amount = $state('');
	let unit = $state<DurationUnit>('seconds');
	let lastEmitted: string | null = null;

	const asCode = $derived(isDurationExpression(value));

	$effect.pre(() => {
		const v = value;
		if (v === lastEmitted) return;
		lastEmitted = null;
		const parts = durationParts(v.trim() === '' ? null : Number(v));
		amount = parts.amount;
		if (v.trim() !== '' || untrack(() => unit) === 'milliseconds') unit = parts.unit;
	});

	function emit() {
		const ms = durationToMs(amount, unit);
		const next = ms === null ? '' : String(ms);
		if (amount.trim() !== '' && ms === null) return;
		lastEmitted = next;
		value = next;
	}

	const units = $derived<DurationUnit[]>(
		unit === 'milliseconds'
			? ['milliseconds', 'seconds', 'minutes', 'hours']
			: ['seconds', 'minutes', 'hours']
	);
</script>

<div>
	<label for={id} class="mb-1 block text-meta text-secondary">{label}</label>
	{#if asCode}
		<input
			{id}
			type="text"
			disabled={readonly}
			bind:value
			oninput={() => oninput?.()}
			onblur={() => oncommit?.()}
			class="h-8 w-full rounded-control border border-line bg-white px-2.5 mono text-support text-ink disabled:bg-tint"
		/>
		<p class="mt-1 text-meta text-muted">Worked out when the step runs.</p>
	{:else}
		<div class="flex gap-2">
			<input
				{id}
				data-first-setting={firstSetting ? '' : undefined}
				type="text"
				inputmode="decimal"
				disabled={readonly}
				{placeholder}
				bind:value={amount}
				oninput={() => {
					emit();
					oninput?.();
				}}
				onblur={() => oncommit?.()}
				class="h-8 min-w-0 flex-1 rounded-control border border-line bg-white px-2.5 text-support text-ink disabled:bg-tint"
			/>
			<select
				aria-label="{label} unit"
				disabled={readonly}
				bind:value={unit}
				onchange={() => {
					emit();
					oncommit?.();
				}}
				class="h-8 w-28 rounded-control border border-line bg-white px-2 text-support text-ink disabled:bg-tint"
			>
				{#each units as u (u)}
					<option value={u}>{amount.trim() === '1' ? u.slice(0, -1) : u}</option>
				{/each}
			</select>
		</div>
	{/if}
</div>
