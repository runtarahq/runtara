<script lang="ts">
	import type { Snippet } from 'svelte';

	// A small panel under its button (the filter builder, Group, Columns, a cell's list).
	// Closes on Escape or a click outside.
	let {
		open = $bindable(false),
		label,
		button,
		children,
		align = 'left',
		width = 320,
		pressed = false,
		testid,
		buttonClass = ''
	}: {
		open?: boolean;
		label: string;
		button: Snippet;
		children: Snippet;
		align?: 'left' | 'right';
		width?: number;
		pressed?: boolean;
		testid?: string;
		buttonClass?: string;
	} = $props();

	let root: HTMLDivElement | undefined = $state();
	let trigger: HTMLButtonElement | undefined = $state();
	let panel: HTMLDivElement | undefined = $state();
	let pos = $state<{ top?: number; bottom?: number; left: number } | null>(null);

	function place() {
		if (!trigger) return;
		const rect = trigger.getBoundingClientRect();
		const vw = window.innerWidth;
		const vh = window.innerHeight;
		const panelWidth = Math.min(width, vw - 32);
		const panelHeight = panel?.offsetHeight || 220;
		const rawLeft = align === 'right' ? rect.right - panelWidth : rect.left;
		const left = Math.max(16, Math.min(rawLeft, vw - panelWidth - 16));
		const roomBelow = vh - rect.bottom;
		if (roomBelow < Math.min(panelHeight + 16, 240) && rect.top > roomBelow) {
			pos = { bottom: vh - rect.top + 6, left };
		} else {
			pos = { top: rect.bottom + 6, left };
		}
	}

	$effect(() => {
		if (!open) {
			pos = null;
			return;
		}
		place();
		queueMicrotask(place);
		const down = (e: PointerEvent) => {
			if (root && !root.contains(e.target as Node)) open = false;
		};
		const key = (e: KeyboardEvent) => {
			if (e.key === 'Escape') {
				open = false;
				trigger?.focus();
			}
		};
		document.addEventListener('pointerdown', down);
		document.addEventListener('keydown', key);
		window.addEventListener('resize', place);
		window.addEventListener('scroll', place, true);
		return () => {
			document.removeEventListener('pointerdown', down);
			document.removeEventListener('keydown', key);
			window.removeEventListener('resize', place);
			window.removeEventListener('scroll', place, true);
		};
	});
</script>

<div class="relative inline-block" bind:this={root}>
	<button
		bind:this={trigger}
		type="button"
		class={buttonClass ||
			`inline-flex h-8 items-center gap-1.5 rounded-control border bg-white px-3 text-support font-medium whitespace-nowrap hover:bg-tint ${pressed ? 'border-ink' : 'border-hairline'}`}
		aria-expanded={open}
		aria-haspopup="dialog"
		onclick={() => (open = !open)}
		data-testid={testid}
	>
		{@render button()}
	</button>
	{#if open}
		<div
			bind:this={panel}
			role="dialog"
			aria-label={label}
			class="fixed z-50 max-h-dialog-body w-(--popover-width) max-w-viewport overflow-y-auto rounded-container border border-hairline bg-white p-3 text-support shadow-popover {pos
				? 'left-(--popover-left)'
				: ''} {pos?.top !== undefined ? 'top-(--popover-top)' : ''} {pos?.bottom !== undefined
				? 'bottom-(--popover-bottom)'
				: ''}"
			style:--popover-width="{width}px"
			style:--popover-left={pos ? `${pos.left}px` : undefined}
			style:--popover-top={pos?.top !== undefined ? `${pos.top}px` : undefined}
			style:--popover-bottom={pos?.bottom !== undefined ? `${pos.bottom}px` : undefined}
		>
			{@render children()}
		</div>
	{/if}
</div>
