<script lang="ts">
	import { can, canManageWorkspace } from '#lib/app/session.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { onboarding } from '#lib/api/client.js';
	import type { GettingStarted, GettingStartedItem } from '#lib/api/types.js';
	import Button from '#lib/ui/Button.svelte';

	// Getting started (05): open items first and numbered, done items last (✓, struck through).
	let { data, onchange }: { data: GettingStarted; onchange: (g: GettingStarted) => void } =
		$props();

	const copy: Record<
		GettingStartedItem['key'],
		{
			title: string;
			line: string | null;
			action: string;
			href: (i: GettingStartedItem) => string;
			allowed?: (i: GettingStartedItem) => boolean;
		}
	> = {
		first_workflow: {
			title: 'Create your first workflow',
			line: 'Pick where it lives and what starts it.',
			action: 'Start',
			href: () => '/new',
			allowed: () => can('workflow:create')
		},
		decide_next: {
			title: 'Add a step that asks a person',
			line: 'Have someone approve or answer before the workflow goes on.',
			action: 'Open',
			href: (i) => `/workflows/${i.workflowId}/edit`,
			allowed: (i) => !!i.workflowId && can('workflow:update')
		},
		ai_tool: {
			title: 'Connect your AI tool',
			line: null,
			action: 'Connect',
			href: () => '/welcome?page=7&back=/'
		},
		invite: {
			title: 'Invite your team',
			line: null,
			action: 'Invite',
			href: () => '/settings/members',
			allowed: () => canManageWorkspace()
		}
	};
	const shown = $derived(data.items.filter((i) => i.state !== 'locked'));
	const open = $derived(shown.filter((i) => i.state === 'open'));
	const done = $derived(shown.filter((i) => i.state === 'done'));

	let dismissing = $state(false);
	async function dismiss() {
		if (dismissing) return;
		dismissing = true;
		try {
			onchange((await onboarding.dismissGettingStarted()).data);
		} catch {
			notify({
				tone: 'error',
				title: 'Could not hide Getting started',
				text: 'Try again in a moment.'
			});
		} finally {
			dismissing = false;
		}
	}
</script>

<section
	class="mt-8 rounded-container border border-hairline"
	data-testid="getting-started"
	aria-labelledby="gs-title"
>
	<div class="flex items-center justify-between border-b border-row px-5 py-3">
		<h2 id="gs-title" class="font-semibold">Getting started</h2>
		<button
			type="button"
			class="inline-flex size-7 items-center justify-center rounded text-title leading-none text-muted hover:text-ink"
			aria-label="Dismiss Getting started"
			onclick={dismiss}
		>
			<span aria-hidden="true">×</span>
		</button>
	</div>
	<ol>
		{#each open as item, i (item.key)}
			{@const c = copy[item.key]}
			<li
				class="flex items-center gap-4 border-t border-row px-5 py-3 first:border-t-0"
				data-testid="gs-{item.key}"
				data-state="open"
			>
				<span
					class="inline-flex size-6 shrink-0 items-center justify-center rounded-full border border-hairline text-meta text-secondary"
				>
					{i + 1}
				</span>
				<div class="min-w-0 flex-1">
					<div class="font-medium">{c.title}</div>
					{#if c.line}<div class="text-support text-muted">{c.line}</div>{/if}
				</div>
				{#if !c.allowed || c.allowed(item)}
					<Button href={c.href(item)} variant={i === 0 ? 'primary' : 'secondary'}>
						{c.action}
					</Button>
				{/if}
			</li>
		{/each}
		{#each done as item (item.key)}
			{@const c = copy[item.key]}
			<li
				class="flex items-center gap-4 border-t border-row px-5 py-3"
				data-testid="gs-{item.key}"
				data-state="done"
			>
				<span
					class="inline-flex size-6 shrink-0 items-center justify-center rounded-full bg-row-2 text-meta text-ok"
					aria-hidden="true"
				>
					✓
				</span>
				<div class="min-w-0 flex-1 text-muted">
					<span class="line-through">{c.title}</span>
					{#if item.detail}<span class="ml-2 no-underline">{item.detail}</span>{/if}
				</div>
			</li>
		{/each}
	</ol>
</section>
