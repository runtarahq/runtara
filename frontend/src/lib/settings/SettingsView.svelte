<script lang="ts">
	import { ApiRequestError, core, management, onboarding } from '#lib/api/client.js';
	import type { AiToolState, ConnectionSummary, People, TenantBlobConfig } from '#lib/api/types.js';
	import { app, reloadSpaces } from '#lib/app/app.svelte.js';
	import { can, canManageWorkspace, session, sessionConfig } from '#lib/app/session.svelte.js';
	import { isBlobStorageConnectionApp } from '#lib/domain/blob-ref.js';
	import { ago, plural } from '#lib/domain/format.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import ApiKeysSection from './ApiKeysSection.svelte';
	import DimensionsSection from './DimensionsSection.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import { beforeNavigate, goto } from '$app/navigation';
	import Button from '#lib/ui/Button.svelte';
	import { copyText } from '#lib/ui/clipboard.js';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Status from '#lib/ui/Status.svelte';

	// Settings (03, "Settings"): the workspace, its people, API keys and the AI tool.
	// One page with sections; changing things needs user_management:access.
	setPage({ plain: [{ label: 'Settings' }] });
	const admin = $derived(canManageWorkspace());
	const isLocalAuth = $derived(
		sessionConfig()?.authMode === 'local' || session.me?.user_id === 'local'
	);
	const ws = $derived(app.workspace!);

	// --- workspace
	let hydratedTenant = $state<string | null>(null);
	let name = $state('');
	let description = $state('');
	let timeZone = $state('');
	let saving = $state(false);
	let saved = $state(false);
	let wsError = $state<string | null>(null);
	$effect.pre(() => {
		if (hydratedTenant !== ws.tenantId) {
			hydratedTenant = ws.tenantId;
			name = ws.name;
			description = ws.description ?? '';
			timeZone = ws.timeZone;
		}
	});
	// Every zone the browser knows, by its current name, with UTC always there (the browser's
	// list leaves it out, so once left it could not be picked again).
	const RENAMED: Record<string, string> = {
		'Asia/Calcutta': 'Asia/Kolkata',
		'Asia/Katmandu': 'Asia/Kathmandu',
		'Asia/Rangoon': 'Asia/Yangon',
		'Asia/Saigon': 'Asia/Ho_Chi_Minh',
		'Europe/Kiev': 'Europe/Kyiv',
		'America/Godthab': 'America/Nuuk'
	};
	const zones = $derived.by(() => {
		const all = Intl.supportedValuesOf('timeZone').map((z) => RENAMED[z] ?? z);
		return [...new Set(['UTC', ws.timeZone, ...all.sort()])];
	});
	const zoneKnown = $derived(zones.includes(timeZone));
	const nameProblem = $derived(name.trim() ? null : 'Give the workspace a name.');
	const changed = $derived(
		name.trim() !== ws.name ||
			description.trim() !== (ws.description ?? '') ||
			timeZone !== ws.timeZone
	);
	// Unsaved changes are not dropped silently: leaving asks first.
	let leaveTo = $state<URL | null>(null);
	let leaving = false;
	beforeNavigate((nav) => {
		if (!admin || !(changed || blobChanged) || leaving || !nav.to || nav.type === 'leave') return;
		nav.cancel();
		leaveTo = nav.to.url;
	});
	function leaveAnyway() {
		const to = leaveTo;
		leaveTo = null;
		if (!to) return;
		leaving = true;
		void goto(to).finally(() => {
			leaving = false;
		});
	}

	async function saveWorkspace(e: SubmitEvent) {
		e.preventDefault();
		if (!changed || nameProblem || !zoneKnown) return;
		saving = true;
		wsError = null;
		try {
			const { data } = await core.updateWorkspace({
				name: name.trim(),
				description: description.trim(),
				timeZone
			});
			app.workspace = data;
			name = data.name;
			description = data.description ?? '';
			timeZone = data.timeZone;
			if (!app.noSpaces) {
				try {
					await reloadSpaces();
				} catch {
					// Workspace save already succeeded; avoid showing a false save error.
				}
			}
			saved = true;
			setTimeout(() => (saved = false), 3000);
		} catch (err) {
			wsError = err instanceof ApiRequestError ? err.message : 'The workspace could not be saved.';
		} finally {
			saving = false;
		}
	}

	// --- people
	let people = $state<People | null>(null);
	let peopleError = $state(false);
	function loadPeople() {
		peopleError = false;
		management.people().then(
			(p) => (people = p),
			() => (peopleError = true)
		);
	}
	loadPeople();

	// --- API keys (delegated to ApiKeysSection)
	let hasUncopiedKey = $state(false);

	// --- file storage (BYO blob store)
	let blobConfig = $state<TenantBlobConfig | null>(null);
	let blobLoadError = $state(false);
	let blobConnections = $state<ConnectionSummary[]>([]);
	let storageMode = $state<'platform_scratch' | 'byo_connection'>('platform_scratch');
	let blobConnectionId = $state('');
	let blobBucket = $state('');
	let blobPrefix = $state('');
	let blobTtlPolicy = $state<'retain' | 'ephemeral'>('retain');
	let blobSaving = $state(false);
	let blobSaved = $state(false);
	let blobError = $state<string | null>(null);

	function hydrateBlobForm(cfg: TenantBlobConfig) {
		blobConfig = cfg;
		storageMode = cfg.storageMode;
		blobConnectionId = cfg.connectionId ?? '';
		blobBucket = cfg.bucket ?? '';
		blobPrefix = cfg.prefix ?? '';
		blobTtlPolicy = cfg.ttlPolicy;
	}

	function loadBlobStorage() {
		blobLoadError = false;
		void core.getTenantBlobConfig().then(
			(cfg) => hydrateBlobForm(cfg),
			() => {
				blobLoadError = true;
			}
		);
		if (canManageWorkspace()) {
			void core.connections({ spaceId: ws.topSpaceId, deep: true, size: 200 }).then(
				(page) => {
					blobConnections = page.data.content.filter((c) => isBlobStorageConnectionApp(c.app));
				},
				() => {
					blobConnections = [];
				}
			);
		}
	}
	loadBlobStorage();

	const blobChanged = $derived.by(() => {
		if (!blobConfig) return false;
		const curConn = storageMode === 'byo_connection' ? blobConnectionId.trim() || null : null;
		const curBucket = storageMode === 'byo_connection' ? blobBucket.trim() || null : null;
		const curPrefix = storageMode === 'byo_connection' ? blobPrefix.trim() || null : null;
		const curTtl = storageMode === 'byo_connection' ? blobTtlPolicy : blobConfig.ttlPolicy;
		return (
			storageMode !== blobConfig.storageMode ||
			curConn !== (blobConfig.connectionId ?? null) ||
			curBucket !== (blobConfig.bucket ?? null) ||
			curPrefix !== (blobConfig.prefix ?? null) ||
			curTtl !== blobConfig.ttlPolicy
		);
	});
	const blobInvalid = $derived(
		storageMode === 'byo_connection' && (!blobConnectionId.trim() || !blobBucket.trim())
	);

	async function saveBlobStorage(e: SubmitEvent) {
		e.preventDefault();
		if (!admin || !blobChanged || blobInvalid || blobSaving) return;
		blobSaving = true;
		blobError = null;
		try {
			const updated = await core.putTenantBlobConfig({
				storageMode,
				connectionId: storageMode === 'byo_connection' ? blobConnectionId.trim() : null,
				bucket: storageMode === 'byo_connection' ? blobBucket.trim() : null,
				prefix: storageMode === 'byo_connection' ? blobPrefix.trim() || null : null,
				ttlPolicy: storageMode === 'byo_connection' ? blobTtlPolicy : 'retain'
			});
			hydrateBlobForm(updated);
			blobSaved = true;
			setTimeout(() => (blobSaved = false), 3000);
		} catch (err) {
			blobError =
				err instanceof ApiRequestError ? err.message : 'File storage settings could not be saved.';
		} finally {
			blobSaving = false;
		}
	}

	// --- AI tool
	let ai = $state<AiToolState | null>(null);
	let mcpCopied = $state(false);
	let mcpCopyError = $state(false);
	async function copyMcpAddress() {
		if (!ai?.mcpAddress) return;
		if (await copyText(ai.mcpAddress)) {
			mcpCopied = true;
			mcpCopyError = false;
			setTimeout(() => (mcpCopied = false), 2000);
		} else {
			mcpCopyError = true;
		}
	}
	void onboarding.aiTool().then(
		(r) => (ai = r.data),
		() => {}
	);
	const toolName = (t: AiToolState['tool']) =>
		t === 'claude'
			? 'Claude'
			: t === 'chatgpt'
				? 'ChatGPT'
				: t === 'grok'
					? 'Grok'
					: t === 'mistral'
						? 'Mistral'
						: t === 'gemini'
							? 'Gemini'
							: 'Your AI tool';

	const row = 'grid grid-cols-1 gap-1.5 sm:grid-cols-kv-md sm:items-center sm:gap-4';
	const field =
		'h-9 w-full rounded-control border border-hairline px-3 text-body focus:border-border-focus disabled:bg-tint disabled:text-secondary';
</script>

<svelte:window
	onbeforeunload={(e: BeforeUnloadEvent) => {
		if ((admin && (changed || blobChanged)) || hasUncopiedKey) e.preventDefault();
	}}
/>

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="settings">
	<h1 class="page-heading">Settings</h1>
	<p class="mt-2 text-secondary">
		{ws.name}{admin ? '' : ' · You can see these settings but not change them.'}
	</p>

	<section class="mt-8" aria-label="Workspace" data-testid="settings-workspace">
		<SectionHead title="WORKSPACE" />
		<form
			class="mt-2 flex flex-col gap-4 rounded-container border border-hairline p-4"
			onsubmit={saveWorkspace}
		>
			<label class={row}>
				<span class="text-support font-medium">Name</span>
				<input
					class={field}
					bind:value={name}
					disabled={!admin}
					maxlength={60}
					aria-invalid={admin && nameProblem ? 'true' : undefined}
					data-testid="workspace-name"
				/>
			</label>
			{#if admin && nameProblem}<div class={row}>
					<span aria-hidden="true"></span>
					<p class="-mt-2 text-support text-failed-text" data-testid="name-problem">
						{nameProblem}
					</p>
				</div>{/if}
			<label class="grid grid-cols-1 gap-1.5 sm:grid-cols-kv-md sm:items-start sm:gap-4">
				<span class="pt-1.5 text-support font-medium">
					What {name.trim() || ws.name || 'your company'} does
				</span>
				<textarea
					rows={3}
					class="w-full rounded-control border border-hairline px-3 py-2 text-body focus:border-border-focus disabled:bg-tint disabled:text-secondary"
					bind:value={description}
					disabled={!admin}
					placeholder="e.g. We sell outdoor gear online and in 12 stores across Germany and Austria."
					data-testid="workspace-description"></textarea>
			</label>
			<label class={row}>
				<span class="text-support font-medium">Time zone</span>
				<!-- Typed with suggestions: some 400 zones are too many to scroll. -->
				<input
					class="{field} bg-white"
					list="time-zones"
					bind:value={timeZone}
					disabled={!admin}
					autocomplete="off"
					spellcheck="false"
					aria-invalid={admin && !zoneKnown ? 'true' : undefined}
					aria-describedby="time-zone-help"
					data-testid="time-zone"
				/>
				<datalist id="time-zones">
					{#each zones as z (z)}<option value={z}></option>{/each}
				</datalist>
			</label>
			<!-- Under the field, in the field's column. -->
			<div class={row}>
				<span aria-hidden="true"></span>
				<p
					id="time-zone-help"
					class="-mt-2 text-support {admin && !zoneKnown ? 'text-failed-text' : 'text-muted'}"
				>
					{admin && !zoneKnown
						? 'Pick a time zone from the list, e.g. UTC or Europe/Berlin.'
						: 'Times across Runtara, and schedules like "every day at 06:00", use this time zone.'}
				</p>
			</div>
			<div class={row}>
				<span class="text-support font-medium">Address</span>
				<span class="mono text-support text-secondary">{ws.host}</span>
			</div>
			{#if admin}
				<div class="flex items-center justify-end gap-3">
					{#if wsError}<span class="text-support text-failed-text" role="alert">
							{wsError}
						</span>{/if}
					{#if saved}<span class="text-support text-secondary" data-testid="saved">
							Saved.
						</span>{/if}
					<Button
						variant="primary"
						type="submit"
						disabled={!changed || !!nameProblem || !zoneKnown || saving}
						testid="save-workspace"
					>
						{saving ? 'Saving…' : 'Save'}
					</Button>
				</div>
			{/if}
		</form>
	</section>

	<section class="mt-8" aria-label="People" data-testid="settings-people">
		<SectionHead title="PEOPLE" />
		{#if peopleError}
			<LoadError what="The people in this workspace" onretry={loadPeople} />
		{:else}
			<div
				class="mt-2 flex flex-wrap items-center justify-between gap-3 rounded-container border border-hairline px-4 py-3 text-support"
			>
				{#if people}
					<span>
						{#if people.members.length === 0 && isLocalAuth}
							Local sign-in mode · 1 local user{people.invitations.length
								? ` · ${plural(people.invitations.length, 'invitation')} waiting`
								: ''}
						{:else}
							{plural(people.members.length, 'member')}{people.invitations.length
								? ` · ${plural(people.invitations.length, 'invitation')} waiting`
								: ''}
						{/if}
					</span>
				{:else}<span class="text-muted">…</span>{/if}
				<Button href="/settings/members" testid="open-team">
					{admin ? 'Invite people' : 'See your team'}
				</Button>
			</div>
		{/if}
	</section>

	<ApiKeysSection
		{admin}
		mcpAddress={ai?.mcpAddress ?? null}
		onuncopiedchange={(v: boolean) => {
			hasUncopiedKey = v;
		}}
	/>

	<section class="mt-8" aria-label="File storage" data-testid="settings-blob-storage">
		<SectionHead title="FILE STORAGE" />
		{#if blobLoadError}
			<LoadError what="File storage settings" onretry={loadBlobStorage} />
		{:else if blobConfig}
			<form
				class="mt-2 flex flex-col gap-4 rounded-container border border-hairline p-4"
				onsubmit={saveBlobStorage}
			>
				<p class="text-support text-secondary">
					Choose where uploaded files, PDFs, and connector attachments are stored for this
					workspace.
				</p>
				<label class={row}>
					<span class="text-support font-medium">Storage backend</span>
					<select
						class="{field} bg-white"
						bind:value={storageMode}
						disabled={!admin}
						data-testid="blob-storage-mode"
					>
						<option value="platform_scratch">Platform scratch (ephemeral)</option>
						<option value="byo_connection">Your own bucket (BYO storage)</option>
					</select>
				</label>
				{#if storageMode === 'byo_connection'}
					<label class={row}>
						<span class="text-support font-medium">Storage connection</span>
						{#if blobConnections.length > 0}
							<select
								class="{field} bg-white"
								bind:value={blobConnectionId}
								disabled={!admin}
								data-testid="blob-storage-connection"
							>
								<option value="">Select a storage connection…</option>
								{#each blobConnections as conn (conn.id)}
									<option value={conn.id}>{conn.title} ({conn.app})</option>
								{/each}
							</select>
						{:else}
							<input
								class="{field} mono"
								bind:value={blobConnectionId}
								disabled={!admin}
								placeholder="Connection ID (e.g. conn_…)"
								data-testid="blob-storage-connection"
							/>
						{/if}
					</label>
					{#if admin && blobConnections.length === 0}
						<div class={row}>
							<span aria-hidden="true"></span>
							<p class="-mt-2 text-meta text-muted">
								No S3, GCS, or Azure Blob Storage connections found yet.
								<a class="link" href="/connect">Connect one</a> first, or enter its connection ID.
							</p>
						</div>
					{/if}
					<label class={row}>
						<span class="text-support font-medium">Bucket / container</span>
						<input
							class={field}
							bind:value={blobBucket}
							disabled={!admin}
							placeholder="my-company-documents"
							data-testid="blob-storage-bucket"
						/>
					</label>
					<label class={row}>
						<span class="text-support font-medium">Key prefix (optional)</span>
						<input
							class={field}
							bind:value={blobPrefix}
							disabled={!admin}
							placeholder="runtara/blobs"
							data-testid="blob-storage-prefix"
						/>
					</label>
					<label class={row}>
						<span class="text-support font-medium">Retention</span>
						<select
							class="{field} bg-white"
							bind:value={blobTtlPolicy}
							disabled={!admin}
							data-testid="blob-storage-ttl"
						>
							<option value="retain">Retain in your bucket</option>
							<option value="ephemeral">Delete when run TTL expires</option>
						</select>
					</label>
				{:else}
					<p class="text-meta text-muted">
						Files in platform scratch storage are isolated to this workspace and expire
						automatically after runs finish.
					</p>
				{/if}
				{#if admin}
					<div class="flex items-center justify-end gap-3">
						{#if blobError}
							<span class="text-support text-failed-text" role="alert">{blobError}</span>
						{/if}
						{#if blobSaved}
							<span class="text-support text-secondary" data-testid="blob-storage-saved">
								Saved.
							</span>
						{/if}
						<Button
							variant="primary"
							type="submit"
							disabled={!blobChanged || blobInvalid || blobSaving}
							testid="save-blob-storage"
						>
							{blobSaving ? 'Saving…' : 'Save'}
						</Button>
					</div>
				{/if}
			</form>
		{/if}
	</section>

	<section class="mt-8" aria-label="AI tool" data-testid="settings-ai">
		<SectionHead title="AI TOOL" />
		{#if ai}
			<div
				class="mt-2 flex flex-wrap items-center justify-between gap-3 rounded-container border border-hairline px-4 py-3 text-support"
			>
				<span data-testid="ai-status">
					{#if ai.status === 'connected'}
						<Status
							tone="ok"
							text="{toolName(ai.tool)} is connected{ai.connectedAt
								? ` · connected ${ago(ai.connectedAt)}`
								: ''}"
						/>
					{:else if ai.status === 'waiting'}
						<Status tone="waiting" text="Waiting for {toolName(ai.tool)}'s first request" />
					{:else}
						<Status tone="muted" text="No AI tool connected" />
					{/if}
				</span>
				{#if can('workflow:update')}<Button href="/welcome?page=7&back=/settings">
						{ai.status === 'connected' ? 'Connect another' : 'Connect your AI tool'}
					</Button>{/if}
			</div>
			<div class="mt-2 flex flex-wrap items-center gap-2 text-support text-muted">
				<span>
					Address for MCP: <span class="mono text-secondary">{ai.mcpAddress}</span>
				</span>
				<Button variant="text" onclick={copyMcpAddress} testid="copy-mcp-address">
					{mcpCopied ? 'Copied' : 'Copy address'}
				</Button>
				{#if mcpCopyError}
					<span class="text-failed-text" role="alert">Could not copy automatically.</span>
				{/if}
			</div>
		{/if}
		<DimensionsSection {admin} />
	</section>

	<section class="mt-8" aria-label="More settings" data-testid="settings-more">
		<SectionHead title="PREFERENCES, LIMITS & OAUTH" />
		<ul class="mt-2 divide-y divide-row rounded-container border border-hairline text-support">
			<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
				<div>
					<div class="font-medium">Your preferences</div>
					<div class="text-meta text-muted">
						Theme, default Studio view, time zone, and display density.
					</div>
				</div>
				<Button href="/settings/preferences" testid="settings-link-preferences">Manage</Button>
			</li>
			<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
				<div>
					<div class="font-medium">Limits & usage</div>
					<div class="text-meta text-muted">
						Live workflow, active run, API key, and rate-limit usage.
					</div>
				</div>
				<Button href="/settings/limits" testid="settings-link-limits">View</Button>
			</li>
			<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
				<div>
					<div class="font-medium">OAuth apps</div>
					<div class="text-meta text-muted">
						Configured platform OAuth applications and CLI management.
					</div>
				</div>
				<Button href="/settings/oauth" testid="settings-link-oauth">View</Button>
			</li>
		</ul>
	</section>
</div>

<Dialog open={leaveTo !== null} title="Leave without saving?" onclose={() => (leaveTo = null)}>
	<p class="mt-3 text-body text-secondary" data-testid="unsaved-settings">
		{#if changed && blobChanged}
			Your changes to the workspace and file storage are not saved yet.
		{:else if blobChanged}
			Your changes to file storage are not saved yet.
		{:else}
			Your changes to the workspace are not saved yet.
		{/if}
	</p>
	<div class="mt-6 flex justify-end gap-2">
		<Button variant="text" onclick={() => (leaveTo = null)}>Keep editing</Button>
		<Button variant="danger" onclick={leaveAnyway} testid="leave-unsaved">Leave</Button>
	</div>
</Dialog>
