<script lang="ts">
	import { monogram } from '#lib/domain/format.js';

	// A space's mark: its emoji icon when it has one, else two letters (05, 06).
	let {
		name,
		icon = null,
		size = 32
	}: { name: string; icon?: string | null; size?: number } = $props();
	// Two letters do not read below 24 px; one does.
	const small = $derived(size < 24);
</script>

<span
	class="inline-flex monogram-box shrink-0 items-center justify-center rounded-control border border-hairline bg-tint font-semibold text-secondary"
	style:--monogram-size="{size}px"
	style:--monogram-font="{Math.round(size * (icon ? 0.56 : small ? 0.5 : 0.36))}px"
	aria-hidden="true"
	data-testid="space-mark"
	data-icon={icon ?? undefined}
>
	{#if icon}
		<span class="leading-none">{icon}</span>
	{:else if !name.trim()}
		<span class="font-normal text-muted">+</span>
	{:else}
		{small ? monogram(name).charAt(0) : monogram(name)}
	{/if}
</span>
