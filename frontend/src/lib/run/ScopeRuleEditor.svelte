<script lang="ts">
	import type { RunPermissionScopePart, RunPermissionScopeRule, Space } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import type { SpaceTree } from '#lib/domain/tree.js';

	interface ScopeItemOption {
		id: string;
		name: string;
		spaceId: string;
		tags: string[];
	}

	let {
		kind,
		value = $bindable<RunPermissionScopeRule>({}),
		tree: treeOverride,
		items = [],
		disabled = false,
		allowAllByDefault = false
	}: {
		kind: 'workflow' | 'connection';
		value: RunPermissionScopeRule;
		tree?: SpaceTree;
		items?: ScopeItemOption[];
		disabled?: boolean;
		/** When true and `allow` is omitted, no-allow means "any except deny"; otherwise `allow` is explicit. */
		allowAllByDefault?: boolean;
	} = $props();

	const tree = $derived.by(() => {
		if (treeOverride) return treeOverride;
		try {
			return spaceTree();
		} catch {
			return null;
		}
	});

	const firstDim = $derived(tree?.firstDimension());
	const homeSpaces = $derived<Space[]>(
		tree
			? [
					tree.top,
					...tree.spaces
						.filter((s) => s.parentId !== null && s.dimensionId === (firstDim?.id ?? null))
						.sort((a, b) => tree.fullPath(a.id).localeCompare(tree.fullPath(b.id)))
				]
			: []
	);
	const tagSpaces = $derived<Space[]>(
		tree
			? tree.spaces
					.filter((s) => s.parentId !== null && s.dimensionId !== (firstDim?.id ?? null))
					.sort((a, b) => tree.fullPath(a.id).localeCompare(tree.fullPath(b.id)))
			: []
	);

	function hasAny(part: RunPermissionScopePart | undefined): boolean {
		if (!part) return false;
		return Boolean(part.spaces?.length || part.tags?.length || part.ids?.length);
	}

	let showDeny = $state(false);
	$effect.pre(() => {
		if (hasAny(value.deny)) showDeny = true;
	});

	function cleanPart(part: RunPermissionScopePart): RunPermissionScopePart | undefined {
		const out: RunPermissionScopePart = {};
		if (part.spaces?.length) out.spaces = part.spaces;
		if (part.tags?.length) out.tags = part.tags;
		if (part.ids?.length) out.ids = part.ids;
		return Object.keys(out).length ? out : undefined;
	}

	function toggleEntry(side: 'allow' | 'deny', field: 'spaces' | 'tags' | 'ids', entryId: string) {
		if (disabled) return;
		const currentPart = value[side] ?? {};
		const list = currentPart[field] ?? [];
		const nextList = list.includes(entryId)
			? list.filter((x) => x !== entryId)
			: [...list, entryId];
		const nextPart: RunPermissionScopePart = { ...currentPart, [field]: nextList };
		const cleaned = cleanPart(nextPart);
		const nextRule: RunPermissionScopeRule = { ...value };
		if (side === 'allow') {
			if (cleaned) nextRule.allow = cleaned;
			else if (!allowAllByDefault) nextRule.allow = {};
			else delete nextRule.allow;
		} else {
			if (cleaned) nextRule.deny = cleaned;
			else delete nextRule.deny;
		}
		value = nextRule;
	}

	function matchesPart(item: ScopeItemOption, part: RunPermissionScopePart | undefined): boolean {
		if (!part) return false;
		if (part.ids?.includes(item.id)) return true;
		if (tree && part.spaces?.some((sp) => tree.belongs(item, sp))) return true;
		if (!tree && part.spaces?.includes(item.spaceId)) return true;
		if (
			part.tags?.some((tag) =>
				item.tags.some(
					(own) =>
						own === tag ||
						(tree ? tree.within(own, tag) : false) ||
						tree?.get(own)?.slug === tag ||
						tree?.get(own)?.name === tag
				)
			)
		) {
			return true;
		}
		return false;
	}

	const matchedItems = $derived.by(() => {
		if (!items.length) return null;
		return items.filter((item) => {
			if (!hasAny(value.allow)) return false;
			if (hasAny(value.deny) && matchesPart(item, value.deny)) return false;
			return matchesPart(item, value.allow);
		});
	});

	const noun = $derived(kind === 'workflow' ? 'workflow' : 'connection');
	const chipClass = (active: boolean) =>
		`inline-flex h-7 items-center rounded-control border px-2.5 text-meta transition-colors ${
			active
				? 'border-ink bg-ink text-white'
				: 'border-hairline bg-white text-secondary hover:border-border-strong hover:text-ink'
		} disabled:opacity-50`;
</script>

<div class="flex flex-col gap-3 rounded-control bg-tint p-3" data-testid="scope-rule-editor-{kind}">
	<div class="flex flex-col gap-2">
		<div class="flex items-center justify-between gap-2">
			<span class="text-meta font-medium text-ink">Allow</span>
			{#if matchedItems !== null}
				<span class="text-meta text-muted" data-testid="scope-rule-matches">
					matches {matchedItems.length}
					{matchedItems.length === 1 ? noun : `${noun}s`}
					{#if matchedItems.length > 0}
						({matchedItems
							.slice(0, 2)
							.map((m) => m.name)
							.join(', ')}{matchedItems.length > 2 ? ', …' : ''})
					{/if}
				</span>
			{/if}
		</div>

		{#if homeSpaces.length > 0}
			<div class="flex flex-wrap items-center gap-1.5">
				<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">SPACES</span>
				{#each homeSpaces as sp (sp.id)}
					{@const active = value.allow?.spaces?.includes(sp.id) ?? false}
					<button
						type="button"
						{disabled}
						aria-pressed={active}
						class={chipClass(active)}
						onclick={() => toggleEntry('allow', 'spaces', sp.id)}
						data-testid="allow-space-{sp.id}"
					>
						{sp.id === tree?.top.id ? sp.name : (tree?.fullPath(sp.id) ?? sp.name)}
					</button>
				{/each}
			</div>
		{/if}

		{#if tagSpaces.length > 0}
			<div class="flex flex-wrap items-center gap-1.5">
				<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">TAGS</span>
				{#each tagSpaces as tag (tag.id)}
					{@const active =
						value.allow?.tags?.includes(tag.id) || value.allow?.tags?.includes(tag.slug) || false}
					<button
						type="button"
						{disabled}
						aria-pressed={active}
						class={chipClass(active)}
						onclick={() => toggleEntry('allow', 'tags', tag.id)}
						data-testid="allow-tag-{tag.slug || tag.id}"
					>
						{tag.name}
					</button>
				{/each}
			</div>
		{/if}

		{#if items.length > 0}
			<div class="flex flex-wrap items-center gap-1.5">
				<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">
					{kind === 'workflow' ? 'WORKFLOWS' : 'CONNECTIONS'}
				</span>
				{#each items as item (item.id)}
					{@const active = value.allow?.ids?.includes(item.id) ?? false}
					<button
						type="button"
						{disabled}
						aria-pressed={active}
						class={chipClass(active)}
						onclick={() => toggleEntry('allow', 'ids', item.id)}
						data-testid="allow-item-{item.id}"
					>
						{item.name}
					</button>
				{/each}
			</div>
		{/if}

		{#if homeSpaces.length === 0 && tagSpaces.length === 0 && items.length === 0}
			<p class="text-meta text-muted">No spaces, tags, or {noun}s loaded yet.</p>
		{/if}
	</div>

	<div class="border-t border-row pt-2.5">
		<div class="flex items-center justify-between">
			<button
				type="button"
				class="text-meta font-medium text-secondary hover:text-ink"
				aria-expanded={showDeny}
				onclick={() => (showDeny = !showDeny)}
				data-testid="toggle-scope-deny"
			>
				{showDeny ? 'Hide exclusions (deny)' : '+ Exclude specific spaces, tags, or items'}
			</button>
		</div>

		{#if showDeny}
			<div class="mt-2 flex flex-col gap-2">
				{#if homeSpaces.length > 0}
					<div class="flex flex-wrap items-center gap-1.5">
						<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">
							DENY SPACE
						</span>
						{#each homeSpaces as sp (sp.id)}
							{@const active = value.deny?.spaces?.includes(sp.id) ?? false}
							<button
								type="button"
								{disabled}
								aria-pressed={active}
								class={chipClass(active)}
								onclick={() => toggleEntry('deny', 'spaces', sp.id)}
								data-testid="deny-space-{sp.id}"
							>
								{sp.id === tree?.top.id ? sp.name : (tree?.fullPath(sp.id) ?? sp.name)}
							</button>
						{/each}
					</div>
				{/if}

				{#if tagSpaces.length > 0}
					<div class="flex flex-wrap items-center gap-1.5">
						<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">DENY TAG</span>
						{#each tagSpaces as tag (tag.id)}
							{@const active =
								value.deny?.tags?.includes(tag.id) || value.deny?.tags?.includes(tag.slug) || false}
							<button
								type="button"
								{disabled}
								aria-pressed={active}
								class={chipClass(active)}
								onclick={() => toggleEntry('deny', 'tags', tag.id)}
								data-testid="deny-tag-{tag.slug || tag.id}"
							>
								{tag.name}
							</button>
						{/each}
					</div>
				{/if}

				{#if items.length > 0}
					<div class="flex flex-wrap items-center gap-1.5">
						<span class="mr-1 text-micro font-semibold tracking-eyebrow text-muted">
							DENY {kind === 'workflow' ? 'WORKFLOW' : 'CONNECTION'}
						</span>
						{#each items as item (item.id)}
							{@const active = value.deny?.ids?.includes(item.id) ?? false}
							<button
								type="button"
								{disabled}
								aria-pressed={active}
								class={chipClass(active)}
								onclick={() => toggleEntry('deny', 'ids', item.id)}
								data-testid="deny-item-{item.id}"
							>
								{item.name}
							</button>
						{/each}
					</div>
				{/if}
			</div>
		{/if}
	</div>
</div>
