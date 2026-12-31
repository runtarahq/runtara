<script lang="ts">
	// The panel in A run (spec 15, "A run on the canvas"): read-only. What the step got and what
	// it returned in this run, its status and time, and Open run to the run's own page (10).
	import { core } from '#lib/api/client.js';
	import type { RunDetail, RunStep } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { aiStepView, cacheHitPercentage, formatAiTokens } from '#lib/domain/ai-step.js';
	import { streamTurns, type AiStreamState } from '#lib/domain/ai-stream.js';
	import { num } from '#lib/domain/format.js';
	import {
		describeRunPermissions,
		isNarrowedPermissions,
		permissionRefusal,
		referencedConnectionIds
	} from '#lib/domain/run-permissions.js';
	import Button from '#lib/ui/Button.svelte';
	import Status from '#lib/ui/Status.svelte';
	import {
		errorLine,
		logStepView,
		NOTHING_RECORDED,
		runName,
		runStatusWords,
		runTook,
		stepInputs,
		stepOutputs,
		stepStatusWords,
		valueRows
	} from '../run-words';
	import type { FlowGraphView, FlowNode } from '../types';
	import { durationWords, stepName } from '../words';

	let {
		flowGraph,
		node,
		runId,
		run = null,
		runStep,
		reached = true,
		streamByTurn = null,
		onReplay
	}: {
		flowGraph: FlowGraphView;
		node: FlowNode | null;
		runId: string;
		run?: RunDetail | null;
		runStep?: RunStep;
		/** False when the run did not reach this step. */
		reached?: boolean;
		streamByTurn?: AiStreamState | null;
		onReplay?: () => void;
	} = $props();

	const openRunHref = $derived(`/runs/${encodeURIComponent(runId)}`);
	const isStart = $derived(node?.kind === 'Start');
	const isFinish = $derived(node?.kind === 'Finish');
	const failedErrorNode = $derived(
		!runStep && node?.kind === 'Error' && run?.status === 'failed' && reached
	);

	const heading = $derived.by(() => {
		if (!node || isStart) return flowGraph.workflowName || 'This run';
		return stepName(node);
	});

	const runLabel = $derived(run ? runStatusWords(run.status) : null);

	/** The dot and the words under the heading. */
	const status = $derived.by(() => {
		if (runStep) {
			const label = stepStatusWords(runStep.status);
			const took =
				runStep.durationMs !== null && runStep.durationMs !== undefined
					? ` · ${durationWords(runStep.durationMs)}`
					: '';
			return { tone: label.tone, text: `${label.text}${took} · in this run` };
		}
		if (!node || isStart || isFinish) {
			if (!run || !runLabel) return null;
			if (isFinish && !reached) return { tone: 'muted' as const, text: 'Not reached in this run' };
			const took = runTook(run);
			return {
				tone: runLabel.tone,
				text: `${runLabel.text}${took ? ` · ${took}` : ''} · ${runName(run)}`
			};
		}
		if (failedErrorNode) {
			return { tone: 'failed' as const, text: 'Failed · in this run' };
		}
		if (!reached) return { tone: 'muted' as const, text: 'Not reached in this run' };
		return null;
	});

	const refusal = $derived(
		runStep?.status === 'failed'
			? permissionRefusal(runStep.error, run?.error ?? run?.statusText)
			: null
	);
	const error = $derived(
		runStep?.status === 'failed' && !refusal
			? errorLine(runStep.error, 400)
			: failedErrorNode
				? errorLine(run?.error ?? run?.statusText, 400)
				: ''
	);
	const ai = $derived(runStep ? aiStepView(runStep) : null);
	const aiCachePct = $derived(ai ? cacheHitPercentage(ai.usage) : null);
	const logOut = $derived(runStep ? logStepView(runStep) : null);

	let connectionNames = $state<Record<string, string>>({});
	let fetchedConnections = false;
	$effect(() => {
		const perms = run?.permissions;
		if (!perms || !isNarrowedPermissions(perms)) return;
		const ids = referencedConnectionIds(perms);
		if (ids.length === 0 || fetchedConnections) return;
		const missing = ids.some((id) => !connectionNames[id] && runStep?.connection?.id !== id);
		if (!missing) return;
		fetchedConnections = true;
		void core
			.connections({ size: 200 })
			.then((res) => {
				const next: Record<string, string> = { ...connectionNames };
				for (const conn of res.data.content) {
					next[conn.id] = conn.title;
				}
				connectionNames = next;
			})
			.catch(() => {});
	});

	const narrowedPermissionRows = $derived.by(() => {
		if (!run?.permissions || !isNarrowedPermissions(run.permissions)) return [];
		let resolveSpace: ((id: string) => string | undefined) | undefined;
		try {
			const tree = spaceTree();
			resolveSpace = (id) => tree.get(id)?.name;
		} catch {
			resolveSpace = undefined;
		}
		const resolveConnection = (id: string) =>
			runStep?.connection?.id === id ? runStep.connection.title : connectionNames[id];
		return describeRunPermissions(run.permissions, {
			spaceName: resolveSpace,
			connectionName: resolveConnection
		}).filter((row) => row.narrowed);
	});

	const activeStreamTurns = $derived(streamByTurn ? streamTurns(streamByTurn) : []);

	function startInputs(r: RunDetail | null): unknown {
		const inputs = r?.inputs;
		if (inputs && typeof inputs === 'object' && !Array.isArray(inputs) && 'data' in inputs) {
			return inputs.data;
		}
		return inputs;
	}

	const got = $derived.by(() => {
		if (runStep) return valueRows(stepInputs(runStep));
		if (!node || isStart) return valueRows(startInputs(run));
		return [];
	});
	const returned = $derived.by(() => {
		if (runStep) return valueRows(stepOutputs(runStep));
		if (!node || isFinish) return reached ? valueRows(run?.outputs) : [];
		return [];
	});
	const showGot = $derived(Boolean(runStep) || !node || isStart);
	const showReturned = $derived(Boolean(runStep) || !node || (isFinish && reached));

	let copied = $state(false);
	async function copyRunId() {
		try {
			await navigator.clipboard.writeText(runId);
			copied = true;
			setTimeout(() => (copied = false), 1500);
		} catch {
			copied = false;
		}
	}
</script>

{#snippet rows(list: { key: string; value: string }[], testid: string)}
	{#if list.length === 0}
		<p class="mt-1 text-support text-secondary" data-testid={testid}>{NOTHING_RECORDED}.</p>
	{:else}
		<dl class="mt-1 space-y-1" data-testid={testid}>
			{#each list as r, i (`${r.key}:${i}`)}
				<div class="flex gap-3 text-support">
					{#if r.key}<dt class="w-28 shrink-0 truncate text-secondary" title={r.key}>
							{r.key}
						</dt>{/if}
					<dd class="min-w-0 flex-1 mono text-meta break-words text-ink">{r.value}</dd>
				</div>
			{/each}
		</dl>
	{/if}
{/snippet}

<div class="flex min-h-0 flex-1 flex-col" data-testid="inspector-run-panel">
	<header class="border-b border-hairline px-4 py-3" data-testid="inspector-heading">
		<h2 class="truncate text-lead font-semibold text-ink" title={heading}>{heading}</h2>
		{#if status}
			<p class="mt-0.5 text-support" data-testid="inspector-run-line">
				<Status tone={status.tone} text={status.text} />
			</p>
		{/if}
		{#if refusal}
			<div
				class="mt-2 rounded-control border border-waiting-border bg-waiting-surface px-2.5 py-2 text-support"
				role="status"
				data-testid="inspector-permission-refusal"
				data-refusal-kind={refusal.kind}
			>
				<p class="text-2xs font-semibold tracking-eyebrow text-waiting-strong">
					BLOCKED BY RUN PERMISSIONS
				</p>
				<p class="mt-0.5 font-medium text-ink">{refusal.headline}</p>
				{#if refusal.detail && refusal.detail !== refusal.code}
					<p class="mt-0.5 text-meta break-words text-secondary">{refusal.detail}</p>
				{/if}
			</div>
		{:else if error}
			<p class="mt-1 text-support text-failed-text" role="status" data-testid="inspector-run-error">
				{error}
			</p>
		{/if}
	</header>

	<div class="min-h-0 flex-1 overflow-y-auto">
		{#if node && !isStart && !isFinish && !runStep && !failedErrorNode}
			<section class="border-b border-hairline px-4 py-3">
				<p class="text-support text-secondary" data-testid="inspector-run-not-reached">
					{reached
						? 'This run recorded nothing for this step.'
						: 'This run did not reach this step.'}
				</p>
			</section>
		{/if}

		{#if ai && (ai.model || ai.usage || ai.stopReasonInfo || ai.validationErrors.length > 0)}
			<section
				class="border-b border-hairline px-4 py-3"
				aria-label="AI call"
				data-testid="inspector-run-ai"
			>
				<h3 class="text-meta font-medium text-muted">Model &amp; tokens</h3>
				<dl class="mt-1 space-y-1">
					{#if ai.model}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">Model</dt>
							<dd class="min-w-0 flex-1 mono text-meta break-words text-ink">{ai.model}</dd>
						</div>
					{/if}
					{#if ai.usage}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">Tokens</dt>
							<dd class="min-w-0 flex-1 mono text-meta break-words text-ink">
								{formatAiTokens(ai.usage)}
							</dd>
						</div>
						{#if ai.usage.cacheReadTokens !== null && ai.usage.cacheReadTokens > 0}
							<div class="flex gap-3 text-support">
								<dt class="w-28 shrink-0 text-secondary">Cached</dt>
								<dd class="min-w-0 flex-1 mono text-meta break-words text-ink">
									{num(ai.usage.cacheReadTokens)} read{#if aiCachePct !== null}
										({aiCachePct}%){/if}
								</dd>
							</div>
						{/if}
					{/if}
					{#if ai.stopReasonInfo}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">Stop reason</dt>
							<dd class="min-w-0 flex-1 text-meta text-ink" data-testid="inspector-run-ai-stop">
								<Status tone={ai.stopReasonInfo.tone} text={ai.stopReasonInfo.label} />
							</dd>
						</div>
					{/if}
					{#if ai.validationErrors.length > 0}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-failed-text">Validation</dt>
							<dd
								class="min-w-0 flex-1 text-meta text-failed-text"
								data-testid="inspector-run-ai-validation"
							>
								{ai.validationErrors.length}
								{ai.validationErrors.length === 1 ? 'validation error' : 'validation errors'}
							</dd>
						</div>
					{/if}
				</dl>
				{#if activeStreamTurns.length > 0}
					{@const latest = activeStreamTurns[activeStreamTurns.length - 1]}
					<div class="mt-2 rounded-control bg-tint p-2.5 text-meta" aria-live="polite">
						<div class="text-2xs font-semibold tracking-eyebrow text-muted">STREAMING</div>
						<p class="mt-1 break-words whitespace-pre-wrap text-ink">{latest.text}</p>
					</div>
				{/if}
			</section>
		{/if}

		{#if (!node || isStart) && narrowedPermissionRows.length > 0}
			<section
				class="border-b border-hairline px-4 py-3"
				aria-label="Run permissions"
				data-testid="inspector-run-permissions"
			>
				<h3 class="text-meta font-medium text-waiting-strong">Narrowed permissions</h3>
				<dl class="mt-1 space-y-1">
					{#each narrowedPermissionRows as row (row.key)}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">{row.label}</dt>
							<dd class="min-w-0 flex-1 text-meta break-words text-ink">{row.summary}</dd>
						</div>
					{/each}
				</dl>
			</section>
		{/if}

		{#if runStep?.decision}
			<section
				class="border-b border-hairline px-4 py-3"
				aria-label="Decision"
				data-testid="inspector-run-decision"
			>
				<h3 class="text-meta font-medium text-muted">Decision</h3>
				<dl class="mt-1 space-y-1">
					{#if runStep.decision.answeredByName || runStep.decision.answeredBy}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">Answered by</dt>
							<dd class="min-w-0 flex-1 text-meta break-words text-ink">
								{runStep.decision.answeredByName || runStep.decision.answeredBy}
							</dd>
						</div>
					{/if}
					{#if runStep.decision.note}
						<div class="flex gap-3 text-support">
							<dt class="w-28 shrink-0 text-secondary">Note</dt>
							<dd
								class="min-w-0 flex-1 text-meta break-words whitespace-pre-wrap text-ink"
								data-testid="inspector-run-decision-note"
							>
								{runStep.decision.note}
							</dd>
						</div>
					{/if}
				</dl>
			</section>
		{/if}

		{#if logOut}
			<section
				class="border-b border-hairline px-4 py-3"
				aria-label="Log message"
				data-testid="inspector-run-log"
			>
				<h3 class="text-meta font-medium text-muted">Log message</h3>
				<p class="mt-1 text-support break-words whitespace-pre-wrap text-ink">
					<span
						class="mr-1.5 rounded bg-tint px-1.5 py-0.5 text-micro font-semibold text-secondary uppercase"
					>
						{logOut.level}
					</span>
					{logOut.message}
				</p>
				{#if logOut.context !== undefined}
					{@render rows(valueRows(logOut.context), 'inspector-run-log-context')}
				{/if}
			</section>
		{/if}

		{#if showGot && !logOut}
			<section class="border-b border-hairline px-4 py-3" aria-label="What it got">
				<h3 class="text-meta font-medium text-muted">What it got</h3>
				{@render rows(got, 'inspector-run-got')}
			</section>
		{/if}

		{#if showReturned && !logOut}
			<section class="border-b border-hairline px-4 py-3" aria-label="What it returned">
				<h3 class="text-meta font-medium text-muted">What it returned</h3>
				{@render rows(returned, 'inspector-run-returned')}
			</section>
		{/if}

		<section class="flex flex-col items-start gap-2 px-4 py-3">
			<Button href={openRunHref} testid="inspector-open-run">Open run ↗</Button>
			{#if runStep && onReplay}
				<button
					type="button"
					data-testid="inspector-replay-step"
					class="text-support text-link hover:text-link-hover"
					onclick={onReplay}
				>
					Try again with this run's values
				</button>
			{/if}
			{#if !node}
				<p class="flex items-center gap-2 text-meta text-muted" data-testid="inspector-run-id">
					<span>Run ID</span>
					<span class="mono text-secondary">{runId}</span>
					<button
						type="button"
						class="text-link hover:text-link-hover"
						onclick={() => void copyRunId()}
					>
						{copied ? 'Copied' : 'Copy'}
					</button>
				</p>
			{/if}
			<p class="text-meta text-muted">
				{node
					? 'Switch to Steps to edit this step.'
					: 'Select a step to see what it got and returned.'}
			</p>
		</section>
	</div>
</div>
