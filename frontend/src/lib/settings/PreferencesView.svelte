<script lang="ts">
	import { ApiRequestError, management } from '#lib/api/client.js';
	import type { UserPreferences } from '#lib/api/types.js';
	import { hasTree, setPreferences, spaceTree } from '#lib/app/app.svelte.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';

	setPage({ plain: [{ label: 'Settings', href: '/settings' }, { label: 'Your preferences' }] });

	let loaded = $state(false);
	let loadError = $state(false);
	let theme = $state<'system' | 'light' | 'dark'>('system');
	let timezone = $state('');
	let defaultSpaceId = $state('');
	let studioDefaultMode = $state<'visual' | 'split' | 'code'>('visual');
	let compactDensity = $state(false);
	let saving = $state(false);
	let saved = $state(false);
	let error = $state<string | null>(null);

	const spaces = $derived(hasTree() ? spaceTree().spaces : []);

	function applyLoaded(p: UserPreferences) {
		theme = p.theme ?? 'system';
		timezone = p.timezone ?? '';
		defaultSpaceId = p.defaultSpaceId ?? '';
		studioDefaultMode = p.studioDefaultMode ?? 'visual';
		compactDensity = Boolean(p.compactDensity);
		setPreferences(p);
	}

	function load() {
		loadError = false;
		management.myPreferences().then(
			(p) => {
				applyLoaded(p);
				loaded = true;
			},
			() => (loadError = true)
		);
	}
	load();

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (saving) return;
		saving = true;
		saved = false;
		error = null;
		try {
			const updated = await management.updateMyPreferences({
				theme,
				timezone: timezone.trim() || null,
				defaultSpaceId: defaultSpaceId || null,
				studioDefaultMode,
				compactDensity
			});
			applyLoaded(updated);
			saved = true;
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'Your preferences could not be saved.';
		} finally {
			saving = false;
		}
	}
</script>

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="settings-preferences">
	<h1 class="page-heading">Your preferences</h1>
	<p class="mt-2 text-secondary">
		Personal defaults for this workspace. Saved to your account and applied across sessions.
	</p>

	{#if loadError}
		<LoadError what="Your preferences" onretry={load} />
	{:else if loaded}
		<section class="mt-8" aria-label="Preferences">
			<SectionHead title="DISPLAY & STUDIO DEFAULTS" />
			<form
				class="mt-2 flex flex-col gap-4 rounded-container border border-hairline p-4"
				onsubmit={save}
			>
				<label class="flex flex-col gap-1.5">
					<span class="text-support font-medium">Theme</span>
					<select
						class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
						bind:value={theme}
						data-testid="pref-theme"
					>
						<option value="system">Match system</option>
						<option value="light">Light</option>
						<option value="dark">Dark</option>
					</select>
				</label>

				<label class="flex flex-col gap-1.5">
					<span class="text-support font-medium">Default Studio view</span>
					<select
						class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
						bind:value={studioDefaultMode}
						data-testid="pref-studio-mode"
					>
						<option value="visual">Visual canvas</option>
						<option value="split">Split (canvas + code)</option>
						<option value="code">Code only</option>
					</select>
				</label>

				<label class="flex flex-col gap-1.5">
					<span class="text-support font-medium">Display time zone</span>
					<input
						class="h-9 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
						placeholder="Leave blank to use workspace time zone (e.g. Europe/Warsaw)"
						bind:value={timezone}
						data-testid="pref-timezone"
					/>
				</label>

				{#if spaces.length > 0}
					<label class="flex flex-col gap-1.5">
						<span class="text-support font-medium">Default space</span>
						<select
							class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
							bind:value={defaultSpaceId}
							data-testid="pref-default-space"
						>
							<option value="">Workspace home</option>
							{#each spaces as s (s.id)}
								<option value={s.id}>{spaceTree().fullPath(s.id)}</option>
							{/each}
						</select>
					</label>
				{/if}

				<label class="flex items-center gap-2.5 text-support">
					<input
						type="checkbox"
						class="size-4 rounded border-hairline"
						bind:checked={compactDensity}
						data-testid="pref-compact-density"
					/>
					<span>Compact list density</span>
				</label>

				<div class="flex items-center justify-end gap-3 pt-1">
					{#if error}
						<span class="text-support text-failed-text" role="alert">{error}</span>
					{/if}
					{#if saved}
						<span class="text-support text-secondary" role="status" data-testid="prefs-saved">
							Saved.
						</span>
					{/if}
					<Button variant="primary" type="submit" disabled={saving} testid="save-preferences">
						{saving ? 'Saving…' : 'Save preferences'}
					</Button>
				</div>
			</form>
		</section>
	{/if}
</div>
