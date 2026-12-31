<script lang="ts">
	import type { Component } from 'svelte';
	import Activity from '@lucide/svelte/icons/activity';
	import Folder from '@lucide/svelte/icons/folder';
	import FolderPlus from '@lucide/svelte/icons/folder-plus';
	import Inbox from '@lucide/svelte/icons/inbox';
	import Library from '@lucide/svelte/icons/library';
	import CirclePlay from '@lucide/svelte/icons/circle-play';
	import Plug from '@lucide/svelte/icons/plug';
	import Plus from '@lucide/svelte/icons/plus';
	import Settings from '@lucide/svelte/icons/settings';
	import User from '@lucide/svelte/icons/user';
	import Workflow from '@lucide/svelte/icons/workflow';
	import { can } from '#lib/app/session.svelte.js';
	import { goto } from '$app/navigation';
	import { core } from '#lib/api/client.js';
	import type { SearchResponse } from '#lib/api/types.js';
	import { app, scopeHref, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { peopleMatching } from '#lib/app/people.svelte.js';
	import { ago } from '#lib/domain/format.js';
	import { statusHead } from '#lib/domain/run.js';
	import { runStatusLabel } from '#lib/domain/status.js';
	import { starterColumn } from '#lib/run/run-label.js';
	import {
		WAITING_OPTIMISTIC_EVENT,
		WAITING_OPTIMISTIC_SETTLED_EVENT
	} from '#lib/domain/decisions.js';
	import { topics } from '#lib/domain/topics.js';
	import { liveState, useLive } from '#lib/live/use-live.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import { openNewSpace, shell } from './shell.svelte.js';

	// ⌘K: do the everyday things (new workflow, connect an app, Activity, Library, Settings)
	// and jump to spaces, workflows, runs and people. The server answers at most this many of each.
	const PER_KIND = 8;
	let q = $state('');
	let results = $state<SearchResponse>({ spaces: [], workflows: [], runs: [] });
	// Connections whose name matches, across the whole workspace (SYN-969).
	const connections = $derived(results.connections ?? []);
	let searching = $state(false);
	let searchError = $state(false);
	let searchedQuery = $state('');
	let activeIndex = $state(-1);
	let listEl: HTMLUListElement | undefined = $state();
	let searchSeq = 0;
	const tree = $derived(spaceTree());
	const here = $derived(shell.scope ? tree.get(shell.scope.spaceId) : null);
	const hint = $derived(here && here.parentId ? `inside ${here.name}` : 'top level');

	const waiting = useLive<{ me: number; team: number }>(() => ({
		topics: [topics.waitingCount()],
		active: shell.commandOpen && !app.noSpaces,
		load: async () => {
			const r = await core.decisions('me');
			return { data: r.data.counts, cursor: r.cursor };
		},
		apply: (d, e) => (e.type === 'waiting.count' ? e.data : d)
	}));
	let optimisticMeDelta = $state(0);
	let optimisticTeamDelta = $state(0);
	$effect(() => {
		const onOptimistic = (e: Event) => {
			const detail = (e as CustomEvent<{ meDelta?: number; teamDelta?: number }>).detail;
			optimisticMeDelta = detail?.meDelta ?? 0;
			optimisticTeamDelta = detail?.teamDelta ?? 0;
		};
		const onSettled = () => {
			optimisticMeDelta = 0;
			optimisticTeamDelta = 0;
			if (shell.commandOpen && liveState.connection !== 'live') {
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
	const waitingTeam = $derived(Math.max(0, (waiting.data?.team ?? 0) + optimisticTeamDelta));

	$effect(() => {
		const query = q;
		const seq = ++searchSeq;
		activeIndex = -1;
		if (!query.trim()) {
			results = { spaces: [], workflows: [], runs: [] };
			searching = false;
			searchError = false;
			searchedQuery = '';
			return;
		}
		searching = true;
		searchError = false;
		const t = setTimeout(() => {
			core
				.search(query)
				.then((r) => {
					if (seq !== searchSeq || !shell.commandOpen || q.trim() !== query.trim()) return;
					results = r.data;
					searchError = false;
					searchedQuery = query.trim();
				})
				.catch(() => {
					if (seq !== searchSeq || !shell.commandOpen || q.trim() !== query.trim()) return;
					results = { spaces: [], workflows: [], runs: [] };
					searchError = true;
					searchedQuery = query.trim();
				})
				.finally(() => {
					if (seq === searchSeq) searching = false;
				});
		}, 120);
		return () => clearTimeout(t);
	});

	function reset() {
		searchSeq += 1;
		q = '';
		results = { spaces: [], workflows: [], runs: [] };
		searchedQuery = '';
		searching = false;
		searchError = false;
		activeIndex = -1;
	}

	function close() {
		searchSeq += 1;
		shell.commandOpen = false;
		reset();
	}

	function go(href: string) {
		close();
		void goto(href);
	}

	interface CommandItem {
		key: string;
		label: string;
		hint?: string;
		mono?: boolean;
		/** A small, quiet icon before the label, so kinds of row read at a glance. */
		icon?: Component;
		action: () => void;
	}

	// The places and starts every page should reach: they stand in for the sidebar there is not.
	// Activity and Library open for the space you are in, or the whole workspace at the top.
	function navActions(): (Omit<CommandItem, 'mono'> & { words: string[] })[] {
		const out: (Omit<CommandItem, 'mono'> & { words: string[] })[] = [];
		const scope = shell.scope;
		const inSpace = !!scope && scope.spaceId !== tree.top.id;
		const where = inSpace ? `in ${here?.name ?? 'this space'}` : undefined;
		if (can('workflow:create')) {
			const newHref =
				inSpace && scope
					? `/new?space=${scope.spaceId}${scope.cut ? `&cut=${scope.cut}` : ''}`
					: '/new';
			out.push({
				key: 'action:new-workflow',
				icon: Plus,
				label: 'New workflow…',
				hint: where,
				words: ['new workflow', 'create workflow', 'build'],
				action: () => go(newHref)
			});
		}
		if (!app.noSpaces && can('connection:create')) {
			out.push({
				key: 'action:connect',
				icon: Plug,
				label: 'Connect an app…',
				hint: where,
				words: ['connect an app', 'new connection', 'integration', 'credentials'],
				action: () => go(inSpace && scope ? `/connect?space=${scope.spaceId}` : '/connect')
			});
		}
		if (!app.noSpaces) {
			out.push({
				key: 'action:activity',
				icon: Activity,
				label: 'Activity',
				hint: where ?? 'All runs',
				words: ['activity', 'runs', 'history', 'recent'],
				action: () => go(scope ? scopeHref(scope, 'activity') : spaceHref(tree.top.id, 'activity'))
			});
			out.push({
				key: 'action:library',
				icon: Library,
				label: 'Library',
				hint: where ?? 'Workflows and connections',
				words: ['library', 'workflows', 'connections', 'all workflows'],
				action: () => go(scope ? scopeHref(scope, 'library') : spaceHref(tree.top.id, 'library'))
			});
		}
		out.push({
			key: 'action:settings',
			icon: Settings,
			label: 'Settings',
			hint: 'Workspace, members, keys',
			words: ['settings', 'members', 'people', 'invite', 'api keys', 'workspace'],
			action: () => go('/settings')
		});
		return out;
	}

	const items = $derived.by<CommandItem[]>(() => {
		const out: CommandItem[] = [];
		const needle = q.trim().toLowerCase();
		if (
			!app.noSpaces &&
			can('workflow:folder_rename') &&
			(!needle || 'new space'.includes(needle))
		) {
			out.push({
				key: 'action:new-space',
				icon: FolderPlus,
				label: 'New space…',
				hint,
				action: () => {
					const targetParent = here?.id ?? tree.top.id;
					close();
					openNewSpace(targetParent);
				}
			});
		}
		const showWaiting =
			(!needle && (waitingMe > 0 || waitingTeam > 0)) ||
			(!!needle &&
				['waiting on me', 'my teams', 'approvals', 'decisions', 'inbox'].some((w) =>
					w.includes(needle)
				));
		if (showWaiting) {
			const onlyTeam = waitingMe === 0 && waitingTeam > 0;
			out.push({
				key: 'action:waiting',
				icon: Inbox,
				label: 'Waiting on me',
				hint: onlyTeam
					? `My teams · ${waitingTeam}`
					: waitingMe > 0
						? `Me · ${waitingMe}`
						: 'Decisions',
				action: () => go(onlyTeam ? '/waiting?team=1' : '/waiting')
			});
		}
		// With nothing typed the places lead; once you type, what you searched for comes first.
		const places = navActions()
			.filter((a) => !needle || a.words.some((w) => w.includes(needle)))
			.map(({ key, label, hint, icon, action }) => ({ key, label, hint, icon, action }));
		if (!needle) out.push(...places);
		for (const s of results.spaces) {
			out.push({
				key: `space:${s.id}`,
				icon: Folder,
				label: s.name,
				hint: '· Space',
				action: () => go(spaceHref(s.id))
			});
		}
		for (const w of results.workflows) {
			out.push({
				key: `wf:${w.id}`,
				icon: Workflow,
				label: w.name,
				hint: '· Workflow',
				action: () => go(`/workflows/${w.id}`)
			});
		}
		for (const c of connections) {
			out.push({
				key: `cn:${c.id}`,
				icon: Plug,
				label: c.title,
				hint: c.app && c.app !== c.title ? `· Connection · ${c.app}` : '· Connection',
				action: () => go(`/connections/${c.id}`)
			});
		}
		for (const r of results.runs) {
			out.push({
				key: `run:${r.id}`,
				icon: CirclePlay,
				label: r.runLabel || starterColumn(r),
				// The server sends no status text for most runs: the status's own words then.
				hint: `· ${r.workflowName} · ${r.statusText ? statusHead(r.statusText) : runStatusLabel(r.status).text} · ${ago(r.startedAt)}`,
				action: () => go(`/runs/${r.id}`)
			});
		}
		if (needle) {
			for (const m of peopleMatching(needle)) {
				out.push({
					key: `person:${m.id}`,
					icon: User,
					label: m.name ?? m.email,
					hint: m.name ? `· ${m.email}` : '· Person',
					action: () => go('/settings/members')
				});
			}
			out.push(...places);
		}
		return out;
	});

	$effect(() => {
		if (activeIndex < 0) return;
		listEl
			?.querySelector<HTMLElement>('[data-active="true"]')
			?.scrollIntoView({ block: 'nearest' });
	});

	function onInputKey(e: KeyboardEvent) {
		if (e.key === 'ArrowDown') {
			if (!items.length) return;
			e.preventDefault();
			activeIndex = activeIndex + 1 >= items.length ? 0 : activeIndex + 1;
		} else if (e.key === 'ArrowUp') {
			if (!items.length) return;
			e.preventDefault();
			activeIndex = activeIndex <= 0 ? items.length - 1 : activeIndex - 1;
		} else if (e.key === 'Enter' && items[enterIndex]) {
			e.preventDefault();
			items[enterIndex].action();
		}
	}

	// With something typed and nothing picked, Enter takes the first result, which is marked.
	const enterIndex = $derived(activeIndex >= 0 ? activeIndex : q.trim() && items.length ? 0 : -1);
	const capped = $derived(
		!!searchedQuery &&
			(results.spaces.length >= PER_KIND ||
				results.workflows.length >= PER_KIND ||
				results.runs.length >= PER_KIND ||
				connections.length >= PER_KIND)
	);

	const emptySearch = $derived(
		!!q.trim() && !searching && !searchError && searchedQuery === q.trim() && items.length === 0
	);
</script>

<Dialog
	bind:open={shell.commandOpen}
	title="Jump to anything"
	width={520}
	align="top"
	onclose={reset}
>
	<input
		aria-label="Search spaces, workflows, runs and people"
		aria-busy={searching}
		class="mt-4 h-9 w-full rounded-control border border-hairline px-3 text-body focus:border-border-focus"
		placeholder="Spaces, workflows, runs, people, or an action"
		bind:value={q}
		onkeydown={onInputKey}
		data-testid="jump-input"
	/>
	{#if searchError}
		<p class="mt-2.5 text-support text-failed-text" role="alert" data-testid="jump-error">
			Search could not be reached right now.
		</p>
	{/if}
	<ul bind:this={listEl} class="mt-3 max-h-90 overflow-auto text-support">
		{#each items as item, idx (item.key)}
			<li>
				<button
					type="button"
					aria-current={enterIndex === idx ? 'true' : undefined}
					class="flex w-full items-center justify-between gap-2 rounded-control px-2 py-1.5 text-left {enterIndex ===
					idx
						? 'bg-selected'
						: 'hover:bg-tint'}"
					data-active={enterIndex === idx ? 'true' : undefined}
					onclick={item.action}
				>
					<span class="flex min-w-0 items-center gap-2">
						{#if item.icon}<item.icon
								class="size-4 shrink-0 text-muted"
								strokeWidth={1.5}
								aria-hidden="true"
							/>{/if}
						<span class={item.mono ? 'mono' : ''}>{item.label}</span>
						{#if item.hint && !item.key.startsWith('action:')}
							<span class="ml-1 text-muted">{item.hint}</span>
						{/if}
					</span>
					{#if item.hint && item.key.startsWith('action:')}
						<span class="text-muted">{item.hint}</span>
					{/if}
				</button>
			</li>
		{/each}
		{#if capped}
			<li class="px-2 py-2 text-meta text-muted" data-testid="jump-capped">
				Showing the first {PER_KIND} of each kind. Type more to narrow it down.
			</li>
		{/if}
		{#if emptySearch}
			<li class="px-2 py-3 text-muted" role="status" data-testid="jump-empty">
				Nothing matches “{q.trim()}”.
			</li>
		{/if}
	</ul>
	<div class="mt-3 flex justify-end border-t border-row pt-2.5">
		<Button variant="text" onclick={close} testid="jump-cancel">Cancel</Button>
	</div>
</Dialog>
