<script lang="ts">
	import { afterNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { navTabsFor } from '#lib/shell/nav-tabs.js';
	import SpaceTabs from '#lib/shell/SpaceTabs.svelte';
	import CommandMenu from '#lib/shell/CommandMenu.svelte';
	import CreateSpaceDialog from '#lib/shell/CreateSpaceDialog.svelte';
	import { shell } from '#lib/shell/shell.svelte.js';
	import TopBar from '#lib/shell/TopBar.svelte';
	import type { LayoutProps } from './$types';

	// No sidebar: location is the breadcrumb; movement is the breadcrumb, tabs, cards and ⌘K (03).
	// ⌘K also carries the places and starts a sidebar would (New workflow, Connect, Activity…).
	let { children }: LayoutProps = $props();

	// Pages outside the space views keep Overview · Activity · Library (SYN-968), in the space the
	// page is about (a workflow's, a run's), else the workspace.
	const navTabs = $derived(navTabsFor(page.route.id));
	const navScope = $derived({ spaceId: shell.scope?.spaceId ?? spaceTree().top.id });

	afterNavigate(() => {
		shell.commandOpen = false;
		shell.newSpace = { open: false, parentId: null };
	});
</script>

<div class="min-h-screen">
	<a
		href="#main-content"
		class="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:rounded-control focus:bg-white focus:px-3 focus:py-2 focus:text-support focus:font-medium focus:text-ink focus:shadow-floating"
	>
		Skip to main content
	</a>
	<TopBar />
	{#if navTabs}<SpaceTabs scope={navScope} current={navTabs.current} kind={navTabs.kind} />{/if}
	<main id="main-content">{@render children()}</main>
	<CommandMenu />
	<CreateSpaceDialog />
</div>
