<script lang="ts" module>
	function cap(s: string) {
		return s.charAt(0).toUpperCase() + s.slice(1);
	}
</script>

<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Id } from '#lib/api/types.js';
	import { app, reloadSpaces, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { checkSpaceName } from '#lib/domain/validation.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import IconPicker from '#lib/ui/IconPicker.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import { shell } from './shell.svelte.js';

	// Creating a space (06).
	const tree = $derived(spaceTree());
	const first = $derived(tree.firstDimension());
	const second = $derived(tree.dimensions.find((d) => d.position === 1));
	const hasSpaces = $derived(tree.spaces.length > 1);

	let name = $state('');
	let icon = $state<string | null>(null);
	const pickIcon = (v: string | null) => {
		icon = v;
	};
	let parentId = $state<Id>('');
	let kind = $state<string>('');
	let saving = $state(false);
	let serverError = $state<string | null>(null);

	$effect(() => {
		if (shell.newSpace.open) {
			name = '';
			icon = null;
			parentId = shell.newSpace.parentId ?? tree.top.id;
			kind = first?.id ?? '';
			serverError = null;
		}
	});

	const topLevel = $derived(parentId === tree.top.id);
	const askKind = $derived(!!second && topLevel);
	const isRegion = $derived(askKind && kind === second?.id);
	const dimensionId = $derived(
		topLevel ? (askKind ? kind : (first?.id ?? null)) : (tree.get(parentId)?.dimensionId ?? null)
	);
	const check = $derived(
		name.trim() ? checkSpaceName(tree, { name, parentId, dimensionId }) : null
	);
	const line = $derived(serverError ?? (check && !check.ok ? check.error : check?.warning) ?? null);
	const blocked = $derived(!name.trim() || (check !== null && !check.ok) || saving);
	const insideOptions = $derived(tree.spaces.filter((s) => s.parentId !== null));
	const clashSpace = $derived.by(() => {
		if (!check?.ok || !check.warning || !name.trim()) return null;
		const needle = name.trim().toLowerCase();
		return (
			tree.spaces.find(
				(s) =>
					s.dimensionId !== null &&
					s.dimensionId !== dimensionId &&
					s.name.trim().toLowerCase() === needle
			) ?? null
		);
	});
	const parentLabel = $derived(tree.get(parentId)?.name ?? app.workspace?.name ?? 'this space');

	async function create(e: SubmitEvent) {
		e.preventDefault();
		if (blocked) return;
		saving = true;
		const region = isRegion;
		try {
			const { data } = await core.createSpace({
				name: name.trim(),
				parentId: region ? tree.top.id : parentId,
				dimensionId: askKind ? kind : undefined,
				icon
			});
			await reloadSpaces();
			shell.newSpace = { open: false, parentId: null };
			// A new region is added to the regions list and the person stays where they were (06).
			if (!region) await goto(spaceHref(data.id));
		} catch (err) {
			serverError =
				err instanceof ApiRequestError ? err.message : 'The space could not be created.';
		} finally {
			saving = false;
		}
	}
</script>

<Dialog bind:open={shell.newSpace.open} title="New space">
	<form class="mt-5 flex flex-col gap-4" onsubmit={create}>
		<div class="flex flex-col gap-1.5">
			<label class="text-support font-medium" for="space-name">Name</label>
			<div class="flex items-center gap-2">
				<IconPicker name={name.trim()} {icon} size={32} onpick={pickIcon} />
				<!-- svelte-ignore a11y_autofocus -->
				<input
					id="space-name"
					class="h-9 min-w-0 flex-1 rounded-control border border-hairline px-3 focus:border-border-focus"
					placeholder="e.g. Partnerships"
					maxlength={60}
					bind:value={name}
					oninput={() => (serverError = null)}
					autofocus
					data-testid="space-name"
				/>
			</div>
		</div>
		{#if askKind && first && second}
			<div class="flex items-center gap-3">
				<span class="text-support font-medium">It is a</span>
				<Segmented
					label="It is a"
					bind:value={kind}
					options={[
						{ value: first.id, label: cap(first.noun) },
						{ value: second.id, label: cap(second.noun) }
					]}
				/>
			</div>
		{:else if second && !topLevel && dimensionId}
			<!-- Inside a space, the new one is of the same kind: say so rather than ask. -->
			<p class="text-support text-muted" data-testid="space-kind-note">
				It will be a {tree.dimension(dimensionId)?.noun ?? 'space'}, like {tree.get(parentId)
					?.name}.
			</p>
		{/if}
		{#if hasSpaces && !isRegion}
			<label class="flex flex-col gap-1.5">
				<span class="text-support font-medium">Inside</span>
				<select
					class="h-9 rounded-control border border-hairline bg-white px-2.5"
					bind:value={parentId}
					data-testid="space-parent"
				>
					<option value={tree.top.id}>{app.workspace?.name} (top level)</option>
					{#each insideOptions as s (s.id)}
						<option value={s.id}>
							{[...s.path.slice(1).map((p) => p.name), s.name].join(' › ')}
						</option>
					{/each}
				</select>
			</label>
		{/if}
		{#if line}
			{@const isError = Boolean(serverError || (check && !check.ok))}
			<div>
				<p
					class="text-support {isError ? 'text-failed-text' : 'text-waiting-text'}"
					role="alert"
					data-testid="space-check"
				>
					{line}
				</p>
				{#if clashSpace && !serverError}
					<div class="mt-2">
						<Button
							variant="secondary"
							onclick={() => {
								const target = spaceHref(parentId, 'overview', clashSpace.id);
								shell.newSpace = { open: false, parentId: null };
								void goto(target);
							}}
							testid="tag-instead"
						>
							Tag {parentLabel}'s work with {clashSpace.name} instead
						</Button>
					</div>
				{/if}
			</div>
		{/if}
		<p class="text-support text-muted">
			{isRegion
				? second && first
					? `${cap(second.noun)}s cut across ${first.noun}s: any workflow can be tagged with one.`
					: 'Tags cut across spaces: any workflow can be tagged with one.'
				: 'You land in the new space. It starts empty.'}
		</p>
		<div class="mt-1 flex justify-end gap-2">
			<Button variant="text" onclick={() => (shell.newSpace.open = false)}>Cancel</Button>
			<Button variant="primary" type="submit" disabled={blocked} testid="create-space">
				{saving ? 'Creating…' : 'Create space'}
			</Button>
		</div>
	</form>
</Dialog>
