<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { PublishedWorkflowAgent, WorkflowSummary } from '#lib/api/types.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import { copyText } from '#lib/ui/clipboard.js';
	import Dialog from '#lib/ui/Dialog.svelte';
	import Status from '#lib/ui/Status.svelte';
	import SectionHead from './SectionHead.svelte';

	let {
		workflow,
		liveVersion,
		liveBuildFailed = false,
		canUpdate = false,
		onchange
	}: {
		workflow: WorkflowSummary;
		liveVersion?: number;
		liveBuildFailed?: boolean;
		canUpdate?: boolean;
		onchange?: () => void;
	} = $props();

	const SLUG_RE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

	let slugDraft = $state('');
	let savedSlug = $state<string | null>(null);
	let publishedAgent = $state<PublishedWorkflowAgent | null>(null);
	let lastWorkflowId = $state('');
	let lastPropSlug: string | null | undefined = undefined;
	let lastPropAgentKey = '';

	$effect.pre(() => {
		const agentKey = workflow.publishedAgent
			? `${workflow.publishedAgent.slug}@${workflow.publishedAgent.version}`
			: '';
		if (
			workflow.id !== lastWorkflowId ||
			workflow.slug !== lastPropSlug ||
			agentKey !== lastPropAgentKey
		) {
			lastWorkflowId = workflow.id;
			lastPropSlug = workflow.slug;
			lastPropAgentKey = agentKey;
			savedSlug = workflow.slug ?? null;
			slugDraft = workflow.slug ?? '';
			publishedAgent = workflow.publishedAgent ? { ...workflow.publishedAgent } : null;
		}
	});

	let slugBusy = $state(false);
	let slugError = $state<string | null>(null);
	let agentBusy = $state(false);
	let agentError = $state<string | null>(null);
	let unpublishOpen = $state(false);
	let copied = $state(false);

	const trimmedSlug = $derived(slugDraft.trim());
	const isPublished = $derived(publishedAgent !== null);
	const slugChanged = $derived(trimmedSlug !== (savedSlug ?? ''));
	const slugProblem = $derived.by(() => {
		if (!trimmedSlug) return null;
		if (trimmedSlug.length > 64) return 'Slug must be 64 characters or fewer.';
		if (!SLUG_RE.test(trimmedSlug)) {
			return 'Use lowercase letters, numbers, and single hyphens (e.g. order-lookup).';
		}
		return null;
	});

	const canSaveSlug = $derived(
		canUpdate && !isPublished && !slugBusy && slugChanged && Boolean(trimmedSlug) && !slugProblem
	);

	const canPublish = $derived(
		canUpdate &&
			!agentBusy &&
			!liveBuildFailed &&
			Boolean(savedSlug?.trim()) &&
			!slugChanged &&
			!slugProblem
	);

	const staleVersion = $derived(
		publishedAgent && liveVersion !== undefined && liveVersion !== publishedAgent.version
			? liveVersion
			: null
	);

	const activeSlug = $derived(publishedAgent?.slug ?? savedSlug ?? '');
	const alias = $derived(activeSlug === 'ai-agent' ? 'ai' : activeSlug || 'agent');
	const snippet = $derived(
		activeSlug ? `(:require [${activeSlug} :as ${alias}])\n(${alias}/run {})` : ''
	);

	async function saveSlug(e: SubmitEvent) {
		e.preventDefault();
		if (!canSaveSlug) return;
		slugBusy = true;
		slugError = null;
		try {
			const res = await core.updateWorkflowSlug(workflow.id, trimmedSlug);
			savedSlug = res.slug;
			slugDraft = res.slug;
			notify({
				tone: 'plain',
				title: 'Slug saved',
				text: `${workflow.name} now uses ${res.slug}.`
			});
			onchange?.();
		} catch (err) {
			if (err instanceof ApiRequestError && err.code === 'WORKFLOW_AGENT_PUBLISHED') {
				slugError =
					err.message ||
					'This workflow is currently published as an agent. Unpublish it before changing its slug.';
			} else {
				slugError = err instanceof ApiRequestError ? err.message : 'The slug could not be saved.';
			}
		} finally {
			slugBusy = false;
		}
	}

	async function publishAgent() {
		if (!canUpdate || agentBusy) return;
		agentBusy = true;
		agentError = null;
		try {
			const res = await core.publishWorkflowAgent(workflow.id);
			publishedAgent = { slug: res.slug, version: res.version };
			savedSlug = res.slug;
			slugDraft = res.slug;
			notify({
				tone: 'plain',
				title: `Published ${res.slug} v${res.version}`,
				text: 'Other workflows can now call it as a step.'
			});
			onchange?.();
		} catch (err) {
			agentError =
				err instanceof ApiRequestError
					? err.message
					: 'Could not publish this workflow as an agent.';
		} finally {
			agentBusy = false;
		}
	}

	async function unpublishAgent() {
		if (!canUpdate || agentBusy) return;
		agentBusy = true;
		agentError = null;
		try {
			await core.unpublishWorkflowAgent(workflow.id);
			const prevSlug = publishedAgent?.slug ?? savedSlug ?? workflow.name;
			publishedAgent = null;
			unpublishOpen = false;
			notify({
				tone: 'plain',
				title: `Unpublished ${prevSlug}`,
				text: 'New workflows can no longer import it as an agent.'
			});
			onchange?.();
		} catch (err) {
			agentError = err instanceof ApiRequestError ? err.message : 'Could not unpublish this agent.';
		} finally {
			agentBusy = false;
		}
	}

	async function copySnippet() {
		if (!snippet) return;
		if (await copyText(snippet)) {
			copied = true;
			setTimeout(() => (copied = false), 2000);
		}
	}
</script>

<section aria-label="Reusable agent" data-testid="workflow-agent-card">
	<SectionHead title="AGENT" />
	<div class="mt-2 flex flex-col gap-4 rounded-container border border-hairline bg-white p-4">
		{#if publishedAgent}
			<div class="flex flex-wrap items-center justify-between gap-2">
				<span data-testid="agent-published-status">
					<Status tone="ok" text="Published as agent · v{publishedAgent.version}" />
				</span>
				{#if canUpdate}
					<Button
						variant="text"
						disabled={agentBusy}
						onclick={() => (unpublishOpen = true)}
						testid="unpublish-agent-btn"
					>
						Unpublish…
					</Button>
				{/if}
			</div>

			{#if staleVersion !== null}
				<div
					class="flex flex-wrap items-center justify-between gap-3 rounded-control bg-waiting-surface p-3 text-support text-waiting-strong"
					data-testid="agent-stale-pin"
				>
					<span>
						Version {staleVersion} is live, but callers of
						<code class="mono font-medium">{publishedAgent.slug}</code> still get v{publishedAgent.version}.
					</span>
					{#if canUpdate}
						<Button
							disabled={agentBusy || liveBuildFailed}
							onclick={() => void publishAgent()}
							testid="update-agent-btn"
						>
							{agentBusy ? 'Updating…' : `Update agent to v${staleVersion}`}
						</Button>
					{/if}
				</div>
			{/if}

			{#if liveBuildFailed}
				<p class="text-meta text-failed-text" data-testid="agent-publish-hint">
					Fix build problems in the live version before updating this agent.
				</p>
			{/if}

			<div class="rounded-control bg-tint p-3">
				<div class="flex items-center justify-between gap-2">
					<span class="text-meta font-medium text-secondary">Call from another workflow</span>
					<Button variant="text" onclick={() => void copySnippet()} testid="copy-agent-snippet">
						{copied ? 'Copied' : 'Copy'}
					</Button>
				</div>
				<pre
					class="mt-1.5 overflow-x-auto mono text-meta text-ink"
					data-testid="agent-call-snippet">{snippet}</pre>
			</div>
		{:else}
			<p class="text-support text-secondary">
				Publish this workflow as a workspace agent so other workflows can call it as a step (running
				as a child run).
			</p>
			<div class="flex flex-wrap items-center gap-3">
				{#if canUpdate}
					<Button
						variant="primary"
						disabled={!canPublish}
						onclick={() => void publishAgent()}
						testid="publish-agent-btn"
					>
						{agentBusy ? 'Publishing…' : 'Publish as agent'}
					</Button>
				{/if}
				{#if liveBuildFailed}
					<span class="text-meta text-failed-text" data-testid="agent-publish-hint">
						Fix build problems in the live version before publishing as an agent.
					</span>
				{:else if !savedSlug?.trim() || slugChanged}
					<span class="text-meta text-muted" data-testid="agent-publish-hint">
						Save a slug below before publishing as an agent.
					</span>
				{/if}
			</div>
		{/if}

		{#if agentError}
			<p class="text-support text-failed-text" role="alert" data-testid="agent-error">
				{agentError}
			</p>
		{/if}

		<form
			class="flex flex-col gap-2 border-t border-row pt-3"
			onsubmit={(e) => void saveSlug(e)}
			data-testid="workflow-slug-form"
		>
			<label class="text-support font-medium text-ink" for="workflow-slug-input">Slug</label>
			<div class="flex flex-wrap items-center gap-2">
				<input
					id="workflow-slug-input"
					class="h-8 min-w-0 flex-1 rounded-control border border-hairline bg-white px-2.5 mono text-support text-ink focus:border-border-focus disabled:bg-tint disabled:text-muted"
					placeholder="e.g. order-lookup"
					maxlength={64}
					disabled={!canUpdate || isPublished || slugBusy}
					bind:value={slugDraft}
					oninput={() => (slugError = null)}
					data-testid="workflow-slug-input"
				/>
				{#if canUpdate && !isPublished}
					<Button type="submit" disabled={!canSaveSlug} testid="save-slug-btn">
						{slugBusy ? 'Saving…' : 'Save slug'}
					</Button>
				{/if}
			</div>
			{#if isPublished}
				<p class="text-meta text-muted" data-testid="slug-locked-hint">
					Unpublish this agent before changing its slug.
				</p>
			{:else if slugProblem}
				<p class="text-meta text-failed-text" data-testid="slug-validation-error">
					{slugProblem}
				</p>
			{:else}
				<p class="text-meta text-muted">
					Used in <code class="mono">(:require [slug :as ...])</code> when other workflows call this one.
				</p>
			{/if}
			{#if slugError}
				<p class="text-support text-failed-text" role="alert" data-testid="slug-server-error">
					{slugError}
				</p>
			{/if}
		</form>
	</div>
</section>

<Dialog
	open={unpublishOpen}
	title="Unpublish {publishedAgent?.slug ?? 'this agent'}?"
	onclose={() => {
		if (!agentBusy) unpublishOpen = false;
	}}
>
	<p class="mt-3 text-support text-secondary">
		Other workflows will no longer see <code class="mono">{publishedAgent?.slug}</code> in the agent catalog.
		Callers already compiled keep working until they are recompiled.
	</p>
	{#if agentError}
		<p class="mt-3 text-support text-failed-text" role="alert">{agentError}</p>
	{/if}
	<div class="mt-5 flex justify-end gap-2">
		<Button variant="text" disabled={agentBusy} onclick={() => (unpublishOpen = false)}>
			Cancel
		</Button>
		<Button
			variant="danger"
			disabled={agentBusy}
			onclick={() => void unpublishAgent()}
			testid="confirm-unpublish-agent"
		>
			{agentBusy ? 'Unpublishing…' : 'Unpublish'}
		</Button>
	</div>
</Dialog>
