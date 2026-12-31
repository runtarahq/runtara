<script lang="ts">
	// Help & docs (SYN-970): the product's documentation, in a new tab.
	const DOCS_URL = 'https://runtara.com/docs/runtara-platform';
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { app } from '#lib/app/app.svelte.js';
	import {
		chooseAgain,
		session,
		sessionAuth,
		sessionConfig,
		signOut
	} from '#lib/app/session.svelte.js';
	import { roleName } from '#lib/setup/copy.js';

	// The menu under the avatar (03): who is signed in, and the few account actions there are.
	let open = $state(false);
	let triggerEl: HTMLButtonElement | undefined = $state();
	let menuEl: HTMLDivElement | undefined = $state();
	const name = $derived(session.me?.name ?? app.workspace?.me.name ?? null);
	const email = $derived(session.me?.email ?? null);
	const workspaceLabel = $derived(app.workspace?.name ?? session.tenant);
	const initials = $derived(
		name
			? name
					.split(/\s+/)
					.map((w) => w[0])
					.slice(0, 2)
					.join('')
					.toUpperCase()
			: (app.workspace?.me.initials ?? '·')
	);
	// Switching needs somewhere to switch to.
	const canSwitch = $derived(
		sessionAuth()?.mode !== 'local' && !sessionConfig()?.tenantId && session.tenants.length > 1
	);
	const canSignOut = $derived(Boolean(sessionAuth()?.canSignOut));

	let lastPath = untrack(() => page.url.pathname);
	$effect(() => {
		const next = page.url.pathname;
		if (next !== lastPath) {
			lastPath = next;
			open = false;
		}
	});

	function closeAndRestore() {
		open = false;
		triggerEl?.focus();
	}

	function onKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && open) {
			e.preventDefault();
			e.stopPropagation();
			closeAndRestore();
		}
	}

	function onMenuKey(e: KeyboardEvent) {
		const items = [...(menuEl?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
		if (!items.length) return;
		const idx = items.indexOf(document.activeElement as HTMLElement);
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			items[(idx + 1) % items.length]?.focus();
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			items[(idx - 1 + items.length) % items.length]?.focus();
		} else if (e.key === 'Home') {
			e.preventDefault();
			items[0]?.focus();
		} else if (e.key === 'End') {
			e.preventDefault();
			items[items.length - 1]?.focus();
		} else if (e.key === 'Tab') {
			open = false;
		}
	}

	$effect(() => {
		if (!open) return;
		queueMicrotask(() => {
			menuEl?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
		});
	});
</script>

<svelte:window onkeydown={onKey} />

<div class="relative">
	<button
		bind:this={triggerEl}
		type="button"
		class="inline-flex size-7 items-center justify-center rounded-full bg-row-2 text-micro font-semibold text-secondary hover:bg-row"
		aria-haspopup="menu"
		aria-expanded={open}
		onclick={() => (open = !open)}
		data-testid="avatar"
	>
		{initials}<span class="sr-only">, account menu</span>
	</button>
	{#if open}
		<button
			type="button"
			tabindex="-1"
			class="fixed inset-0 z-40 cursor-default"
			aria-label="Close the menu"
			onclick={closeAndRestore}
		></button>
		<div
			bind:this={menuEl}
			class="absolute top-9 right-0 z-50 w-60 rounded-container border border-hairline bg-white p-1.5 text-support shadow-popover"
			role="menu"
			aria-label="Account menu"
			tabindex="-1"
			onkeydown={onMenuKey}
			data-testid="profile-menu"
		>
			<div class="px-2.5 py-2">
				{#if name}<p class="font-semibold">{name}</p>{/if}
				{#if email}<p class="text-muted">{email}</p>{/if}
				{#if workspaceLabel || session.me?.role}<p class="mt-1 text-meta text-muted">
						{workspaceLabel ?? ''}{workspaceLabel && session.me?.role ? ' · ' : ''}{session.me?.role
							? roleName(session.me.role)
							: ''}
					</p>{/if}
			</div>
			<a
				role="menuitem"
				class="flex min-h-8 items-center rounded-control px-2.5 py-1.5 hover:bg-tint"
				href="/settings"
				onclick={() => (open = false)}
				data-testid="settings-link"
			>
				Settings
			</a>
			<a
				role="menuitem"
				class="flex min-h-8 items-center rounded-control px-2.5 py-1.5 hover:bg-tint"
				href={DOCS_URL}
				target="_blank"
				rel="noopener noreferrer"
				onclick={() => (open = false)}
				data-testid="help-link"
			>
				Help &amp; docs
			</a>
			{#if canSwitch}
				<button
					type="button"
					role="menuitem"
					class="flex min-h-8 w-full items-center rounded-control px-2.5 py-1.5 text-left hover:bg-tint"
					onclick={() => {
						open = false;
						void chooseAgain();
					}}
				>
					Switch workspace
				</button>
			{/if}
			{#if canSignOut}
				<button
					type="button"
					role="menuitem"
					class="flex min-h-8 w-full items-center rounded-control px-2.5 py-1.5 text-left hover:bg-tint"
					onclick={() => void signOut()}
				>
					Sign out
				</button>
			{/if}
		</div>
	{/if}
</div>
