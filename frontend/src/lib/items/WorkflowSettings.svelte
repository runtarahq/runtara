<script lang="ts">
	import { onDestroy } from 'svelte';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		CompilationProgressResponse,
		InvocationTrigger,
		WorkflowSummary,
		WorkflowVersionInfo
	} from '#lib/api/types.js';
	import { effectiveTimeZone } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { can, canOn } from '#lib/app/session.svelte.js';
	import { formatBytes } from '#lib/domain/blob-ref.js';
	import { ago } from '#lib/domain/format.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import AddStartDialog from './AddStartDialog.svelte';
	import Status from '#lib/ui/Status.svelte';
	import SectionHead from './SectionHead.svelte';
	import StartDialog from './StartDialog.svelte';
	import StartRow from './StartRow.svelte';
	import UpgradeParkedRunsDialog from './UpgradeParkedRunsDialog.svelte';
	import WorkflowAgentCard from './WorkflowAgentCard.svelte';
	import { startTitle } from './starts.js';

	// What starts a workflow and which version runs (08): each start shows what it listens on
	// and can be edited, paused or removed, and another added; an earlier version can be made
	// live again. Changes go through the server's own rules.
	let { workflow, onchange }: { workflow: WorkflowSummary; onchange?: () => void } = $props();

	let starts = $state<InvocationTrigger[] | null>(null);
	let versions = $state<WorkflowVersionInfo[] | null>(null);
	let startsError = $state(false);
	let versionsError = $state(false);
	let startError = $state<string | null>(null);
	let removeError = $state<string | null>(null);
	let versionError = $state<string | null>(null);
	let rebuildingVersion = $state<number | null>(null);
	let buildProgress = $state<CompilationProgressResponse | null>(null);
	let buildPollTimer: ReturnType<typeof setTimeout> | null = null;
	let loadSeq = 0;

	function stopBuildPoll() {
		if (buildPollTimer !== null) {
			clearTimeout(buildPollTimer);
			buildPollTimer = null;
		}
	}

	onDestroy(stopBuildPoll);

	async function load(id: string) {
		const seq = ++loadSeq;
		stopBuildPoll();
		rebuildingVersion = null;
		buildProgress = null;
		startsError = false;
		versionsError = false;
		const [s, v] = await Promise.allSettled([core.workflowStarts(id), core.workflowVersions(id)]);
		if (seq !== loadSeq) return;
		if (s.status === 'fulfilled') {
			starts = s.value.data;
		} else {
			starts = null;
			startsError = true;
		}
		if (v.status === 'fulfilled') {
			versions = [...v.value.data].sort((a, b) => b.versionNumber - a.versionNumber);
		} else {
			versions = null;
			versionsError = true;
		}
	}
	$effect(() => {
		void load(workflow.id);
	});

	const tz = $derived(effectiveTimeZone() ?? 'UTC');
	const owner = $derived(workflow.owner?.kind === 'person' ? workflow.owner.id : null);
	const canChangeTrigger = (t: InvocationTrigger) => canOn('trigger:update', t.created_by ?? null);
	const canRemoveTrigger = (t: InvocationTrigger) => canOn('trigger:delete', t.created_by ?? null);
	const canAdd = $derived(can('trigger:create'));
	const canUpdateWorkflow = $derived(canOn('workflow:update', owner));
	const liveVersionInfo = $derived(versions?.find((v) => v.isActive) ?? null);
	const liveVersion = $derived(liveVersionInfo?.versionNumber);
	const liveBuildFailed = $derived(liveVersionInfo?.compilationStatus === 'failed');

	function replace(old: string, t: InvocationTrigger) {
		starts = (starts ?? []).map((x) => (x.id === old ? t : x));
		onchange?.();
	}

	let editing = $state<InvocationTrigger | null>(null);
	let editOpen = $state(false);
	function saved(t: InvocationTrigger, note?: string) {
		if (editing) replace(editing.id, t);
		editing = t;
		notify({ tone: 'plain', title: 'Start saved', text: note ?? null });
	}
	let adding = $state(false);

	// Pausing is one click; the notice offers it back.
	let toggling = $state<string | null>(null);
	async function setActive(t: InvocationTrigger, active: boolean, undo = true) {
		if (toggling) return;
		toggling = t.id;
		startError = null;
		try {
			const r = await core.updateStart(t.id, { active });
			replace(t.id, r.data);
			if (undo) {
				const title = startTitle(r.data, tz);
				notify({
					tone: 'plain',
					key: `start-active-${t.id}-${active}`,
					title: active ? 'Start resumed' : 'Start paused',
					text: active
						? `${title} starts ${workflow.name} again.`
						: `${title} no longer starts ${workflow.name} until you resume it. Runs already going carry on.`,
					action: { label: 'Undo', run: () => void setActive(r.data, !active, false) }
				});
			}
		} catch (e) {
			startError = e instanceof ApiRequestError ? e.message : 'The start could not be changed.';
		} finally {
			toggling = null;
		}
	}

	let removing = $state<InvocationTrigger | null>(null);
	let upgradeParkedOpen = $state(false);
	let busy = $state(false);
	async function removeStart() {
		const t = removing;
		if (!t || busy) return;
		busy = true;
		removeError = null;
		try {
			await core.removeStart(t.id);
			starts = (starts ?? []).filter((x) => x.id !== t.id);
			notify({
				tone: 'plain',
				title: 'Start removed',
				text: `${startTitle(t, tz)} no longer starts ${workflow.name}.`
			});
			removing = null;
			onchange?.();
		} catch (e) {
			removeError = e instanceof ApiRequestError ? e.message : 'The start could not be removed.';
		} finally {
			busy = false;
		}
	}

	async function makeLive(v: WorkflowVersionInfo) {
		if (busy) return;
		busy = true;
		versionError = null;
		try {
			await core.setCurrentVersion(workflow.id, v.versionNumber);
			versions = (versions ?? []).map((x) => ({
				...x,
				isActive: x.versionNumber === v.versionNumber
			}));
			notify({
				tone: 'plain',
				title: `Version ${v.versionNumber} is live`,
				text: 'New runs use it; runs already going keep theirs.'
			});
			onchange?.();
		} catch (e) {
			versionError =
				e instanceof ApiRequestError ? e.message : 'That version could not be made live.';
		} finally {
			busy = false;
		}
	}

	function versionState(v: WorkflowVersionInfo): string {
		if (v.compilationStatus === 'failed') return 'Did not build';
		if (!v.compiled) return 'Not built yet';
		return '';
	}

	function versionMetrics(v: WorkflowVersionInfo): string[] {
		const parts: string[] = [];
		if (v.wasmSize !== null && v.wasmSize !== undefined) {
			parts.push(`WASM ${formatBytes(v.wasmSize)}`);
		}
		if (v.packageSize !== null && v.packageSize !== undefined) {
			parts.push(`Package ${formatBytes(v.packageSize)}`);
		}
		if (v.memoryFloorBytes !== null && v.memoryFloorBytes !== undefined) {
			parts.push(`Memory floor ${formatBytes(v.memoryFloorBytes)}`);
		}
		return parts;
	}

	function formatProgressText(p: CompilationProgressResponse | null): string {
		if (!p) return 'Rebuilding…';
		const stage = p.stage || p.status;
		const step =
			p.stageIndex != null && p.totalStages != null && p.totalStages > 0
				? ` (${p.stageIndex}/${p.totalStages})`
				: '';
		const msg = p.message ? ` · ${p.message}` : '';
		return `${stage}${step}${msg}`;
	}

	async function rebuildVersion(v: WorkflowVersionInfo) {
		if (busy || rebuildingVersion !== null) return;
		const targetWorkflowId = workflow.id;
		const targetVersion = v.versionNumber;
		const seq = loadSeq;
		rebuildingVersion = targetVersion;
		buildProgress = null;
		versionError = null;
		let stopped = false;

		const poll = async () => {
			if (stopped || seq !== loadSeq || workflow.id !== targetWorkflowId) return;
			try {
				const progress = await core.compilationProgress(targetWorkflowId, targetVersion);
				if (!stopped && seq === loadSeq && workflow.id === targetWorkflowId) {
					buildProgress = progress;
				}
			} catch {
				// Best-effort polling while compileWorkflow runs.
			}
			if (!stopped && seq === loadSeq && workflow.id === targetWorkflowId) {
				buildPollTimer = setTimeout(() => void poll(), 1000);
			}
		};
		stopBuildPoll();
		buildPollTimer = setTimeout(() => void poll(), 1000);

		try {
			const res = await core.compileWorkflow(targetWorkflowId, targetVersion, {
				forceRecompile: true
			});
			if (seq !== loadSeq || workflow.id !== targetWorkflowId) return;
			if (res.success === false) {
				versionError = res.error ?? res.message ?? `Version ${targetVersion} could not be rebuilt.`;
			} else {
				notify({
					tone: 'plain',
					title: `Rebuilt v${targetVersion}`,
					text: 'This version was rebuilt from scratch.'
				});
				onchange?.();
			}
			const refreshed = await core.workflowVersions(targetWorkflowId).catch(() => null);
			if (refreshed && seq === loadSeq && workflow.id === targetWorkflowId) {
				versions = [...refreshed.data].sort((a, b) => b.versionNumber - a.versionNumber);
			}
		} catch (e) {
			if (seq === loadSeq && workflow.id === targetWorkflowId) {
				versionError =
					e instanceof ApiRequestError
						? e.message
						: `Version ${targetVersion} could not be rebuilt.`;
			}
		} finally {
			stopped = true;
			stopBuildPoll();
			if (seq === loadSeq && workflow.id === targetWorkflowId) {
				rebuildingVersion = null;
				buildProgress = null;
			}
		}
	}
</script>

<section aria-label="Starts" data-testid="workflow-starts" id="starts" class="scroll-mt-20">
	<div class="flex min-h-7 items-center justify-between">
		<h2 class="text-micro font-semibold tracking-eyebrow text-muted">
			STARTS · {starts?.length ?? '…'}
		</h2>
		{#if canAdd}
			<Button
				variant="text"
				class="-my-0.5 -mr-1.5"
				onclick={() => (adding = true)}
				testid="add-start"
			>
				+ Add a start
			</Button>
		{/if}
	</div>
	{#if startsError}
		<LoadError what="Starts" onretry={() => void load(workflow.id)} />
	{:else if starts && starts.length}
		<ul class="mt-2 rounded-container border border-hairline">
			{#each starts as t (t.id)}
				<StartRow
					trigger={t}
					zone={tz}
					canChange={canChangeTrigger(t)}
					canRemove={canRemoveTrigger(t)}
					busy={toggling === t.id}
					onedit={() => {
						editing = t;
						editOpen = true;
					}}
					ontoggle={() => void setActive(t, !t.active)}
					onremove={() => {
						removeError = null;
						removing = t;
					}}
				/>
			{/each}
		</ul>
	{:else if starts}
		<p class="mt-3 text-support text-muted">
			Nothing starts it on its own. It runs when someone runs it.
		</p>
	{/if}
	{#if startError}<p class="mt-2 text-support text-failed-text" role="alert">{startError}</p>{/if}
</section>

<section aria-label="Versions" data-testid="workflow-versions">
	<div class="flex min-h-7 items-center justify-between gap-2">
		<SectionHead title="VERSIONS · {versions?.length ?? '…'}" />
		{#if versions && versions.length > 1 && can('workflow:execute')}
			<Button
				variant="text"
				class="-my-0.5 -mr-1.5"
				onclick={() => (upgradeParkedOpen = true)}
				testid="upgrade-parked-runs-btn"
			>
				Upgrade paused runs…
			</Button>
		{/if}
	</div>
	{#if versionsError}
		<LoadError what="Versions" onretry={() => void load(workflow.id)} />
	{:else if versions && versions.length}
		<div
			role="region"
			aria-label="Workflow versions"
			class="mt-2 max-h-80 overflow-y-auto rounded-container border border-hairline"
		>
			<ul>
				{#each versions as v (v.versionNumber)}
					{@const metrics = versionMetrics(v)}
					<li
						class="flex items-start gap-3 border-t border-row px-4 py-2 text-support first:border-t-0"
						data-testid="version-row"
					>
						<span class="w-10 shrink-0 font-medium tabular-nums">v{v.versionNumber}</span>
						<div class="min-w-0 flex-1">
							<div class="truncate text-muted">
								Saved {ago(v.createdAt)}{versionState(v) ? ` · ${versionState(v)}` : ''}
							</div>
							{#if metrics.length > 0}
								<div class="mt-0.5 text-meta text-muted" data-testid="version-metrics">
									{metrics.join(' · ')}
								</div>
							{/if}
							{#if v.compilationStatus === 'failed' && v.errorMessage}
								<p class="mt-0.5 text-meta text-failed-text" data-testid="version-error-message">
									{v.errorMessage}
								</p>
							{/if}
							{#if rebuildingVersion === v.versionNumber}
								<p
									class="mt-0.5 text-meta text-secondary"
									role="status"
									data-testid="version-compile-progress"
								>
									{formatProgressText(buildProgress)}
								</p>
							{/if}
						</div>
						<div class="flex shrink-0 items-center gap-2">
							{#if v.isActive}
								<span data-testid="live-version"><Status tone="ok" text="Live" /></span>
							{:else if canOn('workflow:update', owner) && v.compiled && v.compilationStatus !== 'failed'}
								<Button
									variant="text"
									class="-my-1.5"
									disabled={busy || rebuildingVersion !== null}
									onclick={() => void makeLive(v)}
									testid="make-live"
								>
									Make live
								</Button>
							{/if}
							{#if canOn('workflow:update', owner)}
								<Button
									variant="text"
									class="-my-1.5 -mr-1.5"
									disabled={busy || rebuildingVersion !== null}
									onclick={() => void rebuildVersion(v)}
									testid="rebuild-version"
								>
									{rebuildingVersion === v.versionNumber ? 'Rebuilding…' : 'Rebuild'}
								</Button>
							{/if}
						</div>
					</li>
				{/each}
			</ul>
		</div>
	{/if}
	{#if versionError}<p class="mt-2 text-support text-failed-text" role="alert">
			{versionError}
		</p>{/if}
</section>

<WorkflowAgentCard
	{workflow}
	{liveVersion}
	{liveBuildFailed}
	canUpdate={canUpdateWorkflow}
	{onchange}
/>

{#if removing}
	<Dialog open={true} title="Remove this start?" onclose={() => (removing = null)}>
		<p class="mt-4 text-support text-secondary">
			{startTitle(removing, tz)} will no longer start {workflow.name}.{removing.trigger_type ===
			'HTTP'
				? ' Its address stops working.'
				: ''} Runs already going carry on, and the workflow can still be run by hand.
		</p>
		{#if removeError}<p class="mt-2 text-support text-failed-text" role="alert">
				{removeError}
			</p>{/if}
		<div class="mt-5 flex justify-end gap-2">
			<Button variant="text" onclick={() => (removing = null)}>Keep it</Button>
			<Button
				variant="danger"
				disabled={busy}
				onclick={() => void removeStart()}
				testid="confirm-remove-start"
			>
				Remove the start
			</Button>
		</div>
	</Dialog>
{/if}

{#if editing}
	<StartDialog
		bind:open={editOpen}
		trigger={editing}
		workflowName={workflow.name}
		zone={tz}
		onsaved={saved}
	/>
{/if}

<AddStartDialog
	bind:open={adding}
	workflowId={workflow.id}
	workflowName={workflow.name}
	zone={tz}
	onadded={(t) => {
		starts = [...(starts ?? []), t];
		onchange?.();
	}}
/>

<UpgradeParkedRunsDialog
	bind:open={upgradeParkedOpen}
	workflowId={workflow.id}
	workflowName={workflow.name}
	liveVersion={liveVersion ?? versions?.[0]?.versionNumber ?? 1}
	onupgraded={() => {
		void load(workflow.id);
		onchange?.();
	}}
/>
