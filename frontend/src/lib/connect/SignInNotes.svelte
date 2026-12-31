<script lang="ts">
	import type { SignInFlow } from './sign-in.svelte';

	// Where a sign-in to an app is (SYN-982), under the button that started it.
	let {
		flow,
		app,
		saved = null
	}: {
		flow: SignInFlow;
		/** The app's name. */
		app: string;
		/** The connection already saved, when signing in is all that is left. */
		saved?: { id: string; title: string } | null;
	} = $props();
</script>

<div class="flex flex-col gap-1 text-support" aria-live="polite" data-testid="sign-in-notes">
	{#if flow.phase === 'starting' || flow.phase === 'signing-in'}
		<p class="text-secondary" data-testid="sign-in-waiting">
			Sign in to {app} in the window that opened, and allow Runtara in.
		</p>
	{:else if flow.phase === 'window-closed'}
		<p class="text-secondary" data-testid="sign-in-window-closed">
			The sign-in window closed or lost touch. If you are still signing in, finish there.
		</p>
	{:else if flow.error}
		<p class="text-failed-text" role="alert" data-testid="sign-in-error">{flow.error}</p>
		{#if flow.redirectUri}
			<p class="text-muted">
				If {app} says where it sends you back to is not allowed, add
				<code class="mono break-all text-ink">{flow.redirectUri}</code>
				to your app's redirect addresses, then sign in again.
			</p>
		{/if}
	{:else if flow.stopped}
		<p class="text-secondary" data-testid="sign-in-stopped">
			Not finished: the sign-in window was closed.
		</p>
	{/if}
	{#if saved && !flow.busy}
		<p class="text-muted" data-testid="sign-in-saved">
			<a class="link" href="/connections/{saved.id}">{saved.title}</a> is saved. Workflows can use it
			once you sign in.
		</p>
	{/if}
</div>
