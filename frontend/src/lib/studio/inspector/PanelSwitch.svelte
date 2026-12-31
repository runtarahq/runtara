<script lang="ts">
	// A labelled switch that applies on change (spec 15: no Apply buttons).
	let {
		checked,
		label,
		hint = '',
		disabled = false,
		onchange
	}: {
		checked: boolean;
		label: string;
		hint?: string;
		disabled?: boolean;
		onchange: (next: boolean) => void;
	} = $props();
</script>

<div class="flex items-start justify-between gap-3">
	<div class="min-w-0">
		<div class="text-support text-ink">{label}</div>
		{#if hint}
			<div class="text-meta text-muted">{hint}</div>
		{/if}
	</div>
	<button
		type="button"
		role="switch"
		aria-checked={checked}
		aria-label={label}
		{disabled}
		onclick={() => onchange(!checked)}
		class="relative mt-0.5 h-4.5 w-7.5 shrink-0 rounded-full transition-colors disabled:opacity-50 {checked
			? 'bg-ink'
			: 'bg-border-strong'}"
	>
		<span
			class="absolute top-0.5 size-3.5 rounded-full bg-white transition-all {checked
				? 'left-3.5'
				: 'left-0.5'}"
		></span>
	</button>
</div>
