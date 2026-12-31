<script lang="ts">
	import type { Component } from 'svelte';
	import Braces from '@lucide/svelte/icons/braces';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import CircleX from '@lucide/svelte/icons/circle-x';
	import Database from '@lucide/svelte/icons/database';
	import GitBranch from '@lucide/svelte/icons/git-branch';
	import GitFork from '@lucide/svelte/icons/git-fork';
	import GitMerge from '@lucide/svelte/icons/merge';
	import Hourglass from '@lucide/svelte/icons/hourglass';
	import Play from '@lucide/svelte/icons/play';
	import Plug from '@lucide/svelte/icons/plug';
	import Repeat from '@lucide/svelte/icons/repeat';
	import ScrollText from '@lucide/svelte/icons/scroll-text';
	import ShieldCheck from '@lucide/svelte/icons/shield-check';
	import SquareStack from '@lucide/svelte/icons/square-stack';
	import Timer from '@lucide/svelte/icons/timer';
	import type { FlowNodeKind } from '../types';

	let { kind, class: cls = 'size-3.5' }: { kind: FlowNodeKind; class?: string } = $props();

	// One Lucide icon per kind of step, drawn thin and in the secondary tone so the label leads.
	const ICONS: Record<FlowNodeKind, Component> = {
		Start: Play,
		Finish: CircleCheck,
		Binding: Braces,
		Agent: Plug,
		EmbedWorkflow: SquareStack,
		Delay: Timer,
		WaitForSignal: Hourglass,
		WaitForInstances: Hourglass,
		SetState: Database,
		GetState: Database,
		Log: ScrollText,
		Error: CircleX,
		If: GitBranch,
		Cond: GitBranch,
		Case: GitBranch,
		Parallel: GitFork,
		Split: Repeat,
		Loop: Repeat,
		Try: ShieldCheck,
		Merge: GitMerge
	};
	const Icon = $derived(ICONS[kind] ?? Plug);
</script>

<Icon class="shrink-0 text-secondary {cls}" strokeWidth={1.5} aria-hidden="true" />
