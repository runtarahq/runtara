<script lang="ts" generics="V extends string">
	// A small segmented control ("All · 14 / Needs attention · 7", "Cards / Table").
	let {
		options,
		value = $bindable(),
		label,
		onchange
	}: {
		options: { value: V; label: string; title?: string }[];
		value: V;
		label: string;
		onchange?: (v: V) => void;
	} = $props();

	let buttons = $state<(HTMLButtonElement | undefined)[]>([]);
	const selectedIndex = $derived(
		Math.max(
			0,
			options.findIndex((o) => o.value === value)
		)
	);

	function selectAt(index: number) {
		const opt = options[index];
		if (!opt) return;
		value = opt.value;
		onchange?.(opt.value);
		buttons[index]?.focus();
	}

	function onKeyDown(e: KeyboardEvent, index: number) {
		if (!options.length) return;
		let next: number | null = null;
		if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
			next = (index + 1) % options.length;
		} else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
			next = (index - 1 + options.length) % options.length;
		} else if (e.key === 'Home') {
			next = 0;
		} else if (e.key === 'End') {
			next = options.length - 1;
		}
		if (next !== null) {
			e.preventDefault();
			selectAt(next);
		}
	}
</script>

<div
	role="radiogroup"
	aria-label={label}
	class="inline-flex rounded-control border border-hairline bg-tint p-0.5"
>
	{#each options as o, i (o.value)}
		<button
			bind:this={buttons[i]}
			type="button"
			role="radio"
			aria-checked={value === o.value}
			title={o.title}
			tabindex={selectedIndex === i ? 0 : -1}
			class="h-7 rounded-control px-2.5 text-support whitespace-nowrap {value === o.value
				? 'bg-white font-medium text-ink ring-1 ring-hairline'
				: 'text-secondary hover:text-ink'}"
			onclick={() => {
				value = o.value;
				onchange?.(o.value);
			}}
			onkeydown={(e) => onKeyDown(e, i)}
		>
			{o.label}
		</button>
	{/each}
</div>
