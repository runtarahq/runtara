<script lang="ts">
	import { personName } from '#lib/app/people.svelte.js';
	import { ApiRequestError, management } from '#lib/api/client.js';
	import type { ApiKey, ApiKeyScopeInput, Permission } from '#lib/api/types.js';
	import { can, session } from '#lib/app/session.svelte.js';
	import { ago, plural } from '#lib/domain/format.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import Button from '#lib/ui/Button.svelte';
	import { copyText } from '#lib/ui/clipboard.js';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';

	let {
		// eslint-disable-next-line @typescript-eslint/no-unused-vars
		admin: _admin = false,
		mcpAddress = null,
		onuncopiedchange
	}: {
		admin?: boolean;
		mcpAddress?: string | null;
		onuncopiedchange?: (uncopied: boolean) => void;
	} = $props();

	type ScopePreset = 'full' | 'read_only' | 'authoring' | 'trigger' | 'custom';
	type ExpiryPreset = 'never' | '30d' | '90d' | '1y' | 'custom';

	const AUTHORING_PERMISSIONS = [
		'workflow:read',
		'workflow:create',
		'workflow:update',
		'connection:read',
		'invocation_history:read'
	] as const;

	const TRIGGER_PERMISSIONS = ['workflow:read', 'workflow:execute'] as const;

	const PERMISSION_GROUPS: { label: string; items: { value: string; label: string }[] }[] = [
		{
			label: 'Workflows',
			items: [
				{ value: 'workflow:read', label: 'Read workflows' },
				{ value: 'workflow:create', label: 'Create workflows' },
				{ value: 'workflow:update', label: 'Edit & publish workflows' },
				{ value: 'workflow:delete', label: 'Delete workflows' },
				{ value: 'workflow:execute', label: 'Start runs' },
				{ value: 'workflow:folder_rename', label: 'Organize spaces' }
			]
		},
		{
			label: 'Runs & History',
			items: [
				{ value: 'invocation_history:read', label: 'Read run history & results' },
				{ value: 'invocation_history:delete', label: 'Delete run history' }
			]
		},
		{
			label: 'Starts (Triggers)',
			items: [
				{ value: 'trigger:read', label: 'Read starts' },
				{ value: 'trigger:create', label: 'Create starts' },
				{ value: 'trigger:update', label: 'Edit & pause starts' },
				{ value: 'trigger:delete', label: 'Remove starts' }
			]
		},
		{
			label: 'Connections',
			items: [
				{ value: 'connection:read', label: 'Read connections' },
				{ value: 'connection:create', label: 'Create connections' },
				{ value: 'connection:update', label: 'Edit connections' },
				{ value: 'connection:delete', label: 'Delete connections' }
			]
		},
		{
			label: 'Records & Analytics',
			items: [
				{ value: 'database:read', label: 'Read records' },
				{ value: 'database:create', label: 'Create records' },
				{ value: 'database:update', label: 'Update records' },
				{ value: 'database:delete', label: 'Delete records' },
				{ value: 'analytics:read', label: 'Read usage & analytics' }
			]
		}
	];

	const ALL_GROUP_PERMISSIONS = PERMISSION_GROUPS.flatMap((g) => g.items.map((i) => i.value));

	let keys = $state<ApiKey[] | null>(null);
	let keysError = $state(false);
	let keyName = $state('');
	let scopePreset = $state<ScopePreset>('full');
	let customPermissions = $state<string[]>([...AUTHORING_PERMISSIONS]);
	let expiryPreset = $state<ExpiryPreset>('never');
	let customExpiryDate = $state('');
	let makingKey = $state(false);
	let made = $state<{ id: string; name: string; key: string } | null>(null);
	let copied = $state(false);
	let mcpSnippetCopied = $state(false);
	let revoking = $state<ApiKey | null>(null);
	let revokingBusy = $state(false);
	let revokeError = $state<string | null>(null);
	let keyError = $state<string | null>(null);

	let mcpModalKey = $state<ApiKey | null>(null);
	let mcpModalCopied = $state(false);

	const hasScopedCeiling = $derived(
		Boolean(session.me?.permissions && Object.keys(session.me.permissions).length > 0)
	);

	function isPermissionAllowed(perm: string): boolean {
		if (!hasScopedCeiling) return true;
		return can(perm as Permission);
	}

	const allowedPermissionSet = $derived(
		new Set(ALL_GROUP_PERMISSIONS.filter((p) => isPermissionAllowed(p)))
	);

	const visiblePermissionGroups = $derived(
		PERMISSION_GROUPS.map((g) => ({
			...g,
			items: g.items.filter((item) => allowedPermissionSet.has(item.value))
		})).filter((g) => g.items.length > 0)
	);

	const authoringAllowed = $derived(
		AUTHORING_PERMISSIONS.every((p) => allowedPermissionSet.has(p))
	);
	const triggerAllowed = $derived(TRIGGER_PERMISSIONS.every((p) => allowedPermissionSet.has(p)));

	$effect(() => {
		onuncopiedchange?.(Boolean(made && !copied));
	});

	$effect(() => {
		if (scopePreset === 'authoring' && !authoringAllowed) scopePreset = 'full';
		else if (scopePreset === 'trigger' && !triggerAllowed) scopePreset = 'full';
		else if (scopePreset === 'custom' && allowedPermissionSet.size === 0) scopePreset = 'full';

		const filtered = customPermissions.filter((p) => allowedPermissionSet.has(p));
		if (filtered.length !== customPermissions.length) {
			if (filtered.length > 0) {
				customPermissions = filtered;
			} else {
				const defaults = AUTHORING_PERMISSIONS.filter((p) => allowedPermissionSet.has(p));
				if (defaults.length > 0) {
					customPermissions = [...defaults];
				} else {
					const first = ALL_GROUP_PERMISSIONS.find((p) => allowedPermissionSet.has(p));
					customPermissions = first ? [first] : [];
				}
			}
		}
	});

	function loadKeys() {
		keysError = false;
		management.apiKeys().then(
			(k) => (keys = k),
			() => (keysError = true)
		);
	}

	$effect(() => {
		loadKeys();
	});

	const activeKeys = $derived((keys ?? []).filter((k) => !k.is_revoked));
	const revokedCount = $derived((keys ?? []).length - activeKeys.length);

	function resolvedScope(): ApiKeyScopeInput | null {
		switch (scopePreset) {
			case 'full':
				return 'full';
			case 'read_only':
				return 'read_only';
			case 'authoring':
				return AUTHORING_PERMISSIONS.filter((p) => allowedPermissionSet.has(p));
			case 'trigger':
				return TRIGGER_PERMISSIONS.filter((p) => allowedPermissionSet.has(p));
			case 'custom':
				return customPermissions.filter((p) => allowedPermissionSet.has(p));
		}
	}

	function resolvedExpiresAt(): string | null {
		if (expiryPreset === 'never') return null;
		if (expiryPreset === 'custom') {
			if (!customExpiryDate) return null;
			const parsed = new Date(`${customExpiryDate}T23:59:59Z`);
			return Number.isNaN(parsed.getTime()) ? null : parsed.toISOString();
		}
		const days = expiryPreset === '30d' ? 30 : expiryPreset === '90d' ? 90 : 365;
		return new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString();
	}

	const customDateValid = $derived(
		expiryPreset !== 'custom' ||
			(Boolean(customExpiryDate) &&
				!Number.isNaN(new Date(`${customExpiryDate}T23:59:59Z`).getTime()) &&
				new Date(`${customExpiryDate}T23:59:59Z`).getTime() > Date.now())
	);

	const canSubmit = $derived(
		Boolean(keyName.trim()) &&
			!makingKey &&
			(scopePreset !== 'custom' || customPermissions.length > 0) &&
			customDateValid
	);

	function togglePermission(perm: string, checked: boolean) {
		customPermissions = checked
			? [...new Set([...customPermissions, perm])]
			: customPermissions.filter((p) => p !== perm);
	}

	function parseStoredScope(raw: string | null | undefined): {
		label: string;
		unknown: boolean;
	} {
		if (!raw || raw === 'full') return { label: 'Full access', unknown: false };
		if (raw === 'read_only') return { label: 'Read-only · inspect only', unknown: false };
		let list: string[] | null = null;
		if (raw.startsWith('[')) {
			try {
				const parsed: unknown = JSON.parse(raw);
				if (Array.isArray(parsed) && parsed.every((x) => typeof x === 'string')) {
					list = parsed;
				}
			} catch {
				list = null;
			}
		} else if (raw.includes(':') || raw.includes(',')) {
			list = raw
				.split(',')
				.map((s) => s.trim())
				.filter(Boolean);
		}
		if (!list) return { label: `Unknown scope (${raw})`, unknown: true };
		const set = new Set(list);
		if (
			set.size === AUTHORING_PERMISSIONS.length &&
			AUTHORING_PERMISSIONS.every((p) => set.has(p))
		) {
			return { label: 'Authoring (no deploy) · read, draft, dry-run', unknown: false };
		}
		if (set.size === TRIGGER_PERMISSIONS.length && TRIGGER_PERMISSIONS.every((p) => set.has(p))) {
			return { label: 'Run trigger only · read & run', unknown: false };
		}
		return {
			label: `Restricted · ${plural(list.length, 'permission')}`,
			unknown: false
		};
	}

	function formatExpiry(expiresAt: string | null | undefined): {
		text: string;
		expired: boolean;
	} {
		if (!expiresAt) return { text: 'no expiry', expired: false };
		const ms = Date.parse(expiresAt);
		if (Number.isNaN(ms)) return { text: 'no expiry', expired: false };
		const diff = ms - Date.now();
		if (diff <= 0) return { text: 'expired', expired: true };
		const days = Math.ceil(diff / (24 * 60 * 60 * 1000));
		if (days <= 1) return { text: 'expires within 1 day', expired: false };
		if (days <= 365) return { text: `expires in ${days} days`, expired: false };
		return { text: `expires ${expiresAt.slice(0, 10)}`, expired: false };
	}

	function buildMcpConfig(secret: string): string {
		const url = mcpAddress?.trim() || 'http://localhost:7001/mcp';
		return JSON.stringify(
			{
				mcpServers: {
					runtara: {
						url,
						headers: {
							Authorization: `Bearer ${secret}`
						}
					}
				}
			},
			null,
			2
		);
	}

	async function makeKey(e: SubmitEvent) {
		e.preventDefault();
		if (!canSubmit) return;
		makingKey = true;
		keyError = null;
		try {
			const scope = resolvedScope();
			const expires_at = resolvedExpiresAt();
			const name = keyName.trim();
			const k =
				scope === 'full' && !expires_at
					? await management.createApiKey(name)
					: await management.createApiKey({ name, scope, expires_at });
			made = { id: k.id, name: k.name, key: k.key };
			keyName = '';
			copied = false;
			mcpSnippetCopied = false;
			loadKeys();
		} catch (err) {
			keyError = err instanceof ApiRequestError ? err.message : 'The key could not be made.';
		} finally {
			makingKey = false;
		}
	}

	function openRevoke(k: ApiKey) {
		revokeError = null;
		revoking = k;
	}
	function closeRevoke() {
		if (revokingBusy) return;
		revokeError = null;
		revoking = null;
	}
	async function revoke() {
		const k = revoking;
		if (!k || revokingBusy) return;
		revokingBusy = true;
		revokeError = null;
		try {
			await management.revokeApiKey(k.id);
			revoking = null;
			loadKeys();
		} catch (err) {
			revokeError = err instanceof ApiRequestError ? err.message : 'The key could not be revoked.';
		} finally {
			revokingBusy = false;
		}
	}

	async function copyKey() {
		if (!made) return;
		if (await copyText(made.key)) {
			copied = true;
			keyError = null;
		} else {
			keyError = 'Could not copy automatically. Select and copy the key instead.';
		}
	}

	async function copyMadeMcpConfig() {
		if (!made) return;
		if (await copyText(buildMcpConfig(made.key))) {
			mcpSnippetCopied = true;
			copied = true;
			keyError = null;
			setTimeout(() => (mcpSnippetCopied = false), 2000);
		} else {
			keyError = 'Could not copy automatically. Open MCP config or copy the key instead.';
		}
	}

	async function copyModalMcpConfig() {
		if (!mcpModalKey) return;
		const secret =
			made && made.id === mcpModalKey.id ? made.key : `${mcpModalKey.key_prefix}<your-secret-key>`;
		if (await copyText(buildMcpConfig(secret))) {
			mcpModalCopied = true;
			setTimeout(() => (mcpModalCopied = false), 2000);
		}
	}

	const minCustomDate = new Date(Date.now() + 24 * 60 * 60 * 1000).toISOString().slice(0, 10);
</script>

<section class="mt-8" aria-label="API keys" data-testid="settings-keys">
	<SectionHead title="API KEYS{keys ? ` · ${activeKeys.length}` : ''}" />
	{#if keysError}
		<LoadError what="API keys" onretry={loadKeys} />
	{:else if keys}
		<p class="mt-2 text-support text-secondary">
			Other systems use a key to start workflows, connect over MCP, and read results. Scope each key
			to only what it needs.
		</p>
		{#if activeKeys.length}
			<ul class="mt-3 rounded-container border border-hairline">
				{#each activeKeys as k (k.id)}
					{@const scopeInfo = parseStoredScope(k.scope)}
					{@const expiry = formatExpiry(k.expires_at)}
					{@const issuer = personName(k.issuing_user_id)}
					<li
						class="flex flex-wrap items-center gap-x-4 gap-y-1.5 border-t border-row px-4 py-3 text-support first:border-t-0"
						data-testid="api-key"
					>
						<div class="min-w-0 flex-1">
							<div class="truncate font-medium text-ink">{k.name}</div>
							<div class="mt-0.5 flex flex-wrap items-center gap-x-1.5 text-meta text-muted">
								<span
									class={scopeInfo.unknown ? 'text-waiting-text' : ''}
									data-testid="api-key-scope"
								>
									{scopeInfo.label}
								</span>
								<span aria-hidden="true">·</span>
								<span class={expiry.expired ? 'text-failed-text' : ''} data-testid="api-key-expiry">
									{expiry.text}
								</span>
								{#if issuer}
									<span aria-hidden="true">·</span>
									<span>by {issuer}</span>
								{/if}
							</div>
						</div>
						<span class="mono text-meta text-muted">{k.key_prefix}…</span>
						<span class="text-meta whitespace-nowrap text-muted">
							{k.last_used_at ? `used ${ago(k.last_used_at)}` : 'never used'}
						</span>
						<div class="flex items-center gap-3">
							<button
								type="button"
								class="inline-flex h-8 items-center text-support font-medium text-link hover:text-link-hover"
								onclick={() => {
									mcpModalCopied = false;
									mcpModalKey = k;
								}}
								data-testid="open-mcp-config"
							>
								MCP config
							</button>
							<Button variant="text" onclick={() => openRevoke(k)} testid="revoke-key">
								Revoke
							</Button>
						</div>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="mt-3 text-support text-muted">No keys yet.</p>
		{/if}
		{#if revokedCount}
			<p class="mt-2 text-support text-muted">{plural(revokedCount, 'revoked key')} not shown.</p>
		{/if}
		{#if made}
			<div
				class="mt-3 rounded-container border border-ok-border bg-ok-surface p-4 text-support"
				data-testid="new-key"
			>
				<p>
					<span class="font-medium">{made.name}</span> is ready. Copy the key now: it is not shown again.
				</p>
				<div class="mt-2 flex flex-wrap items-center gap-2">
					<code
						class="min-w-0 flex-1 truncate rounded-control border border-hairline bg-white px-3 py-1.5 mono"
						data-testid="new-key-value"
					>
						{made.key}
					</code>
					<Button onclick={copyKey}>{copied ? 'Copied' : 'Copy'}</Button>
					<Button onclick={copyMadeMcpConfig} testid="copy-mcp-config">
						{mcpSnippetCopied ? 'MCP JSON ready' : 'MCP config'}
					</Button>
					<Button
						variant="text"
						onclick={() => {
							made = null;
							keyError = null;
						}}
					>
						Done
					</Button>
				</div>
				{#if keyError}<p class="mt-2 text-support text-failed-text" role="alert">
						{keyError}
					</p>{/if}
			</div>
		{:else}
			<form class="mt-3 flex flex-col gap-3" onsubmit={makeKey}>
				<div class="flex flex-wrap items-center gap-2">
					<input
						class="h-8 w-full rounded-control border border-hairline bg-white px-3 text-support focus:border-border-focus sm:w-56"
						placeholder="What it is for, e.g. Cursor MCP"
						aria-label="Key name"
						bind:value={keyName}
						data-testid="key-name"
					/>
					<select
						class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support focus:border-border-focus"
						aria-label="Key scope"
						bind:value={scopePreset}
						data-testid="key-scope"
					>
						<option value="full">Full access</option>
						<option value="read_only">Read-only</option>
						{#if authoringAllowed}
							<option value="authoring">Authoring (no deploy)</option>
						{/if}
						{#if triggerAllowed}
							<option value="trigger">Run trigger only</option>
						{/if}
						{#if allowedPermissionSet.size > 0}
							<option value="custom">Restricted (custom)…</option>
						{/if}
					</select>
					<select
						class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support focus:border-border-focus"
						aria-label="Key expiry"
						bind:value={expiryPreset}
						data-testid="key-expiry"
					>
						<option value="never">Never expires</option>
						<option value="30d">30 days</option>
						<option value="90d">90 days</option>
						<option value="1y">1 year</option>
						<option value="custom">Custom date…</option>
					</select>
					<Button type="submit" disabled={!canSubmit} testid="make-key">
						{makingKey ? 'Making…' : 'Make a key'}
					</Button>
				</div>

				{#if expiryPreset === 'custom'}
					<div class="flex flex-wrap items-center gap-2 text-support">
						<label class="flex items-center gap-2">
							<span class="text-meta text-muted">Expires on</span>
							<input
								type="date"
								min={minCustomDate}
								class="h-8 rounded-control border border-hairline bg-white px-2.5 text-support focus:border-border-focus"
								bind:value={customExpiryDate}
								data-testid="key-custom-expiry"
							/>
						</label>
						{#if customExpiryDate && !customDateValid}
							<span class="text-meta text-failed-text">Pick a future date.</span>
						{/if}
					</div>
				{/if}

				{#if scopePreset === 'custom'}
					<div
						class="rounded-container border border-hairline bg-white p-3.5"
						data-testid="key-custom-permissions"
					>
						<div class="flex flex-wrap items-center justify-between gap-2">
							<span class="text-support font-medium text-ink">
								Allowed permissions ({customPermissions.length})
							</span>
							<span class="text-meta text-muted">
								Restricted keys cap any run they start and never exceed your role.
							</span>
						</div>
						<div class="mt-3 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
							{#each visiblePermissionGroups as group (group.label)}
								<fieldset class="flex flex-col gap-1.5">
									<legend class="mb-1 text-micro font-semibold tracking-eyebrow text-muted">
										{group.label.toUpperCase()}
									</legend>
									{#each group.items as item (item.value)}
										<label class="flex items-center gap-2 text-meta text-ink">
											<input
												type="checkbox"
												checked={customPermissions.includes(item.value)}
												onchange={(e) => togglePermission(item.value, e.currentTarget.checked)}
												data-testid="perm-{item.value}"
											/>
											<span>{item.label}</span>
										</label>
									{/each}
								</fieldset>
							{/each}
						</div>
						{#if customPermissions.length === 0}
							<p class="mt-2 text-meta text-failed-text">Select at least one permission.</p>
						{/if}
					</div>
				{/if}

				{#if keyError}
					<p class="text-support text-failed-text" role="alert">{keyError}</p>
				{/if}
			</form>
		{/if}
	{/if}
</section>

<Dialog
	open={revoking !== null}
	title="Revoke {revoking?.name ?? 'this key'}?"
	onclose={closeRevoke}
>
	<p class="mt-3 text-body text-secondary" data-testid="confirm-text">
		Anything using it stops working at once. This cannot be undone; make a new key instead.
	</p>
	{#if revokeError}
		<p class="mt-3 text-support text-failed-text" role="alert">{revokeError}</p>
	{/if}
	<div class="mt-6 flex justify-end gap-2">
		<Button variant="text" disabled={revokingBusy} onclick={closeRevoke}>Cancel</Button>
		<Button variant="danger" disabled={revokingBusy} onclick={revoke} testid="confirm">
			{revokingBusy ? 'Revoking…' : 'Revoke the key'}
		</Button>
	</div>
</Dialog>

<Dialog
	open={mcpModalKey !== null}
	title="MCP config · {mcpModalKey?.name ?? ''}"
	width={520}
	onclose={() => (mcpModalKey = null)}
>
	{#if mcpModalKey}
		{@const hasSecret = Boolean(made && made.id === mcpModalKey.id)}
		<p class="mt-2 text-support text-secondary">
			Paste this into Claude Desktop, Cursor, or another MCP client.{hasSecret
				? ''
				: ` Replace ${mcpModalKey.key_prefix}<your-secret-key> with the key you saved when creating it.`}
		</p>
		<pre
			class="mt-3 overflow-x-auto rounded-control bg-tint p-3 mono text-meta text-ink"
			data-testid="mcp-config-snippet">{buildMcpConfig(
				hasSecret ? made!.key : `${mcpModalKey.key_prefix}<your-secret-key>`
			)}</pre>
		<div class="mt-5 flex justify-end gap-2">
			<Button variant="text" onclick={() => (mcpModalKey = null)}>Close</Button>
			<Button variant="primary" onclick={copyModalMcpConfig} testid="copy-modal-mcp-config">
				{mcpModalCopied ? 'Copied' : 'Copy snippet'}
			</Button>
		</div>
	{/if}
</Dialog>
