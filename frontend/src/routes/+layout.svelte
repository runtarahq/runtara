<script lang="ts">
	import './layout.css';
	import favicon from '#lib/assets/runtara-logo.svg';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { app, applyDocumentPreferences, hasTree, loadApp } from '#lib/app/app.svelte.js';
	import {
		canManageWorkspace,
		chooseAgain,
		session,
		sessionAuth,
		sessionConfig,
		signOut
	} from '#lib/app/session.svelte.js';
	import { liveClient } from '#lib/live/use-live.svelte.js';
	import Notices from '#lib/shell/Notices.svelte';
	import SessionGate from '#lib/shell/SessionGate.svelte';
	import Button from '#lib/ui/Button.svelte';
	import RuntaraLogo from '#lib/ui/RuntaraLogo.svelte';
	import type { LayoutProps } from './$types';

	let { children }: LayoutProps = $props();
	let loadedTenant = $state<string | null | undefined>(undefined);
	let loadSeq = 0;
	let retryCount = $state(0);

	const loaded = $derived(session.phase === 'ready' && loadedTenant === session.tenant);
	const setupDone = $derived(Boolean(app.setup?.finished || app.setup?.skipped));
	const setupBlockedForMember = $derived(
		loaded && Boolean(app.setup && !setupDone) && !canManageWorkspace()
	);
	const canSwitchWorkspace = $derived(
		sessionAuth()?.mode !== 'local' && !sessionConfig()?.tenantId
	);
	const canSignOut = $derived(Boolean(sessionAuth()?.canSignOut));

	// Keep document theme and density synchronized with user preferences and OS color-scheme changes.
	$effect(() => {
		const prefs = app.preferences;
		applyDocumentPreferences(prefs);
		if ((prefs?.theme ?? 'system') !== 'system') return;
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const mql = window.matchMedia('(prefers-color-scheme: dark)');
		const onChange = () => applyDocumentPreferences(app.preferences);
		mql.addEventListener('change', onChange);
		return () => mql.removeEventListener('change', onChange);
	});

	// Stop the SSE stream cleanly on route unmount or document navigation/unload.
	$effect(() => {
		const stopLive = () => {
			try {
				liveClient().stop();
			} catch {
				// Live client is not installed if auth init failed.
			}
		};
		window.addEventListener('beforeunload', stopLive);
		window.addEventListener('pagehide', stopLive);
		return () => {
			window.removeEventListener('beforeunload', stopLive);
			window.removeEventListener('pagehide', stopLive);
			stopLive();
		};
	});

	// Data loads, and live updates start, once the workspace is known — and reload if tenant switches.
	$effect(() => {
		void retryCount;
		if (session.phase !== 'ready') {
			loadedTenant = undefined;
			try {
				liveClient().stop();
			} catch {
				// Ignore if not installed
			}
			return;
		}
		const tenant = session.tenant;
		if (loadedTenant === tenant) return;
		const seq = ++loadSeq;
		try {
			liveClient().stop();
			if (!sessionConfig()?.headless) {
				liveClient().start();
			}
		} catch {
			// Ignore if not installed
		}
		void loadApp().then(() => {
			if (seq !== loadSeq) return;
			// Live updates need the server's spaces; a headless server may still have them.
			try {
				if (app.noSpaces) liveClient().stop();
				else if (sessionConfig()?.headless) liveClient().start();
			} catch {
				// Ignore if not installed
			}
			loadedTenant = tenant;
		});
	});

	// A workspace whose setup is not finished or skipped opens at setup for admins/owners (04).
	$effect(() => {
		if (!loaded || !app.setup || setupBlockedForMember) return;
		if (!setupDone && !page.url.pathname.startsWith('/welcome'))
			void goto('/welcome', { replace: true });
	});

	function retryLoad() {
		loadedTenant = undefined;
		retryCount += 1;
	}
</script>

<svelte:head>
	<link rel="icon" type="image/svg+xml" href={favicon} />
	<link rel="icon" type="image/png" href="/logo-icon.png" />
	<link rel="apple-touch-icon" href="/logo-icon.png" />
	<!-- Once the app is on screen, its top bar names each page. -->
	{#if session.phase !== 'ready' || (!page.route.id?.startsWith('/(app)') && !page.error)}
		<title>Runtara</title>
	{/if}
</svelte:head>

{#if session.phase !== 'ready' && session.phase !== 'starting'}
	<SessionGate />
{:else if app.error}
	<div class="min-h-screen bg-white">
		<header class="flex h-13 items-center px-3 sm:px-5">
			<RuntaraLogo size={22} />
		</header>
		<main class="mx-auto max-w-145 px-6 pt-12">
			<h1 class="page-heading">Runtara cannot be reached right now.</h1>
			<p class="mt-2.5 text-secondary">Check your connection, then try again.</p>
			<div class="mt-6 flex flex-wrap items-center gap-2">
				<Button variant="primary" onclick={retryLoad}>Try again</Button>
				{#if canSwitchWorkspace}
					<Button variant="secondary" onclick={() => void chooseAgain()}>Switch workspace</Button>
				{/if}
				{#if canSignOut}
					<Button variant="text" onclick={() => void signOut()}>Sign out</Button>
				{/if}
			</div>
		</main>
	</div>
{:else if setupBlockedForMember}
	<div class="min-h-screen bg-white">
		<header class="flex h-13 items-center px-3 sm:px-5">
			<RuntaraLogo size={22} />
		</header>
		<main class="mx-auto max-w-145 px-6 pt-12" data-testid="setup-waiting">
			<h1 class="page-heading">This workspace is still being set up.</h1>
			<p class="mt-2.5 text-secondary">
				An owner or admin needs to finish setting up {app.workspace?.name ?? 'this workspace'} before
				you can open it.
			</p>
			{#if canSwitchWorkspace || canSignOut}
				<div class="mt-6 flex flex-wrap items-center gap-2">
					{#if canSwitchWorkspace}
						<Button variant="secondary" onclick={() => void chooseAgain()}>Switch workspace</Button>
					{/if}
					{#if canSignOut}
						<Button variant="text" onclick={() => void signOut()}>Sign out</Button>
					{/if}
				</div>
			{/if}
		</main>
	</div>
{:else if loaded && hasTree() && app.setup && (setupDone || page.url.pathname.startsWith('/welcome'))}
	{@render children()}
{/if}
<Notices />
