<script lang="ts">
	import LayoutGrid from '@lucide/svelte/icons/layout-grid';
	import Inbox from '@lucide/svelte/icons/inbox';
	import Search from '@lucide/svelte/icons/search';
	import X from '@lucide/svelte/icons/x';
	import RuntaraLogo from '#lib/ui/RuntaraLogo.svelte';
	import { SvelteURLSearchParams } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { core } from '#lib/api/client.js';
	import { app, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import {
		WAITING_OPTIMISTIC_EVENT,
		WAITING_OPTIMISTIC_SETTLED_EVENT
	} from '#lib/domain/decisions.js';
	import { topics } from '#lib/domain/topics.js';
	import { liveState, useLive } from '#lib/live/use-live.svelte.js';
	import ProfileMenu from './ProfileMenu.svelte';
	import { shell } from './shell.svelte.js';

	const tree = $derived(spaceTree());

	// Waiting on me · N: subscribed for as long as the top bar is on screen.
	const waiting = useLive<{ me: number; team: number }>(() => ({
		topics: [topics.waitingCount()],
		active: !app.noSpaces,
		load: async () => {
			const r = await core.decisions('me');
			return { data: r.data.counts, cursor: r.cursor };
		},
		apply: (d, e) => (e.type === 'waiting.count' ? e.data : d)
	}));
	let optimisticMeDelta = $state(0);
	$effect(() => {
		const onOptimistic = (e: Event) => {
			const detail = (e as CustomEvent<{ meDelta?: number }>).detail;
			optimisticMeDelta = detail?.meDelta ?? 0;
		};
		const onSettled = () => {
			optimisticMeDelta = 0;
			if (liveState.connection !== 'live') {
				void waiting.refresh();
			}
		};
		window.addEventListener(WAITING_OPTIMISTIC_EVENT, onOptimistic);
		window.addEventListener(WAITING_OPTIMISTIC_SETTLED_EVENT, onSettled);
		return () => {
			window.removeEventListener(WAITING_OPTIMISTIC_EVENT, onOptimistic);
			window.removeEventListener(WAITING_OPTIMISTIC_SETTLED_EVENT, onSettled);
		};
	});
	const waitingMe = $derived(Math.max(0, (waiting.data?.me ?? 0) + optimisticMeDelta));

	const cut = $derived(shell.scope?.cut ? tree.get(shell.scope.cut) : null);
	const hasCut = $derived(!!(cut && shell.scope));
	const crumbs = $derived.by(() => {
		const s = shell.scope;
		if (!s) return [];
		const space = tree.get(s.spaceId);
		if (!space) return [];
		const chain = [...space.path.map((p) => tree.get(p.id)!).filter(Boolean), space];
		return chain.map((sp, i) => ({
			id: sp.id,
			label: sp.name,
			href: spaceHref(sp.id),
			current: i === chain.length - 1 && !hasCut && shell.extra.length === 0
		}));
	});
	const stepOutHref = $derived.by(() => {
		if (!shell.scope) return '/';
		const base = spaceHref(shell.scope.spaceId, shell.tab, undefined, shell.kind);
		if (shell.tab === 'activity' && cut && page.url.pathname.endsWith('/activity')) {
			const cutKey = tree.dimension(cut.dimensionId)?.key;
			const params = new SvelteURLSearchParams(page.url.search);
			if (cutKey) params.delete(cutKey);
			const qs = params.toString();
			return qs ? `${base}?${qs}` : base;
		}
		return base;
	});
	// On phones only the last two crumbs show; the rest are one tap up the page's own links.
	const keepFrom = $derived(crumbs.length + shell.extra.length - 2);
	const phoneHidden = (g: number) => (g < keepFrom ? 'hidden sm:block' : '');
	const phoneHiddenFlex = (g: number) => (g < keepFrom ? 'hidden sm:flex' : '');
	const sepHidden = (g: number) => (g <= keepFrom ? 'hidden sm:block' : '');
	const otherDim = $derived.by(() => {
		const s = shell.scope;
		if (!s || s.cut || tree.dimensions.length < 2) return null;
		if (s.spaceId === tree.top.id) return tree.dimensions.find((d) => d.position === 1) ?? null;
		return tree.otherDimension(s.spaceId) ?? null;
	});

	// The tab's title names the page, so tabs and history can be told apart.
	const title = $derived.by(() => {
		const ws = app.workspace?.name ?? 'Runtara';
		let name: string | null = null;
		if (shell.plain.length) name = shell.plain.map((c) => c.label).join(' · ');
		else if (shell.extra.length) name = shell.extra.map((c) => c.label).join(' · ');
		else if (crumbs.length) {
			const where = `${crumbs.at(-1)!.label}${cut ? ` · ${cut.name}` : ''}`;
			const isTop = shell.scope?.spaceId === tree.top.id && !cut;
			name =
				shell.tab === 'activity'
					? isTop
						? 'Activity'
						: `Activity · ${where}`
					: shell.tab === 'library'
						? isTop
							? 'Library'
							: `Library · ${where}`
						: isTop
							? null
							: where;
		}
		return name ? `${name} · ${ws}` : ws;
	});

	const isMac =
		typeof navigator !== 'undefined' && /mac|iphone|ipad|ipod/i.test(navigator.platform ?? '');

	function onKey(e: KeyboardEvent) {
		if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
			e.preventDefault();
			if (shell.commandOpen) {
				shell.commandOpen = false;
				return;
			}
			// Avoid stacking Jump to anything on top of another open modal dialog.
			if (document.querySelector('dialog[open]')) return;
			shell.commandOpen = true;
		}
	}
</script>

<svelte:window onkeydown={onKey} />
<svelte:head>
	{#if !page.error}<title>{title}</title>{/if}
</svelte:head>

<header
	class="flex h-13 items-center gap-2 border-b border-hairline bg-white px-3 sm:gap-4 sm:px-5"
	data-testid="top-bar"
>
	<nav aria-label="Breadcrumb" class="flex min-w-0 flex-1 items-center gap-1.5 text-support">
		<a
			href="/"
			class="mr-0.5 inline-flex size-7 shrink-0 items-center justify-center rounded-control"
			aria-label="Runtara"
		>
			<RuntaraLogo size={22} label={null} />
		</a>
		{#if shell.plain.length}
			<ol class="flex min-w-0 items-center gap-1.5" data-testid="breadcrumb">
				{#each shell.plain as c, i (i)}
					{@const isLast = i === shell.plain.length - 1}
					{#if i > 0}<li class="shrink-0 text-muted" aria-hidden="true">›</li>{/if}
					<li class="min-w-0">
						{#if c.href}
							<a
								class="inline-flex min-h-7 max-w-full items-center truncate text-secondary hover:text-ink"
								href={c.href}
								aria-current={isLast ? 'page' : undefined}
							>
								{c.label}
							</a>
						{:else}
							<span
								class="block truncate rounded-control bg-row-2 px-2 py-0.5 font-medium"
								aria-current={isLast ? 'page' : undefined}
							>
								{c.label}
							</span>
						{/if}
					</li>
				{/each}
			</ol>
		{:else}
			<ol class="flex min-w-0 items-center gap-1.5" data-testid="breadcrumb">
				{#each crumbs as c, i (c.id)}
					{#if i > 0}<li class="shrink-0 text-muted {sepHidden(i)}" aria-hidden="true">›</li>{/if}
					{#if hasCut && i === crumbs.length - 1 && cut}
						<li
							class="flex min-w-0 items-center gap-1 rounded-control bg-row-2 px-2 py-0.5 font-medium {phoneHiddenFlex(
								i
							)}"
						>
							{#if shell.extra.length > 0 && shell.scope}
								<a
									href={spaceHref(shell.scope.spaceId, 'overview', shell.scope.cut)}
									class="truncate text-secondary hover:text-ink"
								>
									{c.label} · {cut.name}
								</a>
							{:else}
								<span class="truncate" aria-current="page">
									{c.label} · {cut.name}
								</span>
							{/if}
							<a
								href={stepOutHref}
								class="-my-0.5 -mr-1 inline-flex size-7 shrink-0 items-center justify-center rounded text-secondary hover:text-ink"
								aria-label="Step out of {cut.name}"
							>
								<X class="size-3.5" strokeWidth={1.6} aria-hidden="true" />
							</a>
						</li>
					{:else}
						<!-- On a phone the page you are on keeps its name; the one above it gives way. -->
						<li
							class="min-w-0 {phoneHidden(i)} {c.current
								? 'max-sm:max-w-full max-sm:shrink-0'
								: 'max-sm:max-w-24'}"
						>
							{#if c.current}
								<span
									class="block truncate rounded-control bg-row-2 px-2 py-0.5 font-medium"
									aria-current="page"
								>
									{c.label}
								</span>
							{:else}
								<a
									class="inline-flex min-h-7 max-w-full items-center truncate text-secondary hover:text-ink"
									href={c.href}
								>
									{c.label}
								</a>
							{/if}
						</li>
					{/if}
				{/each}
				{#each shell.extra as c, i (i)}
					{@const isLast = i === shell.extra.length - 1}
					<li class="shrink-0 text-muted {sepHidden(crumbs.length + i)}" aria-hidden="true">›</li>
					<!-- On a phone the page you are on keeps its name; the crumbs above it give way (SYN-970). -->
					<li
						class="{c.mono ? 'shrink-0' : 'min-w-0'} {isLast && !c.mono
							? 'max-sm:max-w-full max-sm:shrink-0'
							: ''} {phoneHidden(crumbs.length + i)}"
					>
						{#if c.href}<a
								class="inline-flex min-h-7 max-w-full items-center truncate text-secondary hover:text-ink {c.mono
									? 'mono'
									: ''}"
								href={c.href}
								aria-current={isLast ? 'page' : undefined}
							>
								{c.label}
							</a>
						{:else}<span
								class="block truncate rounded-control bg-row-2 px-2 py-0.5 font-medium {c.mono
									? 'mono'
									: ''}"
								aria-current={isLast ? 'page' : undefined}
							>
								{c.label}
							</span>{/if}
					</li>
				{/each}
			</ol>
			{#if otherDim && shell.groupHref}
				<a
					href={shell.groupHref}
					class="ml-1 inline-flex min-h-7 shrink-0 items-center gap-1 rounded-control border border-hairline px-2 py-0.5 text-meta text-secondary hover:text-ink"
					title="See this space grouped by {otherDim.name.toLowerCase()}"
					aria-label="Group by {otherDim.name}"
					data-testid="dimension-chip"
				>
					<LayoutGrid class="size-3.5 text-muted" strokeWidth={1.5} aria-hidden="true" /><span
						class="hidden sm:inline"
					>
						Group by {otherDim.name}
					</span>
				</a>
			{/if}
		{/if}
	</nav>

	<button
		type="button"
		class="flex h-8 w-8 shrink-0 items-center justify-center rounded-control border border-hairline bg-tint px-2.5 text-support text-muted hover:text-secondary sm:w-55 sm:justify-between"
		onclick={() => (shell.commandOpen = true)}
		data-testid="jump"
	>
		<span class="sr-only sm:not-sr-only">Jump to anything</span>
		<!-- On a phone there is no ⌘K: a magnifier says what the button does. -->
		<Search class="size-4 sm:hidden" strokeWidth={1.6} aria-hidden="true" /><kbd
			class="hidden mono text-micro sm:inline"
		>
			{isMac ? '⌘K' : 'Ctrl K'}
		</kbd>
	</button>

	<div class="flex shrink-0 items-center gap-3">
		{#if waitingMe > 0}
			<a
				href="/waiting"
				aria-label="Waiting on me · {waitingMe}"
				class="inline-flex h-7 items-center gap-1.5 rounded-full bg-waiting-surface-strong px-3 text-support font-medium text-waiting-text hover:bg-waiting-border"
				data-testid="waiting-pill"
			>
				<span class="size-1.75 rounded-full bg-waiting" aria-hidden="true"></span><span
					class="hidden sm:inline"
				>
					Waiting on me ·
				</span>
				<span data-testid="waiting-count">{waitingMe}</span>
			</a>
		{:else if !app.noSpaces}
			<!-- Nothing waits on you: the way to decisions (and your teams') stays, quietly. -->
			<!-- On a phone it is an icon, so it still fits beside the menu (SYN-968). -->
			<a
				href="/waiting"
				aria-label="Waiting"
				class="inline-flex h-7 items-center rounded-full px-1.5 text-support text-secondary hover:bg-tint hover:text-ink sm:px-2.5"
				data-testid="waiting-link"
			>
				<Inbox class="size-4 sm:hidden" strokeWidth={1.6} aria-hidden="true" /><span
					class="hidden sm:inline"
				>
					Waiting
				</span>
			</a>
		{/if}
		{#if liveState.connection === 'reconnecting'}
			<span
				class="inline-flex items-center gap-1.5 text-meta text-muted"
				role="status"
				data-testid="reconnecting"
			>
				<span class="size-1.5 rounded-full bg-border-focus" aria-hidden="true"></span>Reconnecting…
			</span>
		{/if}
		<ProfileMenu />
	</div>
</header>
