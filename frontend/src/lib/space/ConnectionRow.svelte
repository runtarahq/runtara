<script lang="ts">
	import { can } from '#lib/app/session.svelte.js';
	import type { ConnectionSummary } from '#lib/api/types.js';
	import { plural } from '#lib/domain/format.js';
	import Button from '#lib/ui/Button.svelte';
	import Status from '#lib/ui/Status.svelte';

	// One connection on an overview: title, where it lives and what uses it, a Connect button
	// while it waits for confirmation, then its status. The row wraps on narrow screens so the
	// status drops below the title instead of squeezing it.
	let {
		connection: c,
		where = '',
		usedByScope = '',
		connectSpace
	}: {
		connection: ConnectionSummary;
		/** Muted text right after the title, such as its space path or app. */
		where?: string;
		/** Words after the workflow count, such as "here and below". */
		usedByScope?: string;
		/** The space a pending connection is confirmed in; leave out to hide Connect. */
		connectSpace?: string;
	} = $props();

	const detail = $derived(
		(where ? ` · ${where}` : '') +
			` — used by ${plural(c.usedBy, 'workflow')}` +
			(usedByScope ? ` ${usedByScope}` : '')
	);
</script>

<li
	class="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-row px-4 py-2.5 text-support first:border-t-0"
	data-testid="connection-row"
>
	<span class="min-w-0 flex-1 truncate">
		<a
			class="inline-flex min-h-7 items-center font-medium hover:underline"
			href="/connections/{c.id}"
		>
			{c.title}
		</a><span class="text-muted">{detail}</span>
	</span>
	{#if connectSpace !== undefined && c.status === 'PENDING_CONFIRMATION' && can('connection:update')}
		<!-- A sign-in waiting for a member: confirmed on the connection's page (SYN-982). -->
		<Button href="/connections/{c.id}">Confirm…</Button>
	{/if}
	<span class="shrink-0 whitespace-nowrap sm:w-52.5">
		<Status tone={c.health.tone} text={c.health.text} />
	</span>
</li>
