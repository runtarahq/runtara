<script lang="ts">
	import type { Tone } from '#lib/api/types.js';

	// Status is always a coloured dot plus words, never colour alone (01).
	let {
		tone,
		text,
		emphasis = 'default',
		class: cls = ''
	}: {
		tone: Tone;
		text: string;
		emphasis?: 'default' | 'medium';
		class?: string;
	} = $props();

	const dot: Record<Tone, string> = {
		ok: 'bg-ok',
		waiting: 'bg-waiting',
		failed: 'bg-failed',
		running: 'bg-running',
		muted: 'bg-transparent border border-border-focus'
	};
	const words: Record<Tone, string> = {
		ok: 'text-ok-text',
		waiting: 'text-waiting-text',
		failed: 'text-failed-text',
		running: 'text-running-text',
		muted: 'text-muted'
	};
	const emphasisClass = $derived(emphasis === 'medium' ? 'text-support font-medium' : '');
</script>

<span
	class="inline-flex items-center gap-1.5 whitespace-nowrap {words[tone]} {emphasisClass} {cls}"
	data-tone={tone}
>
	<span class="size-1.75 shrink-0 rounded-full {dot[tone]}" aria-hidden="true"></span>
	<span>{text}</span>
</span>
