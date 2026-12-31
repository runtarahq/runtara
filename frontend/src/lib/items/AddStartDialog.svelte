<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { ConnectionSummary, InvocationTrigger, RunPermissions } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { isNarrowedPermissions } from '#lib/domain/run-permissions.js';
	import RunPermissionsEditor from '#lib/run/RunPermissionsEditor.svelte';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import ScheduleFields from './ScheduleFields.svelte';
	import { checkedBy, curlLine, validCron } from './starts.js';

	// Another way for a workflow to begin (08): a request, with its address at once, or a
	// schedule. Its other starts keep working.
	let {
		open = $bindable(false),
		workflowId,
		workflowName,
		zone,
		onadded
	}: {
		open: boolean;
		workflowId: string;
		workflowName: string;
		zone: string;
		onadded: (t: InvocationTrigger) => void;
	} = $props();

	type Step = 'pick' | 'schedule' | 'email' | 'app' | 'address';
	let step = $state<Step>('pick');
	let expression = $state('0 6 * * *');
	let timezone = $state('UTC');
	let emailSender = $state('');
	let emailSubject = $state('');
	let appName = $state('');
	let appEvent = $state('');
	let webhookConnectionId = $state('');
	let connections = $state<ConnectionSummary[]>([]);
	let permissions = $state<RunPermissions | null>(null);
	let added = $state<InvocationTrigger | null>(null);
	let busy = $state(false);
	let error = $state<string | null>(null);
	let copied = $state(false);
	let loadSeq = 0;

	async function loadConnections() {
		const seq = ++loadSeq;
		let spaceId: string | undefined;
		try {
			spaceId = spaceTree().top.id;
		} catch {
			spaceId = undefined;
		}
		try {
			const r = await core.connections(
				spaceId ? { spaceId, deep: true, size: 200 } : { size: 200 }
			);
			if (seq === loadSeq) connections = r.data.content;
		} catch {
			if (seq === loadSeq) connections = [];
		}
	}

	$effect(() => {
		if (!open) return;
		step = 'pick';
		expression = '0 6 * * *';
		timezone = zone;
		emailSender = '';
		emailSubject = '';
		appName = '';
		appEvent = '';
		webhookConnectionId = '';
		permissions = null;
		added = null;
		error = null;
		copied = false;
		void loadConnections();
	});

	async function create(trigger_type: 'HTTP' | 'CRON' | 'EMAIL' | 'APPLICATION') {
		if (busy) return;
		const expr = expression.trim().replace(/\s+/g, ' ');
		if (trigger_type === 'CRON' && !validCron(expr)) {
			error = 'Enter a 5- or 6-part cron schedule, e.g. 0 6 * * *.';
			return;
		}
		if (trigger_type === 'APPLICATION' && !appName.trim()) {
			error = 'Enter the app name (for example, Shopify or Stripe).';
			return;
		}
		let configuration: Record<string, unknown> | null = null;
		if (trigger_type === 'HTTP' && webhookConnectionId) {
			configuration = { connection_id: webhookConnectionId };
		} else if (trigger_type === 'CRON') {
			configuration = { expression: expr, timezone };
		} else if (trigger_type === 'EMAIL') {
			const cfg: Record<string, unknown> = {};
			if (emailSender.trim()) cfg.sender = emailSender.trim();
			if (emailSubject.trim()) cfg.subject = emailSubject.trim();
			configuration = Object.keys(cfg).length > 0 ? cfg : null;
		} else if (trigger_type === 'APPLICATION') {
			const cfg: Record<string, unknown> = { app: appName.trim() };
			if (appEvent.trim()) cfg.event = appEvent.trim();
			configuration = cfg;
		}
		if (permissions && isNarrowedPermissions(permissions)) {
			configuration = { ...(configuration ?? {}), permissions };
		}
		busy = true;
		error = null;
		try {
			const r = await core.addStart({
				workflow_id: workflowId,
				trigger_type,
				active: true,
				single_instance: false,
				app: trigger_type === 'APPLICATION' ? appName.trim() : undefined,
				configuration
			});
			onadded(r.data);
			if (trigger_type === 'HTTP' || trigger_type === 'EMAIL') {
				added = r.data;
				step = 'address';
			} else {
				open = false;
			}
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The start could not be added.';
		} finally {
			busy = false;
		}
	}

	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
			setTimeout(() => (copied = false), 2000);
		} catch {
			copied = false;
		}
	}

	function onkey(e: KeyboardEvent) {
		if (step !== 'pick' || busy || e.metaKey || e.ctrlKey || e.altKey) return;
		const tag = (e.target as HTMLElement | null)?.tagName;
		if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
		if (e.key === '1') void create('HTTP');
		if (e.key === '2') step = 'schedule';
		if (e.key === '3') step = 'email';
		if (e.key === '4') step = 'app';
	}

	const tile =
		'flex flex-col items-start gap-1 rounded-container border border-hairline px-3.5 py-3 text-left hover:border-border-strong disabled:opacity-60';
	const key =
		'inline-flex size-5 items-center justify-center rounded-control border border-hairline mono text-micro text-muted';
</script>

<svelte:window onkeydown={open ? onkey : undefined} />

<Dialog
	bind:open
	title={step === 'address'
		? 'Here is its address.'
		: step === 'schedule'
			? 'Add a schedule'
			: step === 'email'
				? 'Start from an email'
				: step === 'app'
					? 'Start from another app'
					: 'Add a start'}
	width={step === 'pick' ? 520 : 560}
>
	{#if step === 'pick'}
		<p class="mt-2 text-support text-secondary">
			Another way for {workflowName} to begin. Its other starts keep working.
		</p>
		<div class="mt-5 grid grid-cols-1 gap-2.5 sm:grid-cols-2">
			<button
				type="button"
				class={tile}
				disabled={busy}
				onclick={() => void create('HTTP')}
				data-testid="add-source-request"
			>
				<span class="flex items-center gap-2">
					<kbd class={key}>1</kbd><span class="text-support font-medium">A request</span>
				</span>
				<span class="text-meta text-muted">An address other systems call</span>
			</button>
			<button
				type="button"
				class={tile}
				disabled={busy}
				onclick={() => (step = 'schedule')}
				data-testid="add-source-schedule"
			>
				<span class="flex items-center gap-2">
					<kbd class={key}>2</kbd><span class="text-support font-medium">A schedule</span>
				</span>
				<span class="text-meta text-muted">Every day at 06:00, every hour…</span>
			</button>
			<button
				type="button"
				class={tile}
				disabled={busy}
				onclick={() => (step = 'email')}
				data-testid="add-source-email"
			>
				<span class="flex items-center gap-2">
					<kbd class={key}>3</kbd><span class="text-support font-medium">An email</span>
				</span>
				<span class="text-meta text-muted">Forward or send email to a workspace inbox</span>
			</button>
			<button
				type="button"
				class={tile}
				disabled={busy}
				onclick={() => (step = 'app')}
				data-testid="add-source-app"
			>
				<span class="flex items-center gap-2">
					<kbd class={key}>4</kbd><span class="text-support font-medium">Another app</span>
				</span>
				<span class="text-meta text-muted">Start when an event happens in Shopify, Stripe…</span>
			</button>
		</div>
		<details class="mt-4">
			<summary class="cursor-pointer text-meta font-medium text-secondary hover:text-ink">
				Options for this start
			</summary>
			<div class="mt-3 flex flex-col gap-4">
				<label class="block">
					<span class="text-support font-medium">Verify webhooks with connection</span>
					<select
						class="mt-1.5 h-8 w-full rounded-control border border-hairline bg-white px-2.5 text-support focus:border-border-focus"
						bind:value={webhookConnectionId}
						disabled={busy}
						data-testid="add-webhook-connection"
					>
						<option value="">None</option>
						{#each connections as c (c.id)}
							<option value={c.id}>{c.title} ({c.app})</option>
						{/each}
					</select>
					<span class="mt-1 block text-meta text-muted">
						Optional for request starts. Require a valid webhook signature from this connection.
					</span>
				</label>
				<RunPermissionsEditor bind:value={permissions} disabled={busy} />
			</div>
		</details>
		<p class="mt-4 text-meta text-muted">
			Every start hands its run what arrived. If this one sends something different from the others,
			check the workflow’s first step in the editor.
		</p>
		{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}
		<div class="mt-6 flex justify-end">
			<Button variant="text" onclick={() => (open = false)}>Cancel</Button>
		</div>
	{:else if step === 'schedule'}
		<form
			onsubmit={(e) => {
				e.preventDefault();
				void create('CRON');
			}}
		>
			<p class="mt-2 text-support text-secondary">Starts {workflowName} on a schedule.</p>
			<ScheduleFields bind:expression bind:timezone />
			<div class="mt-4">
				<RunPermissionsEditor bind:value={permissions} disabled={busy} />
			</div>
			{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}
			<div class="mt-6 flex justify-end gap-2">
				<Button
					variant="text"
					onclick={() => {
						error = null;
						step = 'pick';
					}}
				>
					Back
				</Button>
				<Button variant="primary" type="submit" disabled={busy} testid="add-schedule">
					Add schedule
				</Button>
			</div>
		</form>
	{:else if step === 'email'}
		<form
			onsubmit={(e) => {
				e.preventDefault();
				void create('EMAIL');
			}}
		>
			<p class="mt-2 text-support text-secondary">
				Gives {workflowName} a dedicated inbound email address. Optionally filter by sender or subject.
			</p>
			<div class="mt-4 flex flex-col gap-3">
				<label class="flex flex-col gap-1">
					<span class="text-support font-medium">From address filter (optional)</span>
					<input
						class="h-10 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
						placeholder="e.g. invoices@vendor.com"
						bind:value={emailSender}
						data-testid="add-email-sender"
					/>
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-support font-medium">Subject contains (optional)</span>
					<input
						class="h-10 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
						placeholder="e.g. Invoice"
						bind:value={emailSubject}
						data-testid="add-email-subject"
					/>
				</label>
			</div>
			<div class="mt-4">
				<RunPermissionsEditor bind:value={permissions} disabled={busy} />
			</div>
			{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}
			<div class="mt-6 flex justify-end gap-2">
				<Button
					variant="text"
					onclick={() => {
						error = null;
						step = 'pick';
					}}
				>
					Back
				</Button>
				<Button variant="primary" type="submit" disabled={busy} testid="add-email">
					Add email start
				</Button>
			</div>
		</form>
	{:else if step === 'app'}
		<form
			onsubmit={(e) => {
				e.preventDefault();
				void create('APPLICATION');
			}}
		>
			<p class="mt-2 text-support text-secondary">
				Starts {workflowName} when an external application sends an event.
			</p>
			<div class="mt-4 flex flex-col gap-3">
				<label class="flex flex-col gap-1">
					<span class="text-support font-medium">App name</span>
					<input
						class="h-10 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
						placeholder="e.g. Shopify, Stripe, Jira"
						bind:value={appName}
						data-testid="add-app-name"
					/>
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-support font-medium">Event name (optional)</span>
					<input
						class="h-10 rounded-control border border-hairline px-3 text-body focus:border-border-focus"
						placeholder="e.g. order.created"
						bind:value={appEvent}
						data-testid="add-app-event"
					/>
				</label>
			</div>
			<div class="mt-4">
				<RunPermissionsEditor bind:value={permissions} disabled={busy} />
			</div>
			{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}
			<div class="mt-6 flex justify-end gap-2">
				<Button
					variant="text"
					onclick={() => {
						error = null;
						step = 'pick';
					}}
				>
					Back
				</Button>
				<Button variant="primary" type="submit" disabled={busy || !appName.trim()} testid="add-app">
					Add app start
				</Button>
			</div>
		</form>
	{:else if added}
		<p class="mt-2 text-support text-secondary">
			{added.trigger_type === 'EMAIL'
				? `Send or forward an email here and ${workflowName} runs.`
				: `Send a request here and ${workflowName} runs.`}
		</p>
		<div class="mt-5 flex items-center gap-2">
			<code
				class="min-w-0 flex-1 truncate rounded-control bg-tint px-3 py-2 mono"
				title={added.address ?? ''}
				data-testid="added-address"
			>
				{added.address ?? '…'}
			</code>
			<Button onclick={() => void copy(added?.address ?? '')} testid="copy-added-address">
				{copied ? 'Copied' : 'Copy'}
			</Button>
		</div>
		{#if added.address && added.trigger_type !== 'EMAIL'}
			<pre
				class="mt-3 overflow-x-auto rounded-control bg-tint px-3 py-2 mono text-meta whitespace-pre-wrap text-secondary"
				data-testid="added-curl">{curlLine(added.address)}</pre>
			{#if checkedBy(added)}
				<p class="mt-3 text-meta text-muted" data-testid="added-webhook-checked">
					Requests are checked against the selected connection’s signing secret.
				</p>
			{/if}
		{/if}
		<div class="mt-6 flex justify-end">
			<Button variant="primary" onclick={() => (open = false)} testid="added-done">Done</Button>
		</div>
	{/if}
</Dialog>
