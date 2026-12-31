<script lang="ts">
	import { goto } from '$app/navigation';
	import Ellipsis from '@lucide/svelte/icons/ellipsis';
	import FolderInput from '@lucide/svelte/icons/folder-input';
	import Pencil from '@lucide/svelte/icons/pencil';
	import Trash from '@lucide/svelte/icons/trash';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { Id, Space, SpaceRemoval } from '#lib/api/types.js';
	import { reloadSpaces, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import { changeErrorWords, checkRename, moveTargets, removalWords } from './space-edit';

	// Changing a space (06): rename, move and remove, behind the space header's ⋯ menu.
	let { space }: { space: Space } = $props();
	const tree = $derived(spaceTree());

	let menuOpen = $state(false);
	let triggerEl: HTMLButtonElement | undefined = $state();
	let menuEl: HTMLDivElement | undefined = $state();
	let dialog = $state<'rename' | 'move' | 'remove' | null>(null);
	let busy = $state(false);
	let serverError = $state<string | null>(null);

	// Rename
	let name = $state('');
	const renameCheck = $derived(checkRename(tree, space, name));
	const renameLine = $derived(
		serverError ?? (!renameCheck.ok ? renameCheck.error : renameCheck.warning) ?? null
	);

	// Move
	let target = $state<Id>('');
	const targets = $derived(moveTargets(tree, space));
	const dimensionNoun = $derived(tree.dimension(space.dimensionId)?.noun ?? null);
	const movable = $derived(targets.some((t) => !t.current));

	// Remove
	let removal = $state<SpaceRemoval | null>(null);
	const hasInside = $derived(tree.childrenOf(space.id).length > 0);

	function open(which: 'rename' | 'move' | 'remove') {
		menuOpen = false;
		serverError = null;
		busy = false;
		if (which === 'rename') name = space.name;
		// Nothing is picked for the person: Move stays off until they choose where.
		if (which === 'move') target = '';
		if (which === 'remove') {
			removal = null;
			if (!hasInside) void countRemoval();
		}
		dialog = which;
	}

	function failure(err: unknown): string {
		if (err instanceof ApiRequestError) return changeErrorWords(err.code, space, err.message);
		return changeErrorWords('', space, '');
	}

	async function countRemoval() {
		try {
			const { data } = await core.removeSpace(space.id, { dryRun: true });
			removal = data;
		} catch (err) {
			serverError = failure(err);
		}
	}

	async function rename(e: SubmitEvent) {
		e.preventDefault();
		if (!renameCheck.ok || busy) return;
		busy = true;
		try {
			const { data } = await core.updateSpace(space.id, { name: name.trim() });
			await reloadSpaces();
			dialog = null;
			// Its slug follows its name, so its address changes.
			await goto(spaceHref(data.id), { replaceState: true });
		} catch (err) {
			serverError = failure(err);
		} finally {
			busy = false;
		}
	}

	async function move(e: SubmitEvent) {
		e.preventDefault();
		if (!target || busy) return;
		busy = true;
		try {
			const { data } = await core.updateSpace(space.id, { parentId: target });
			await reloadSpaces();
			dialog = null;
			notify({
				tone: 'plain',
				title: `${data.name} moved to ${tree.get(target)?.name ?? 'its new place'}`,
				text: null
			});
			await goto(spaceHref(data.id), { replaceState: true });
		} catch (err) {
			serverError = failure(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (busy || hasInside) return;
		busy = true;
		const parent = space.parentId ?? tree.top.id;
		const name = space.name;
		try {
			await core.removeSpace(space.id);
			dialog = null;
			// Leave first: the page is for a space that no longer exists.
			await goto(spaceHref(parent), { replaceState: true });
			await reloadSpaces();
			notify({ tone: 'plain', title: `${name} removed`, text: null });
		} catch (err) {
			serverError = failure(err);
		} finally {
			busy = false;
		}
	}

	function closeMenu(restore = true) {
		menuOpen = false;
		if (restore) triggerEl?.focus();
	}

	function onMenuKey(e: KeyboardEvent) {
		const items = [...(menuEl?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
		const idx = items.indexOf(document.activeElement as HTMLElement);
		if (e.key === 'Escape') {
			e.preventDefault();
			closeMenu();
		} else if (e.key === 'Tab') {
			closeMenu(false);
		} else if (e.key === 'ArrowDown') {
			e.preventDefault();
			items[(idx + 1) % items.length]?.focus();
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			items[(idx - 1 + items.length) % items.length]?.focus();
		}
	}

	$effect(() => {
		if (!menuOpen) return;
		queueMicrotask(() => menuEl?.querySelector<HTMLElement>('[role="menuitem"]')?.focus());
	});

	const itemClass =
		'flex min-h-8 w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-left hover:bg-tint';
	const iconClass = 'size-4 shrink-0 text-muted';
	const inputClass =
		'h-9 w-full min-w-0 rounded-control border border-hairline px-3 focus:border-border-focus';
</script>

<div class="relative">
	<button
		bind:this={triggerEl}
		type="button"
		class="inline-flex h-8 w-8 items-center justify-center rounded-control border border-hairline text-secondary hover:bg-tint hover:text-ink"
		aria-label="More for {space.name}"
		aria-haspopup="menu"
		aria-expanded={menuOpen}
		data-testid="space-more"
		onclick={() => (menuOpen = !menuOpen)}
	>
		<Ellipsis class="size-4" strokeWidth={1.5} aria-hidden="true" />
	</button>
	{#if menuOpen}
		<button
			type="button"
			tabindex="-1"
			class="fixed inset-0 z-40 cursor-default"
			aria-label="Close the menu"
			onclick={() => closeMenu(false)}
		></button>
		<div
			bind:this={menuEl}
			class="absolute top-9 right-0 z-50 w-48 rounded-container border border-hairline bg-white p-1.5 text-support shadow-popover"
			role="menu"
			aria-label="More for {space.name}"
			tabindex="-1"
			onkeydown={onMenuKey}
			data-testid="space-more-menu"
		>
			<button type="button" role="menuitem" class={itemClass} onclick={() => open('rename')}>
				<Pencil class={iconClass} strokeWidth={1.5} aria-hidden="true" />Rename…
			</button>
			<button type="button" role="menuitem" class={itemClass} onclick={() => open('move')}>
				<FolderInput class={iconClass} strokeWidth={1.5} aria-hidden="true" />Move…
			</button>
			<button
				type="button"
				role="menuitem"
				class="{itemClass} text-failed-text"
				onclick={() => open('remove')}
			>
				<Trash class="size-4 shrink-0" strokeWidth={1.5} aria-hidden="true" />Remove…
			</button>
		</div>
	{/if}
</div>

{#if dialog === 'rename'}
	<Dialog open={true} title="Rename {space.name}" onclose={() => (dialog = null)}>
		<form class="mt-5 flex flex-col gap-4" onsubmit={rename} data-testid="rename-space">
			<label class="flex flex-col gap-1.5">
				<span class="text-support font-medium">Name</span>
				<!-- svelte-ignore a11y_autofocus -->
				<input
					class={inputClass}
					maxlength={60}
					bind:value={name}
					oninput={() => (serverError = null)}
					autofocus
					data-testid="rename-space-name"
				/>
			</label>
			{#if renameLine}
				<p
					class="text-support {serverError || !renameCheck.ok
						? 'text-failed-text'
						: 'text-waiting-text'}"
					role="alert"
				>
					{renameLine}
				</p>
			{/if}
			<p class="text-support text-muted">
				Its address changes with its name. What is inside it stays as it is.
			</p>
			<div class="mt-1 flex justify-end gap-2">
				<Button variant="text" onclick={() => (dialog = null)}>Cancel</Button>
				<Button
					variant="primary"
					type="submit"
					disabled={!renameCheck.ok || busy}
					testid="rename-space-save"
				>
					Rename
				</Button>
			</div>
		</form>
	</Dialog>
{:else if dialog === 'move'}
	<Dialog open={true} title="Move {space.name}" onclose={() => (dialog = null)}>
		<form class="mt-5 flex flex-col gap-4" onsubmit={move} data-testid="move-space">
			{#if movable}
				<!-- A fieldset is as wide as its content unless told otherwise: long paths would spill. -->
				<fieldset class="flex min-w-0 flex-col gap-1">
					<legend class="mb-1.5 text-support font-medium">Move it inside</legend>
					{#if dimensionNoun}<p class="mb-1.5 text-meta text-muted">
							A {dimensionNoun} sits at the top or inside another {dimensionNoun}.
						</p>{/if}
					<div class="max-h-72 overflow-y-auto rounded-control border border-hairline p-1">
						{#each targets as t (t.id)}
							<label
								class="flex min-h-8 items-center gap-2 rounded-control px-2 py-1 {t.current
									? 'text-muted'
									: 'hover:bg-tint'}"
							>
								<input
									type="radio"
									name="move-target"
									value={t.id}
									bind:group={target}
									onchange={() => (serverError = null)}
									disabled={t.current}
								/>
								<span class="min-w-0 truncate">{t.label}</span>
								{#if t.current}<span class="ml-auto text-meta">Here now</span>{/if}
							</label>
						{/each}
					</div>
				</fieldset>
				<p class="text-support text-muted">
					Everything inside goes with it. Its address, and the paths shown for its work, change;
					links to the old address stop working.
				</p>
			{:else}
				<p class="text-support text-secondary">
					There is nowhere else for {space.name} to go: it can move only among spaces of its own kind.
				</p>
			{/if}
			{#if serverError}
				<p class="text-support text-failed-text" role="alert">{serverError}</p>
			{/if}
			<div class="mt-1 flex justify-end gap-2">
				<Button variant="text" onclick={() => (dialog = null)}>Cancel</Button>
				{#if movable}
					<Button
						variant="primary"
						type="submit"
						disabled={!target || busy}
						testid="move-space-save"
					>
						Move
					</Button>
				{/if}
			</div>
		</form>
	</Dialog>
{:else if dialog === 'remove'}
	<Dialog open={true} title="Remove {space.name}" onclose={() => (dialog = null)}>
		<div class="mt-5 flex flex-col gap-3" data-testid="remove-space">
			{#if hasInside}
				<p class="text-support text-secondary">
					{space.name} has spaces inside it. Move or remove them first.
				</p>
			{:else if removal}
				<ul
					class="flex flex-col gap-1.5 text-support text-secondary"
					data-testid="remove-space-what"
				>
					{#each removalWords(tree, space, removal) as line (line)}
						<li>{line}</li>
					{/each}
				</ul>
				<p class="text-support text-muted">Runs and their history stay as they are.</p>
			{:else if !serverError}
				<p class="text-support text-muted">Checking what is in it…</p>
			{/if}
			{#if serverError}
				<div class="flex flex-wrap items-center gap-3">
					<p class="text-support text-failed-text" role="alert">{serverError}</p>
					{#if !hasInside && !removal}
						<Button
							variant="secondary"
							onclick={() => {
								serverError = null;
								void countRemoval();
							}}
						>
							Try again
						</Button>
					{/if}
				</div>
			{/if}
			<div class="mt-2 flex justify-end gap-2">
				<Button variant="text" onclick={() => (dialog = null)}>
					{hasInside ? 'Close' : 'Cancel'}
				</Button>
				{#if !hasInside}
					<Button
						variant="danger"
						disabled={!removal || busy}
						onclick={() => void remove()}
						testid="remove-space-confirm"
					>
						Remove {space.name}
					</Button>
				{/if}
			</div>
		</div>
	</Dialog>
{/if}
