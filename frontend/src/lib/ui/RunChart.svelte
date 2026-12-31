<script lang="ts">
	// 24 hourly run counts; the current hour (last bar) in brand blue (05).
	let {
		series,
		height = 28,
		width = 120
	}: { series: number[]; height?: number; width?: number } = $props();

	const max = $derived(Math.max(1, ...series));
	const total = $derived(series.reduce((a, b) => a + b, 0));
	const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
	const tip = (v: number, i: number) => {
		const h = series.length - 1 - i;
		return `${plural(v, 'run')}, ${h === 0 ? 'this hour' : `${plural(h, 'hour')} ago`}`;
	};
	const gap = 1.5;
	const bar = $derived((width - gap * (series.length - 1)) / series.length);
</script>

{#if total === 0}
	<!-- No runs: keep the space, draw nothing, so an empty card doesn't look like broken data. -->
	<div
		style:--chart-w="{width}px"
		style:--chart-h="{height}px"
		class="h-(--chart-h) w-(--chart-w) max-w-full"
		aria-hidden="true"
	></div>
{:else}
	<svg
		{width}
		{height}
		viewBox="0 0 {width} {height}"
		role="img"
		aria-label="{total} {total === 1 ? 'run' : 'runs'} in the last 24 hours"
		class="block h-auto max-w-full"
	>
		{#each series as v, i (i)}
			{@const h = v === 0 ? 1.5 : Math.max(2, (v / max) * height)}
			<rect
				x={i * (bar + gap)}
				y={height - h}
				width={bar}
				height={h}
				rx="0.75"
				fill={v === 0 ? '#E4E4E7' : i === series.length - 1 ? 'var(--color-brand)' : '#C4C4CC'}
			>
				<title>{tip(v, i)}</title>
			</rect>
		{/each}
	</svg>
{/if}
