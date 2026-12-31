<script lang="ts">
	import { dismiss, notices, pauseNotice, resumeNotice } from '#lib/app/notices.svelte.js';

	// Notices stack in the bottom-right corner (03). Errors are announced to screen readers.
	const tone = {
		plain: 'border-hairline',
		warning: 'border-waiting-border',
		error: 'border-failed-border'
	} as const;
	const dot = { plain: 'bg-border-focus', warning: 'bg-waiting', error: 'bg-failed' } as const;
</script>

<div
	class="pointer-events-none fixed right-4 bottom-4 z-50 flex max-h-viewport w-90 max-w-viewport flex-col gap-2 overflow-y-auto"
>
	{#each notices as n (n.id)}
		<div
			class="pointer-events-auto flex gap-3 rounded-container border bg-white p-3.5 text-support shadow-floating {tone[
				n.tone
			]}"
			role={n.tone === 'error' ? 'alert' : 'status'}
			data-testid="notice"
			onmouseenter={() => pauseNotice(n.id)}
			onmouseleave={() => resumeNotice(n.id)}
			onfocusin={() => pauseNotice(n.id)}
			onfocusout={() => resumeNotice(n.id)}
		>
			<span class="mt-1.25 size-1.75 shrink-0 rounded-full {dot[n.tone]}" aria-hidden="true"></span>
			<div class="min-w-0 flex-1">
				<p class="font-semibold">{n.title}</p>
				{#if n.text}<p class="mt-0.5 text-secondary">{n.text}</p>{/if}
				{#if n.action}
					{@const action = n.action}
					<button
						type="button"
						class="mt-1.5 inline-flex min-h-7 items-center font-medium link"
						data-testid="notice-action"
						onclick={() => {
							dismiss(n.id);
							action.run();
						}}
					>
						{action.label}
					</button>
				{/if}
			</div>
			<button
				type="button"
				class="inline-flex size-7 shrink-0 items-center justify-center self-start rounded text-muted hover:text-ink"
				aria-label="Dismiss"
				onclick={() => dismiss(n.id)}
			>
				<span aria-hidden="true">×</span>
			</button>
		</div>
	{/each}
</div>
