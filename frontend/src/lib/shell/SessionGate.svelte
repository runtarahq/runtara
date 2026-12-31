<script lang="ts">
	import RuntaraLogo from '#lib/ui/RuntaraLogo.svelte';
	import {
		chooseAgain,
		pickWorkspace,
		resolveWorkspace,
		session,
		sessionAuth,
		signOut
	} from '#lib/app/session.svelte.js';
	import { roleName } from '#lib/setup/copy.js';
	import Button from '#lib/ui/Button.svelte';

	// What shows instead of the app while the session is not ready (03).
	const auth = $derived(sessionAuth());
	const canSignOut = $derived(Boolean(auth?.canSignOut));
	// Who is signed in: the first thing to check when a workspace or invitation is refused.
	const who = $derived.by(() => {
		const u = auth?.user?.();
		return u?.email ?? u?.name ?? null;
	});
	const gateTitle = $derived(
		session.phase === 'pick'
			? 'Choose a workspace · Runtara'
			: session.phase === 'maintenance'
				? 'Updating · Runtara'
				: session.phase === 'tenant-not-ready'
					? 'Getting workspace ready · Runtara'
					: session.phase === 'no-access'
						? 'No workspace · Runtara'
						: session.phase === 'invitation-failed'
							? 'Invitation · Runtara'
							: session.phase === 'auth-failed'
								? 'Sign in · Runtara'
								: 'Runtara'
	);
</script>

<svelte:head>
	<title>{gateTitle}</title>
</svelte:head>

<div class="min-h-screen bg-white">
	<header class="flex h-13 items-center px-3 sm:px-5">
		<RuntaraLogo size={22} />
	</header>
	<main class="mx-auto max-w-145 px-6 pt-12" data-testid="session-gate" data-phase={session.phase}>
		{#if session.phase === 'misconfigured'}
			<h1 class="page-heading">Sign-in is not set up for this console.</h1>
			<p class="mt-2.5 text-secondary">
				Whoever runs Runtara here needs to give it the sign-in settings.
			</p>
		{:else if session.phase === 'auth-failed'}
			<h1 class="page-heading">Sign-in did not finish.</h1>
			<p class="mt-2.5 text-secondary">
				{session.authError ?? 'Your sign-in session could not be completed. Try again.'}
			</p>
			<div class="mt-8">
				<Button variant="primary" onclick={() => (location.href = '/')}>Sign in again</Button>
			</div>
		{:else if session.phase === 'maintenance'}
			<h1 class="page-heading">Runtara is being updated.</h1>
			<p class="mt-2.5 text-secondary">This page reloads on its own when it's back.</p>
		{:else if session.phase === 'tenant-not-ready'}
			<h1 class="page-heading">This workspace is still getting ready.</h1>
			<p class="mt-2.5 text-secondary">It should be ready in a few moments. Try again shortly.</p>
			<div class="mt-8 flex items-center gap-2">
				<Button
					variant="primary"
					onclick={() => void (session.picking ? chooseAgain() : resolveWorkspace())}
				>
					Try again
				</Button>
				{#if session.tenants.length > 1}
					<Button variant="secondary" onclick={() => void chooseAgain()}>Switch workspace</Button>
				{/if}
				{#if canSignOut}<Button variant="text" onclick={() => void signOut()}>Sign out</Button>{/if}
			</div>
		{:else if session.phase === 'pick'}
			<h1 class="page-heading">Choose a workspace</h1>
			<p class="mt-2.5 text-secondary">You can switch later from the menu under your initials.</p>
			<ul class="mt-6 rounded-container border border-hairline">
				{#each session.tenants as t (t.id)}
					<li>
						<button
							type="button"
							class="flex w-full items-center justify-between border-t border-row px-4 py-3 text-left first:border-t-0 hover:bg-tint"
							onclick={() => pickWorkspace(t.id)}
							aria-current={t.id === session.tenant ? 'true' : undefined}
							data-testid="workspace-option"
						>
							{#if t.name}<span>{t.name}</span>{:else}<span class="mono">{t.id}</span>{/if}
							<span class="text-support text-muted">
								{[t.role ? roleName(t.role) : null, t.id === session.tenant ? 'current' : null]
									.filter(Boolean)
									.join(' · ')}
							</span>
						</button>
					</li>
				{/each}
			</ul>
			{#if session.tenant || canSignOut}<div class="mt-6 flex items-center gap-2">
					{#if session.tenant}
						<Button
							variant="secondary"
							onclick={() => (session.phase = 'ready')}
							testid="cancel-switch"
						>
							Cancel
						</Button>
					{/if}
					{#if canSignOut}<Button variant="text" onclick={() => void signOut()}>
							Sign out
						</Button>{/if}
				</div>{/if}
		{:else if session.phase === 'no-access'}
			<h1 class="page-heading">You don't have a workspace here.</h1>
			<p class="mt-2.5 text-secondary">
				Ask an owner to invite you, or sign in with another account.
			</p>
			{#if who}<p class="mt-2 text-support text-muted" data-testid="signed-in-as">
					Signed in as {who}.
				</p>{/if}
			{#if canSignOut}<div class="mt-8">
					<Button variant="primary" onclick={() => void signOut()}>Sign out</Button>
				</div>{/if}
		{:else if session.phase === 'invitation-failed'}
			<h1 class="page-heading">This invitation can't be used.</h1>
			<p class="mt-2.5 text-secondary" data-testid="invitation-error">
				{session.invitationError} Ask whoever invited you to send a new one.
			</p>
			{#if who}<p class="mt-2 text-support text-muted" data-testid="signed-in-as">
					Signed in as {who}.
				</p>{/if}
			<div class="mt-8 flex items-center gap-2">
				<Button
					variant="primary"
					onclick={() => {
						session.invitationError = null;
						history.replaceState(null, '', '/');
						void resolveWorkspace();
					}}
				>
					Continue
				</Button>
				{#if canSignOut}<Button variant="text" onclick={() => void signOut()}>
						Sign in with another account
					</Button>{/if}
			</div>
		{:else if session.phase === 'lookup-failed'}
			<h1 class="page-heading">Your workspaces could not be loaded right now.</h1>
			<p class="mt-2.5 text-secondary">Check your connection and try again.</p>
			<div class="mt-8 flex items-center gap-2">
				<Button
					variant="primary"
					onclick={() => void (session.picking ? chooseAgain() : resolveWorkspace())}
				>
					Try again
				</Button>
				{#if session.tenant}
					<Button
						variant="secondary"
						onclick={() => (session.phase = 'ready')}
						testid="cancel-switch"
					>
						Cancel
					</Button>
				{/if}
				{#if canSignOut}<Button variant="text" onclick={() => void signOut()}>Sign out</Button>{/if}
			</div>
		{/if}
	</main>
</div>
