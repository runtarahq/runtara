<script lang="ts">
	import type { Scope } from '#lib/api/types.js';
	import { scopeHref } from '#lib/app/app.svelte.js';

	// Overview · Activity · Library, scoped to the current space or cut (03). Pages outside the
	// space views get the same bar from the layout, marking the tab they belong to, or none (SYN-968).
	let {
		scope,
		current,
		kind
	}: {
		scope: Scope;
		current: 'overview' | 'activity' | 'library' | null;
		/** The Library list to open: the one the page belongs to. */
		kind?: string;
	} = $props();
	const tabs = $derived([
		{ key: 'overview', label: 'Overview', href: scopeHref(scope, 'overview') },
		{ key: 'activity', label: 'Activity', href: scopeHref(scope, 'activity') },
		{ key: 'library', label: 'Library', href: scopeHref(scope, 'library', kind) }
	] as const);
</script>

<nav aria-label="Space" class="border-b border-hairline">
	<ul class="mx-auto flex max-w-page gap-5 px-4 sm:px-8">
		{#each tabs as t (t.key)}
			<li>
				<a
					href={t.href}
					class="-mb-px inline-block border-b-2 py-3 text-support {current === t.key
						? 'border-ink font-medium text-ink'
						: 'border-transparent text-secondary hover:text-ink'}"
					aria-current={current === t.key ? 'page' : undefined}
				>
					{t.label}
				</a>
			</li>
		{/each}
	</ul>
</nav>
