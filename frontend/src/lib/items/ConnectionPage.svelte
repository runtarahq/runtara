<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		ConnectionDetail,
		ConnectionOverview,
		ConnectionStatus,
		ConnectionTestResult,
		ConnectionType,
		PendingConfirmation
	} from '#lib/api/types.js';
	import { effectiveTimeZone, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import EditConnectionDialog from '#lib/connect/EditConnectionDialog.svelte';
	import SignInNotes from '#lib/connect/SignInNotes.svelte';
	import TestResultNote from '#lib/connect/TestResultNote.svelte';
	import { SignInFlow } from '#lib/connect/sign-in.svelte.js';
	import { editFields, settingsOf, type SettingLine } from '#lib/connect/update-connection.js';
	import { topics } from '#lib/domain/topics.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import WorkflowRows from '#lib/space/WorkflowRows.svelte';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import ItemHeader from './ItemHeader.svelte';
	import ItemMissing from './ItemMissing.svelte';
	import McpToolsDrawer from './McpToolsDrawer.svelte';
	import SectionHead from './SectionHead.svelte';

	// A connection's page (08): how it is doing and which workflows use it.
	let { id }: { id: string } = $props();
	const top = $derived(spaceTree().top);

	const overview = useLive<ConnectionOverview>(() => {
		const cid = id;
		return {
			topics: [topics.contentsDeep({ spaceId: top.id })],
			load: () => core.connectionOverview(cid),
			apply: (d, e) =>
				(e.type === 'connection.changed' && e.data.connection.id === cid) ||
				(e.type === 'connection.deleted' && e.data.connectionId === cid) ||
				(e.type === 'workflow.changed' && d.usedBy.some((w) => w.id === e.data.workflow.id)) ||
				(e.type === 'workflow.deleted' && d.usedBy.some((w) => w.id === e.data.workflowId))
					? REFETCH
					: d
		};
	});

	const missing = $derived(
		overview.error instanceof ApiRequestError && overview.error.status === 404
	);
	const d = $derived(overview.data);
	const c = $derived(d?.connection);

	// Removing is allowed while workflows use it: they are named, and their steps that use it
	// fail until another connection is chosen.
	let removing = $state(false);
	let removeBusy = $state(false);
	let removeError = $state<string | null>(null);
	async function removeConnection() {
		if (!c || removeBusy) return;
		removeBusy = true;
		removeError = null;
		try {
			await core.removeConnection(c.id);
			notify({ tone: 'plain', title: `${c.title} removed`, text: null });
			removing = false;
			void goto(spaceTree().get(c.spaceId) ? spaceHref(c.spaceId) : '/', { replaceState: true });
		} catch (e) {
			removeError = e instanceof ApiRequestError ? e.message : 'It could not be removed.';
		} finally {
			removeBusy = false;
		}
	}

	// Editing it in place: the same id, so every workflow bound to it keeps it (credentials brief).
	let editing = $state(false);
	let reconnecting = $state(false);
	const BROKEN: ConnectionStatus[] = ['INVALID_CREDENTIALS', 'REQUIRES_RECONNECTION'];
	function edit(reconnect: boolean) {
		reconnecting = reconnect;
		editing = true;
	}
	function saved(conn: ConnectionDetail, before: ConnectionStatus) {
		// A new key does not by itself clear a broken status: say how to confirm it works.
		const stillBroken = BROKEN.includes(conn.status) || BROKEN.includes(before);
		notify({
			tone: 'plain',
			title: `${conn.title} saved`,
			text: stillBroken
				? 'Run a workflow that uses it to confirm the new key works.'
				: 'Workflows that use it get the change from their next run.'
		});
		void overview.refresh();
	}

	// What it is set to (SYN-981): the base URL and the other settings that are not secrets, and
	// whether each secret is set. Read again whenever the connection changes (an edit, a reconnect).
	let settings = $state<SettingLine[] | null>(null);
	/** Its connection type: whether it is signed in to (OAuth), and can be tested. */
	let connType = $state<ConnectionType | null>(null);
	let connectionDetail = $state<ConnectionDetail | null>(null);
	let settingsSeq = 0;
	async function loadSettings(cid: string) {
		const seq = ++settingsSeq;
		try {
			const [res, types] = await Promise.all([core.connection(cid), core.connectionTypes()]);
			const detail = res.connection;
			const type = types.connectionTypes.find((t) => t.integrationId === detail.integrationId);
			if (seq !== settingsSeq) return;
			connectionDetail = detail;
			connType = type ?? null;
			settings =
				type && detail.editProjection
					? settingsOf(editFields(type), detail.editProjection, type.formDefinition.sections)
					: [];
		} catch {
			// Best effort: the page reads fine without them.
			if (seq === settingsSeq) {
				connectionDetail = null;
				settings = [];
			}
		}
	}
	$effect(() => {
		// Keyed on the overview's copy of the connection, so a save or reconnect reloads them.
		if (c) void loadSettings(c.id);
	});

	const isMcpConnection = $derived(
		connectionDetail?.integrationId === 'mcp' ||
			connType?.integrationId === 'mcp' ||
			c?.app?.trim().toLowerCase() === 'mcp' ||
			c?.app?.trim().toLowerCase().includes('mcp') ||
			false
	);

	const mcpToolScope = $derived.by((): string[] => {
		const raw = connectionDetail?.editProjection?.values?.tool_scope;
		if (Array.isArray(raw)) {
			return raw.filter((v): v is string => typeof v === 'string' && v.trim().length > 0);
		}
		if (typeof raw === 'string' && raw.trim()) {
			return raw
				.split(/[,\n]/)
				.map((s) => s.trim())
				.filter(Boolean);
		}
		return [];
	});

	$effect(() => {
		if (c) setPage({ scope: { spaceId: c.spaceId }, extra: [{ label: c.title }] });
	});

	// Signing in to its app again (SYN-982): a connection made by signing in gets its new tokens
	// the same way, into the same connection.
	const signsIn = $derived(!!connType?.oauthConfig);
	const signIn = new SignInFlow();
	async function signInAgain() {
		if (!c) return;
		const done = await signIn.start(c.id);
		if (!done) return;
		notify(
			done.pending
				? { tone: 'plain', title: `${c.title} is signed in`, text: 'Confirm it below to use it.' }
				: { tone: 'plain', title: `${c.title} is connected`, text: 'Workflows can use it now.' }
		);
		void overview.refresh();
	}

	// Testing it (SYN-981): one cheap request through it, as a run makes one; its status follows.
	const testable = $derived(!!connType?.testable);
	let testing = $state(false);
	let tested = $state<ConnectionTestResult | null>(null);
	let testError = $state<string | null>(null);
	$effect(() => {
		void id;
		tested = null;
		testError = null;
	});
	async function test() {
		if (!c || testing) return;
		testing = true;
		testError = null;
		try {
			tested = await core.testConnection(c.id);
			void overview.refresh();
		} catch (e) {
			tested = null;
			testError = e instanceof ApiRequestError ? e.message : 'The test could not run.';
		} finally {
			testing = false;
		}
	}

	// A sign-in that finished without the console waits for a member to confirm it here.
	let pending = $state<PendingConfirmation | null>(null);
	let deciding = $state(false);
	let decideError = $state<string | null>(null);
	$effect(() => {
		const cid = c?.id;
		const waiting = c?.status === 'PENDING_CONFIRMATION';
		pending = null;
		if (!cid || !waiting) return;
		let live = true;
		core.oauthPending(cid).then(
			(p) => {
				if (live) pending = p;
			},
			() => {}
		);
		return () => {
			live = false;
		};
	});
	async function decide(decision: 'confirm' | 'reject') {
		if (!c || !pending || deciding) return;
		deciding = true;
		decideError = null;
		try {
			await core.oauthDecide(c.id, pending.id, decision);
			notify({
				tone: 'plain',
				title: decision === 'confirm' ? `${c.title} is connected` : 'Sign-in turned down',
				text: decision === 'confirm' ? 'Workflows can use it now.' : null
			});
			pending = null;
			void overview.refresh();
		} catch (e) {
			decideError = e instanceof ApiRequestError ? e.message : 'That did not go through.';
		} finally {
			deciding = false;
		}
	}

	function formatGrantTimestamp(iso: string): string {
		const date = new Date(iso);
		if (Number.isNaN(date.getTime())) return iso;
		return date.toLocaleString('en-GB', {
			day: 'numeric',
			month: 'short',
			year: 'numeric',
			hour: '2-digit',
			minute: '2-digit',
			timeZone: effectiveTimeZone()
		});
	}

	const facts = $derived(
		c
			? [
					...(c.app === c.title ? [] : [c.app]),
					c.credentials,
					...(c.validUntil
						? [
								`valid until ${new Date(c.validUntil).toLocaleDateString('en-GB', {
									day: 'numeric',
									month: 'short',
									year: 'numeric',
									timeZone: effectiveTimeZone()
								})}`
							]
						: [])
				]
			: []
	);
</script>

{#if missing}
	<ItemMissing noun="connection" />
{:else}
	<div class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8" data-testid="connection-page">
		{#if overview.error && !d}
			<LoadError what="This connection" onretry={() => void overview.refresh()} />
		{/if}
		{#if d && c}
			<ItemHeader name={c.title} status={c.health} {facts}>
				{#snippet actions()}
					{#if signsIn && can('connection:update') && c.status !== 'PENDING_CONFIRMATION'}
						<!-- Signing in again puts new tokens into this connection, not into a new one. -->
						<Button
							variant={BROKEN.includes(c.status) || c.status === 'UNKNOWN'
								? 'primary'
								: 'secondary'}
							disabled={signIn.busy}
							onclick={() => void signInAgain()}
							testid="sign-in-again"
						>
							{signIn.busy ? 'Signing in…' : 'Sign in again'}
						</Button>
					{:else if BROKEN.includes(c.status) && can('connection:update')}
						<!-- Reconnect puts the new key into this connection, not into a new one. -->
						<Button variant="primary" onclick={() => edit(true)} testid="reconnect-connection">
							Reconnect
						</Button>
					{/if}
					{#if can('connection:update') && testable && c.status !== 'PENDING_CONFIRMATION'}
						<Button disabled={testing} onclick={() => void test()} testid="test-connection">
							{testing ? 'Testing…' : 'Test'}
						</Button>
					{/if}
					{#if can('connection:update')}
						<Button onclick={() => edit(false)} testid="edit-connection">Edit…</Button>
					{/if}
					{#if can('connection:delete')}
						<Button
							variant="text"
							onclick={() => {
								removeError = null;
								removing = true;
							}}
							testid="remove-connection"
						>
							Remove…
						</Button>
					{/if}
				{/snippet}
			</ItemHeader>

			{#if tested || testError}
				<div class="mt-4">
					<TestResultNote result={tested} error={testError} />
				</div>
			{/if}

			{#if signsIn && (signIn.busy || signIn.error || signIn.stopped)}
				<div class="mt-4 flex flex-wrap items-start gap-3">
					<SignInNotes flow={signIn} app={c.app} />
					{#if signIn.busy}
						<Button variant="text" onclick={() => signIn.cancel()}>Stop waiting</Button>
					{/if}
				</div>
			{/if}

			{#if c.status === 'PENDING_CONFIRMATION'}
				<section
					class="mt-8 rounded-container border border-hairline p-4"
					aria-label="Waiting for confirmation"
					data-testid="oauth-pending"
				>
					<SectionHead title="WAITING FOR CONFIRMATION" />
					{#if pending}
						<p class="mt-2 text-support text-secondary">
							Someone signed in to {c.app}{pending.account?.display
								? ` as ${pending.account.display}`
								: ''}. Workflows can use {c.title} once a member confirms it, until
							{new Date(pending.pendingUntil).toLocaleTimeString('en-GB', {
								hour: '2-digit',
								minute: '2-digit',
								timeZone: effectiveTimeZone()
							})}.
						</p>
						{#if decideError}
							<p class="mt-2 text-support text-failed-text" role="alert">{decideError}</p>
						{/if}
						{#if can('connection:update')}
							<div class="mt-3 flex gap-2">
								<Button
									variant="primary"
									disabled={deciding}
									onclick={() => void decide('confirm')}
									testid="oauth-confirm"
								>
									Confirm
								</Button>
								<Button
									variant="text"
									disabled={deciding}
									onclick={() => void decide('reject')}
									testid="oauth-reject"
								>
									Turn it down
								</Button>
							</div>
						{/if}
					{:else}
						<p class="mt-2 text-support text-muted">
							Nothing is waiting any more: the sign-in was confirmed, turned down, or ran out of
							time. Sign in again to use it.
						</p>
					{/if}
				</section>
			{/if}

			{#if connectionDetail?.grantState}
				{@const grant = connectionDetail.grantState}
				<section class="mt-8" aria-label="Authorization" data-testid="connection-grant-state">
					<SectionHead title="AUTHORIZATION" />
					<dl class="mt-2 grid grid-cols-kv-md gap-x-6 gap-y-1.5 text-support">
						<dt class="text-secondary">Access token</dt>
						<dd class="text-ink" data-testid="grant-access-token">
							{grant.hasAccessToken ? 'Present' : 'Not stored'}
						</dd>
						<dt class="text-secondary">Refresh token</dt>
						<dd class="text-ink" data-testid="grant-refresh-token">
							{grant.hasRefreshToken ? 'Present (auto-renews)' : 'None'}
						</dd>
						{#if grant.authorizedAt}
							<dt class="text-secondary">Authorized</dt>
							<dd class="text-ink" data-testid="grant-authorized-at">
								{formatGrantTimestamp(grant.authorizedAt)}
							</dd>
						{/if}
						{#if grant.tokenExpiresAt}
							<dt class="text-secondary">Token expires</dt>
							<dd class="text-ink" data-testid="grant-token-expires-at">
								{formatGrantTimestamp(grant.tokenExpiresAt)}
							</dd>
						{/if}
					</dl>
				</section>
			{/if}

			{#if connectionDetail?.rateLimitConfig || connectionDetail?.rateLimitStats}
				<section class="mt-8" aria-label="Rate limits" data-testid="connection-rate-limits">
					<SectionHead title="RATE LIMITS" />
					<dl class="mt-2 grid grid-cols-kv-md gap-x-6 gap-y-1.5 text-support">
						{#if connectionDetail.rateLimitConfig}
							{@const rl = connectionDetail.rateLimitConfig}
							<dt class="text-secondary">Requests / sec</dt>
							<dd class="mono text-ink" data-testid="rate-limit-rps">{rl.requestsPerSecond}</dd>
							<dt class="text-secondary">Burst size</dt>
							<dd class="mono text-ink" data-testid="rate-limit-burst">{rl.burstSize}</dd>
							<dt class="text-secondary">Retry on limit</dt>
							<dd class="text-ink" data-testid="rate-limit-retry">
								{rl.retryOnLimit
									? `Yes (up to ${rl.maxRetries} retries, ${rl.maxWaitMs} ms max wait)`
									: 'No'}
							</dd>
						{/if}
						{#if connectionDetail.rateLimitStats}
							{@const stats = connectionDetail.rateLimitStats}
							<dt class="text-secondary">Usage ({stats.interval})</dt>
							<dd class="text-ink" data-testid="rate-limit-stats">
								{stats.totalRequests} requests · {stats.rateLimitedCount} rate-limited ({stats.rateLimitedPercent.toFixed(
									1
								)}%) · {stats.retryCount} retries
							</dd>
						{/if}
					</dl>
				</section>
			{/if}

			{#if settings?.length}
				<section class="mt-8" aria-label="Settings" data-testid="connection-settings">
					<SectionHead title="SETTINGS" />
					<dl class="mt-2 grid grid-cols-kv-md gap-x-6 gap-y-1.5 text-support">
						{#each settings as line (line.name)}
							<dt class="text-secondary">{line.label}</dt>
							<dd
								class="min-w-0 break-words {line.secret ? 'text-muted' : 'mono text-ink'}"
								data-testid="connection-setting-{line.name}"
							>
								{line.value}
							</dd>
						{/each}
					</dl>
				</section>
			{/if}

			{#if isMcpConnection}
				<McpToolsDrawer
					connectionId={c.id}
					connectionTitle={c.title}
					toolScope={mcpToolScope}
					canTest={can('workflow:execute')}
					canEdit={can('connection:update')}
					oneditscope={() => edit(false)}
				/>
			{/if}

			<section class="mt-8" aria-label="Used by" data-testid="used-by">
				<SectionHead title="USED BY · {d.usedBy.length}" />
				{#if d.usedBy.length}
					<WorkflowRows workflows={d.usedBy} showWhere spaceName={top.name} class="mt-2" />
				{:else}
					<p class="mt-3 text-support text-muted">No workflow uses {c.title} yet.</p>
				{/if}
			</section>
		{/if}
	</div>
{/if}

{#if c && can('connection:update')}
	<EditConnectionDialog
		bind:open={editing}
		connectionId={c.id}
		reconnect={reconnecting}
		onsaved={saved}
	/>
{/if}

{#if removing && c && d}
	<Dialog open={true} title="Remove {c.title}?" onclose={() => (removing = false)}>
		{#if d.usedBy.length}
			<p class="mt-4 text-support text-secondary">
				{d.usedBy.length === 1 ? '1 workflow uses' : `${d.usedBy.length} workflows use`} it. Their steps
				that use {c.title} will fail until you choose another connection.
			</p>
			<ul class="mt-2 list-disc pl-5 text-support text-secondary" data-testid="remove-used-by">
				{#each d.usedBy as w (w.id)}<li>{w.name}</li>{/each}
			</ul>
			<p class="mt-2 text-support text-secondary">This cannot be undone.</p>
		{:else}
			<p class="mt-4 text-support text-secondary">No workflow uses it. This cannot be undone.</p>
		{/if}
		{#if removeError}<p class="mt-2 text-support text-failed-text" role="alert">
				{removeError}
			</p>{/if}
		<div class="mt-5 flex justify-end gap-2">
			<Button variant="text" onclick={() => (removing = false)}>Keep it</Button>
			<Button
				variant="danger"
				disabled={removeBusy}
				onclick={() => void removeConnection()}
				testid="confirm-remove-connection"
			>
				Remove the connection
			</Button>
		</div>
	</Dialog>
{/if}
