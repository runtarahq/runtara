<script lang="ts">
	import { app } from '#lib/app/app.svelte.js';
	import { session } from '#lib/app/session.svelte.js';

	// `startsIn`: the space the invitation said they work in, when this is it.
	let { startsIn = null }: { startsIn?: string | null } = $props();

	// A one-time welcome for someone who did not set the workspace up: who they are here and
	// where things are. Hidden for good once closed (kept on this device).
	const key = $derived(`runtara.welcomed.${session.tenant ?? ''}.${session.me?.user_id ?? ''}`);
	let closed = $state(false);
	const seen = $derived.by(() => {
		try {
			return localStorage.getItem(key) === '1';
		} catch {
			return false;
		}
	});
	function close() {
		closed = true;
		try {
			localStorage.setItem(key, '1');
		} catch {
			// Private mode: closed for this visit only.
		}
	}
	const ROLE: Record<string, string> = {
		owner: 'an owner',
		admin: 'an admin',
		member: 'a member',
		viewer: 'a viewer'
	};
	const DOES: Record<string, string> = {
		owner: 'You can change everything here, including who is in it.',
		admin: 'You can change everything here, including who is in it.',
		member: 'You can build and run workflows and answer questions.',
		viewer: 'You can see everything here; you change nothing.'
	};
	const role = $derived(session.me?.role ?? 'member');
</script>

{#if !closed && !seen}
	<section
		class="mt-8 rounded-container border border-hairline px-5 py-4"
		aria-labelledby="welcome-title"
		data-testid="welcome"
	>
		<div class="flex items-start justify-between gap-4">
			<div>
				<h2 id="welcome-title" class="font-semibold">
					{startsIn
						? `Welcome to ${app.workspace?.name}. You start in ${startsIn}.`
						: `Welcome to ${app.workspace?.name}.`}
				</h2>
				<p class="mt-1 text-support text-secondary">
					You're {ROLE[role] ?? 'a member'} here. {DOES[role] ?? DOES.member}
				</p>
				<div class="mt-3 flex flex-wrap gap-x-5 gap-y-1 text-support">
					<a class="link" href="/waiting">Questions waiting for you</a>
					<a class="link" href="/activity">What ran today</a>
					<a class="link" href="/library/workflows">All workflows</a>
					<a class="link" href="/settings/members">Who is here</a>
				</div>
			</div>
			<button
				type="button"
				class="inline-flex size-7 shrink-0 items-center justify-center rounded text-title leading-none text-muted hover:text-ink"
				aria-label="Close the welcome"
				onclick={close}
			>
				<span aria-hidden="true">×</span>
			</button>
		</div>
	</section>
{/if}
