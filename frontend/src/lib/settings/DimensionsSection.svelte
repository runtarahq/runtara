<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Dimension, Space } from '#lib/api/types.js';
	import { hasTree, reloadSpaces, spaceTree } from '#lib/app/app.svelte.js';
	import { canManageWorkspace } from '#lib/app/session.svelte.js';
	import { plural } from '#lib/domain/format.js';
	import { slugify } from '#lib/domain/tree.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';

	let {
		admin = canManageWorkspace(),
		workflowTagCounts = {}
	}: {
		admin?: boolean;
		workflowTagCounts?: Record<string, number>;
	} = $props();

	const tree = $derived(hasTree() ? spaceTree() : null);
	const firstDim = $derived(tree?.firstDimension() ?? null);
	const tagDimensions = $derived<Dimension[]>(
		tree ? tree.dimensions.filter((d) => d.key === 'tags' || d.id !== firstDim?.id) : []
	);
	const primaryTagDim = $derived<Dimension | null>(
		tagDimensions.find((d) => d.key === 'tags') ?? tagDimensions[0] ?? null
	);
	const atDimensionCap = $derived(Boolean(tree && tree.dimensions.length >= 2));
	const tagValues = $derived<Space[]>(
		tree && primaryTagDim
			? tree.spaces
					.filter((s) => s.parentId !== null && s.dimensionId === primaryTagDim.id)
					.sort((a, b) => a.name.localeCompare(b.name))
			: []
	);

	let managing = $state(false);
	let showCustomDim = $state(false);
	let dimName = $state('');
	let dimKey = $state('');
	let dimNoun = $state('');
	let dimNoneLabel = $state('');
	let newTagName = $state('');
	let busy = $state(false);
	let error = $state<string | null>(null);

	function summaryLine(): string {
		if (!primaryTagDim) {
			return 'No tag dimension yet · used by run permissions and MCP scope rules';
		}
		if (tagValues.length === 0) {
			return `${primaryTagDim.name} dimension ready · no tags added yet · used by run permissions and MCP scope rules`;
		}
		const parts = tagValues.slice(0, 4).map((tag) => {
			const count = workflowTagCounts[tag.id] ?? workflowTagCounts[tag.slug];
			return count !== undefined ? `${tag.slug} (${plural(count, 'workflow')})` : tag.slug;
		});
		if (tagValues.length > 4) parts.push(`+${tagValues.length - 4} more`);
		parts.push('used by run permissions and MCP scope rules');
		return parts.join(' · ');
	}

	async function createDefaultTagsDimension() {
		if (!admin || busy || atDimensionCap) return;
		busy = true;
		error = null;
		try {
			await core.createDimension({
				key: 'tags',
				name: 'Tags',
				noun: 'tag',
				noneLabel: 'No tag'
			});
			await reloadSpaces();
		} catch (err) {
			error =
				err instanceof ApiRequestError ? err.message : 'The tag dimension could not be created.';
		} finally {
			busy = false;
		}
	}

	async function createCustomDimension(e: SubmitEvent) {
		e.preventDefault();
		if (!admin || busy || atDimensionCap || !dimName.trim()) return;
		const name = dimName.trim();
		const key = (dimKey.trim() || slugify(name)).replace(/-/g, '_');
		const noun = dimNoun.trim() || name.toLowerCase();
		const noneLabel = dimNoneLabel.trim() || `No ${noun}`;
		busy = true;
		error = null;
		try {
			await core.createDimension({ key, name, noun, noneLabel });
			await reloadSpaces();
			dimName = '';
			dimKey = '';
			dimNoun = '';
			dimNoneLabel = '';
			showCustomDim = false;
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'The dimension could not be created.';
		} finally {
			busy = false;
		}
	}

	async function addTag(tagName: string) {
		const trimmed = tagName.trim();
		if (!admin || busy || !trimmed || !tree || !primaryTagDim) return;
		busy = true;
		error = null;
		try {
			await core.createSpace({
				name: trimmed,
				parentId: tree.top.id,
				dimensionId: primaryTagDim.id
			});
			await reloadSpaces();
			if (tagName === newTagName) newTagName = '';
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'The tag could not be created.';
		} finally {
			busy = false;
		}
	}

	const hasAiToolTag = $derived(
		tagValues.some((t) => t.slug === 'ai-tool' || t.name.toLowerCase() === 'ai-tool')
	);
	const hasEvalSuiteTag = $derived(
		tagValues.some((t) => t.slug === 'eval-suite' || t.name.toLowerCase() === 'eval-suite')
	);
</script>

<div
	class="mt-4 flex flex-wrap items-center justify-between gap-3 rounded-container border border-hairline bg-white px-4 py-3 text-support"
	data-testid="settings-dimensions"
>
	<div class="min-w-0 flex-1">
		<div class="font-medium text-ink">Workflow tags</div>
		<div class="mt-0.5 text-meta text-muted" data-testid="dimensions-summary">
			{summaryLine()}
		</div>
	</div>
	{#if admin}
		<Button
			variant="secondary"
			onclick={() => {
				error = null;
				managing = true;
			}}
			testid="manage-tags-btn"
		>
			{primaryTagDim ? 'Manage tags' : 'Set up tags'}
		</Button>
	{/if}
</div>

<Dialog
	bind:open={managing}
	title="Workflow tags"
	width={480}
	onclose={() => {
		error = null;
		showCustomDim = false;
	}}
>
	<div class="mt-4 space-y-4 text-support" data-testid="manage-tags-dialog">
		{#if !primaryTagDim}
			<p class="text-secondary">
				Add a tag dimension to classify workflows across spaces (such as
				<span class="mono text-ink">ai-tool</span> or
				<span class="mono text-ink">eval-suite</span>). Run permissions and MCP scope rules match
				workflows by these tags.
			</p>
			<div class="flex flex-wrap items-center gap-2">
				{#if !atDimensionCap}
					<Button
						variant="primary"
						disabled={busy}
						onclick={() => void createDefaultTagsDimension()}
						testid="create-tags-dimension-btn"
					>
						{busy ? 'Creating…' : 'Create Tags dimension'}
					</Button>
					<Button
						variant="text"
						onclick={() => (showCustomDim = !showCustomDim)}
						testid="custom-dimension-toggle"
					>
						{showCustomDim ? 'Hide custom' : 'Custom dimension…'}
					</Button>
				{/if}
			</div>
		{:else}
			<p class="text-secondary">
				Tags in <span class="font-medium text-ink">{primaryTagDim.name}</span> are available when placing
				workflows and writing run permission or MCP scope rules.
			</p>

			{#if tagValues.length > 0}
				<ul
					class="divide-y divide-row rounded-container border border-hairline bg-white"
					data-testid="tag-values-list"
				>
					{#each tagValues as tag (tag.id)}
						{@const count = workflowTagCounts[tag.id] ?? workflowTagCounts[tag.slug]}
						<li class="flex items-center justify-between gap-3 px-3.5 py-2">
							<div class="min-w-0">
								<span class="font-medium text-ink">{tag.name}</span>
								<span class="ml-2 mono text-2xs text-muted">{tag.slug}</span>
							</div>
							{#if count !== undefined}
								<span class="text-meta text-muted">{plural(count, 'workflow')}</span>
							{/if}
						</li>
					{/each}
				</ul>
			{:else}
				<p class="rounded-control bg-tint px-3 py-2 text-meta text-muted">
					No tags yet. Add your first tag below.
				</p>
			{/if}

			{#if !hasAiToolTag || !hasEvalSuiteTag}
				<div class="flex flex-wrap items-center gap-2 text-meta">
					<span class="text-muted">Suggested:</span>
					{#if !hasAiToolTag}
						<Button
							variant="secondary"
							disabled={busy}
							onclick={() => void addTag('ai-tool')}
							testid="quick-add-ai-tool"
						>
							+ ai-tool
						</Button>
					{/if}
					{#if !hasEvalSuiteTag}
						<Button
							variant="secondary"
							disabled={busy}
							onclick={() => void addTag('eval-suite')}
							testid="quick-add-eval-suite"
						>
							+ eval-suite
						</Button>
					{/if}
				</div>
			{/if}

			<form
				class="flex items-center gap-2"
				onsubmit={(e) => {
					e.preventDefault();
					void addTag(newTagName);
				}}
			>
				<input
					type="text"
					class="h-8 min-w-0 flex-1 rounded-control border border-hairline bg-white px-3 text-support focus:border-border-focus"
					placeholder="New tag name, e.g. customer-ops"
					aria-label="New tag name"
					bind:value={newTagName}
					disabled={busy}
					data-testid="new-tag-name"
				/>
				<Button
					variant="primary"
					type="submit"
					disabled={!newTagName.trim() || busy}
					testid="add-tag-btn"
				>
					Add tag
				</Button>
			</form>

			{#if tagDimensions.length > 0 && !atDimensionCap}
				<div class="border-t border-row pt-3">
					<button
						type="button"
						class="text-meta font-medium text-link hover:text-link-hover"
						onclick={() => (showCustomDim = !showCustomDim)}
						data-testid="add-another-dimension-btn"
					>
						{showCustomDim ? 'Hide new dimension' : '+ Add another dimension'}
					</button>
				</div>
			{/if}
		{/if}

		{#if showCustomDim && !atDimensionCap}
			<form
				class="space-y-3 rounded-control bg-tint p-3"
				onsubmit={createCustomDimension}
				data-testid="custom-dimension-form"
			>
				<label class="flex flex-col gap-1 text-meta">
					<span class="font-medium text-ink">Dimension name</span>
					<input
						type="text"
						class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support"
						placeholder="e.g. Region"
						bind:value={dimName}
						disabled={busy}
						required
						data-testid="custom-dim-name"
					/>
				</label>
				<div class="grid grid-cols-2 gap-2">
					<label class="flex flex-col gap-1 text-meta">
						<span class="font-medium text-ink">Key</span>
						<input
							type="text"
							class="h-8 rounded-control border border-hairline bg-white px-2.5 mono text-support"
							placeholder="region"
							bind:value={dimKey}
							disabled={busy}
						/>
					</label>
					<label class="flex flex-col gap-1 text-meta">
						<span class="font-medium text-ink">Noun</span>
						<input
							type="text"
							class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support"
							placeholder="region"
							bind:value={dimNoun}
							disabled={busy}
						/>
					</label>
				</div>
				<label class="flex flex-col gap-1 text-meta">
					<span class="font-medium text-ink">Empty label</span>
					<input
						type="text"
						class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support"
						placeholder="No region"
						bind:value={dimNoneLabel}
						disabled={busy}
					/>
				</label>
				<div class="flex justify-end">
					<Button
						variant="primary"
						type="submit"
						disabled={!dimName.trim() || busy}
						testid="create-custom-dimension-btn"
					>
						Create dimension
					</Button>
				</div>
			</form>
		{/if}

		{#if error}
			<p class="text-meta text-failed-text" role="alert">{error}</p>
		{/if}

		<div class="flex justify-end border-t border-row pt-3">
			<Button variant="text" onclick={() => (managing = false)}>Done</Button>
		</div>
	</div>
</Dialog>
