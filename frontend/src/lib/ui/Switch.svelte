<script lang="ts">
	let {
		checked = $bindable(false),
		label,
		onchange
	}: { checked: boolean; label: string; onchange?: (v: boolean) => void } = $props();
</script>

<label
	class="inline-flex cursor-pointer items-center gap-2 text-support text-secondary select-none"
>
	<button
		type="button"
		role="switch"
		aria-checked={checked}
		aria-label={label}
		class="relative h-4.5 w-7.5 rounded-full transition-colors {checked
			? 'bg-ink'
			: 'bg-border-strong'}"
		onclick={() => {
			checked = !checked;
			onchange?.(checked);
		}}
	>
		<span
			class="absolute top-0.5 size-3.5 rounded-full bg-white transition-all {checked
				? 'left-3.5'
				: 'left-0.5'}"
		></span>
	</button>
	<span>{label}</span>
</label>
