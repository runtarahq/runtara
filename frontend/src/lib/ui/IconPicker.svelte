<script lang="ts">
	import { parseIcon, SUGGESTED_ICONS } from '#lib/domain/icon.js';
	import Monogram from './Monogram.svelte';

	// Choosing a space's icon (06): a short set to click, any emoji to type or paste,
	// and the letters back. The button shows the current mark.
	let {
		name,
		icon,
		size = 36,
		onpick
	}: {
		name: string;
		icon: string | null;
		size?: number;
		onpick: (icon: string | null) => void;
	} = $props();

	let open = $state(false);
	let typed = $state('');
	let rootEl: HTMLDivElement | undefined = $state();
	let triggerEl: HTMLButtonElement | undefined = $state();
	let popoverEl: HTMLDivElement | undefined = $state();

	const parsed = $derived(parseIcon(typed));
	const invalid = $derived(typed.trim() !== '' && !parsed.ok);

	function closeAndRestore() {
		open = false;
		triggerEl?.focus();
	}

	function pick(v: string | null) {
		open = false;
		typed = '';
		onpick(v);
		triggerEl?.focus();
	}

	function onKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && open) {
			e.preventDefault();
			e.stopPropagation();
			closeAndRestore();
		}
	}

	$effect(() => {
		if (!open) return;
		const onDocPointerDown = (e: PointerEvent) => {
			if (!rootEl?.contains(e.target as Node)) {
				open = false;
			}
		};
		document.addEventListener('pointerdown', onDocPointerDown);
		queueMicrotask(() => {
			popoverEl?.querySelector<HTMLElement>('button, input')?.focus();
		});
		return () => {
			document.removeEventListener('pointerdown', onDocPointerDown);
		};
	});
</script>

<div bind:this={rootEl} class="relative shrink-0" onkeydowncapture={onKey}>
	<button
		bind:this={triggerEl}
		type="button"
		class="rounded-control outline-offset-2 hover:opacity-80"
		aria-haspopup="dialog"
		aria-expanded={open}
		onclick={() => (open = !open)}
		data-testid="icon-button"
	>
		<Monogram {name} {icon} {size} />
		<span class="sr-only">Change icon</span>
	</button>
	{#if open}
		<div
			bind:this={popoverEl}
			class="absolute top-full left-0 z-50 mt-1.5 w-67 rounded-container border border-hairline bg-white p-3 shadow-popover"
			role="dialog"
			aria-label="Icon"
			data-testid="icon-picker"
		>
			<div class="grid grid-cols-8 gap-0.5">
				{#each SUGGESTED_ICONS as e (e)}
					<button
						type="button"
						class="flex size-7 items-center justify-center rounded-control text-title hover:bg-row aria-pressed:bg-row-2"
						aria-pressed={e === icon}
						aria-label={e}
						onclick={() => pick(e)}
					>
						{e}
					</button>
				{/each}
			</div>
			<div class="mt-3 flex gap-2">
				<input
					class="h-8 min-w-0 flex-1 rounded-control border border-hairline px-2.5 text-support focus:border-border-focus"
					placeholder="Or type any emoji"
					aria-label="Any emoji"
					aria-invalid={invalid}
					bind:value={typed}
					onkeydown={(e) => {
						if (e.key === 'Enter') {
							e.preventDefault();
							if (parsed.ok && parsed.icon) pick(parsed.icon);
						}
					}}
					data-testid="icon-input"
				/>
				<button
					type="button"
					class="h-8 rounded-control border border-hairline px-2.5 text-support hover:bg-row disabled:opacity-50"
					disabled={!parsed.ok || !parsed.icon}
					onclick={() => {
						if (parsed.ok && parsed.icon) pick(parsed.icon);
					}}
				>
					Use
				</button>
			</div>
			{#if invalid}
				<p class="mt-1.5 text-meta text-waiting-text" role="alert">An icon is one emoji.</p>
			{/if}
			{#if icon}
				<button
					type="button"
					class="mt-2.5 text-support text-secondary hover:text-ink"
					onclick={() => pick(null)}
					data-testid="icon-clear"
				>
					Use letters instead
				</button>
			{/if}
		</div>
	{/if}
</div>
