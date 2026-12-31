<script lang="ts">
	import type { InvocationTrigger } from '#lib/api/types.js';
	import { ago } from '#lib/domain/format.js';
	import { isNarrowedPermissions } from '#lib/domain/run-permissions.js';
	import Button from '#lib/ui/Button.svelte';
	import Status from '#lib/ui/Status.svelte';
	import {
		answersWithResult,
		KIND_LABEL,
		nextRuns,
		permissionsOf,
		runLabelTemplate,
		runWords,
		scheduleOf,
		startKind,
		startTitle
	} from './starts.js';

	// One start of a workflow (08): what it listens on, whether it is on, and what changed lately.
	let {
		trigger: t,
		zone,
		canChange,
		canRemove,
		busy = false,
		onedit,
		ontoggle,
		onremove
	}: {
		trigger: InvocationTrigger;
		zone: string;
		canChange: boolean;
		canRemove: boolean;
		busy?: boolean;
		onedit: () => void;
		ontoggle: () => void;
		onremove: () => void;
	} = $props();

	const kind = $derived(startKind(t));
	const title = $derived(startTitle(t, zone));
	const schedule = $derived(kind === 'schedule' ? scheduleOf(t, zone) : null);
	const narrowedPermissions = $derived(isNarrowedPermissions(permissionsOf(t)));
	const value = $derived(
		kind === 'request' || kind === 'email'
			? (t.address ?? null)
			: schedule
				? `${schedule.expression} · ${schedule.timezone}`
				: null
	);

	const line = $derived.by(() => {
		const last = t.last_run ? ago(t.last_run) : null;
		if (!t.active) {
			return kind === 'request'
				? 'Paused · requests to its address are refused until you resume it'
				: kind === 'schedule'
					? 'Paused · its runs are skipped until you resume it'
					: 'Paused · nothing starts a run until you resume it';
		}
		switch (kind) {
			case 'request': {
				const answer = answersWithResult(t)
					? 'answers with the run’s result'
					: 'answers right away';
				const labelTpl = runLabelTemplate(t);
				const parts = [last ? `Last request ${last}` : 'No requests yet', answer];
				if (labelTpl) parts.push(`label ${labelTpl}`);
				return parts.join(' · ');
			}
			case 'schedule': {
				const next = schedule ? nextRuns(schedule.expression, schedule.timezone, 1)[0] : undefined;
				const parts = [next ? `Next run ${runWords(next, schedule!.timezone)}` : null];
				if (last) parts.push(`last ran ${last}`);
				return parts.filter(Boolean).join(' · ') || null;
			}
			case 'email':
				return last ? `Last message ${last}` : 'No messages yet';
			default:
				return last ? `Last event ${last}` : 'No events yet';
		}
	});

	let copied = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | undefined;
	async function copy() {
		if (!value) return;
		try {
			await navigator.clipboard.writeText(t.address ?? value);
			copied = true;
			clearTimeout(copyTimer);
			copyTimer = setTimeout(() => (copied = false), 2000);
		} catch {
			copied = false;
		}
	}
</script>

<li class="border-t border-row px-4 py-3 text-support first:border-t-0" data-testid="start-row">
	<div class="flex flex-wrap items-center gap-x-3 gap-y-1">
		<div class="flex min-w-0 flex-1 items-baseline gap-2">
			<span class="truncate font-medium {t.active ? '' : 'text-muted'}" data-testid="start-title">
				{title}
			</span>
			<span class="shrink-0 text-meta text-muted">{KIND_LABEL[kind]}</span>
			{#if narrowedPermissions}
				<span
					class="shrink-0 rounded-control bg-tint px-2 py-0.5 text-2xs font-medium text-secondary"
					data-testid="start-narrowed-permissions"
				>
					Narrowed permissions
				</span>
			{/if}
		</div>
		<span data-testid="start-state">
			{#if !t.active}
				<Status tone="muted" text="Paused" />
			{:else if kind === 'schedule'}
				<Status tone="ok" text="On" />
			{:else}
				<Status tone="ok" text="Listening" />
			{/if}
		</span>
		{#if canChange || canRemove}
			<span class="flex shrink-0 max-sm:order-last max-sm:-ml-1.5 max-sm:basis-full">
				{#if canChange}
					<Button variant="text" onclick={onedit} testid="edit-start">Edit</Button>
					<Button variant="text" disabled={busy} onclick={ontoggle} testid="toggle-start">
						{t.active ? 'Pause' : 'Resume'}
					</Button>
				{/if}
				{#if canRemove}
					<Button variant="text" onclick={onremove} testid="remove-start">Remove</Button>
				{/if}
			</span>
		{/if}
		{#if value}
			<div class="flex w-full min-w-0 basis-full items-center gap-2">
				<code
					class="min-w-0 flex-1 truncate rounded-control bg-tint px-2.5 py-1.5 mono text-meta {t.active
						? ''
						: 'text-muted'}"
					title={value}
					data-testid="start-value"
				>
					{value}
				</code>
				{#if (kind === 'request' || kind === 'email') && t.address}
					<Button onclick={copy} testid="copy-start-value">{copied ? 'Copied' : 'Copy'}</Button>
				{/if}
			</div>
		{/if}
		{#if line}
			<p class="min-w-0 basis-full text-meta text-muted" data-testid="start-line">{line}</p>
		{/if}
	</div>
</li>
