<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { RunStep, RunSummary } from '#lib/api/types.js';
	import BlobPreviewList from '#lib/blobs/BlobPreviewList.svelte';
	import {
		cacheHitPercentage,
		formatAiTokens,
		formatAiTokensSplit,
		type AiStepSummary
	} from '#lib/domain/ai-step.js';
	import { streamTurns, type AiStreamState } from '#lib/domain/ai-stream.js';
	import { duration, num } from '#lib/domain/format.js';
	import {
		correlateToolCalls,
		parseScopeIterationIndex,
		toolDispatchLabel
	} from '#lib/domain/run-tree.js';
	import { runStatusLabel } from '#lib/domain/status.js';
	import { stepInputs, stepOutputs, stepStatusWords } from '#lib/studio/run-words.js';
	import Status from '#lib/ui/Status.svelte';

	let {
		step,
		ai,
		allSteps = [],
		children = [],
		stream = {},
		shownStatus,
		finalResponse = null,
		finalTurnNumber = null,
		errorBlock
	}: {
		step: RunStep;
		ai: AiStepSummary;
		allSteps?: RunStep[];
		children?: RunSummary[];
		stream?: AiStreamState;
		shownStatus: RunStep['status'] | 'stopped';
		finalResponse?: unknown;
		finalTurnNumber?: number | null;
		errorBlock?: Snippet<[RunStep]>;
	} = $props();

	const json = (v: unknown) => JSON.stringify(v, null, 2);

	function formatArgValue(v: unknown): string {
		if (v === null || v === undefined) return '—';
		if (typeof v === 'string') return v;
		if (typeof v === 'number' || typeof v === 'boolean') return String(v);
		return JSON.stringify(v);
	}

	function argEntries(args: unknown): Array<[string, unknown]> {
		if (!args || typeof args !== 'object' || Array.isArray(args)) return [];
		const rec = args as Record<string, unknown>;
		// Unwrap MCP invoke `{ tool_name, args }` to show inner args cleanly when present.
		if (
			typeof rec.tool_name === 'string' &&
			rec.args &&
			typeof rec.args === 'object' &&
			!Array.isArray(rec.args)
		) {
			return Object.entries(rec.args as Record<string, unknown>);
		}
		return Object.entries(rec);
	}

	const hasCacheCounts = $derived(
		Boolean(
			ai.usage &&
			((ai.usage.cacheReadTokens !== null && ai.usage.cacheReadTokens > 0) ||
				(ai.usage.cacheWriteTokens !== null && ai.usage.cacheWriteTokens > 0))
		)
	);
	const cachePct = $derived(cacheHitPercentage(ai.usage));

	const correlations = $derived(
		ai.toolCalls.length > 0 ? correlateToolCalls(step, ai.toolCalls, allSteps, children) : []
	);

	// Stream output matching this turn (or turn 0 for single-turn steps).
	const stepTurnIndex = $derived(
		step.iterationIndex ?? parseScopeIterationIndex(step.scopeId) ?? 0
	);
	const allStreamTurns = $derived(streamTurns(stream));
	let selectedStreamTurn = $state<number | null>(null);
	const activeStream = $derived.by(() => {
		if (allStreamTurns.length === 0) return null;
		if (selectedStreamTurn !== null) {
			return allStreamTurns.find((t) => t.turn === selectedStreamTurn) ?? allStreamTurns[0];
		}
		return (
			allStreamTurns.find((t) => t.turn === stepTurnIndex) ??
			allStreamTurns[allStreamTurns.length - 1]
		);
	});

	let streamPreEl = $state<HTMLElement | undefined>(undefined);
	let userScrolledUp = $state(false);

	function handleStreamScroll() {
		if (!streamPreEl) return;
		userScrolledUp =
			streamPreEl.scrollTop + streamPreEl.clientHeight < streamPreEl.scrollHeight - 16;
	}

	$effect(() => {
		const textLen = activeStream?.text.length ?? 0;
		void textLen;
		if (streamPreEl && !userScrolledUp) {
			streamPreEl.scrollTop = streamPreEl.scrollHeight;
		}
	});

	const hasFinalFallbackResponse = $derived(
		shownStatus !== 'failed' &&
			!ai.hasStructuredOutput &&
			!ai.outputText &&
			finalResponse !== null &&
			finalResponse !== undefined &&
			(typeof finalResponse !== 'string' || finalResponse.trim().length > 0)
	);

	const thinkingBlocks = $derived.by(() => {
		const out: string[] = [];
		if (ai.thinking) out.push(ai.thinking);
		for (const msg of ai.messages) {
			for (const p of msg.parts ?? []) {
				if (p.kind === 'thinking' && p.text) out.push(p.text);
			}
		}
		return out;
	});
</script>

{#if ai.model || ai.usage || ai.stopReasonInfo || ai.reasoning || ai.cacheEnabled !== null}
	<dl
		class="mt-4 grid grid-cols-kv-sm gap-x-4 gap-y-1.5 rounded-control bg-tint px-3.5 py-2.5 text-support"
		data-testid="ai-step-summary"
	>
		{#if ai.model}
			<dt class="text-muted">Model</dt>
			<dd class="min-w-0 mono break-words text-ink" data-testid="ai-step-model">{ai.model}</dd>
		{/if}
		{#if ai.usage}
			<dt class="text-muted">Tokens</dt>
			<dd class="min-w-0 mono break-words text-ink tabular-nums" data-testid="ai-step-tokens">
				{hasCacheCounts ? formatAiTokensSplit(ai.usage) : formatAiTokens(ai.usage)}
			</dd>
		{/if}
		{#if hasCacheCounts && ai.usage}
			<dt class="text-muted">Cached</dt>
			<dd class="min-w-0 mono text-ink tabular-nums" data-testid="ai-step-cached">
				{#if ai.usage.cacheReadTokens !== null && ai.usage.cacheReadTokens > 0}
					{num(ai.usage.cacheReadTokens)} read
					{#if cachePct !== null}
						<span class="text-secondary">({cachePct}% of prompt)</span>
					{/if}
				{/if}
				{#if ai.usage.cacheWriteTokens !== null && ai.usage.cacheWriteTokens > 0}
					{#if ai.usage.cacheReadTokens !== null && ai.usage.cacheReadTokens > 0}
						<span class="text-muted"> · </span>
					{/if}
					{num(ai.usage.cacheWriteTokens)} written
				{/if}
			</dd>
		{/if}
		{#if ai.stopReasonInfo && (ai.stopReasonInfo.tone !== 'ok' || ai.action === 'complete')}
			<dt class="text-muted">Stop reason</dt>
			<dd class="flex min-w-0 items-center gap-2" data-testid="ai-step-stop-reason">
				<Status tone={ai.stopReasonInfo.tone} text={ai.stopReasonInfo.label} />
				<span class="mono text-meta text-muted">{ai.stopReasonInfo.raw}</span>
			</dd>
		{/if}
		{#if ai.reasoning}
			<dt class="text-muted">Reasoning</dt>
			<dd class="min-w-0 text-ink capitalize">{ai.reasoning}</dd>
		{/if}
	</dl>
{/if}

{#if activeStream && (activeStream.text.length > 0 || !activeStream.done)}
	<div class="mt-5" data-testid="ai-step-streaming">
		<div class="flex flex-wrap items-center justify-between gap-2">
			<h3 class="flex items-center gap-2 text-micro font-semibold tracking-eyebrow text-muted">
				{#if !activeStream.done}
					<span class="size-1.5 animate-pulse rounded-full bg-running" aria-hidden="true"></span>
				{/if}
				<span>STREAMING OUTPUT</span>
			</h3>
			{#if allStreamTurns.length > 1}
				<div class="flex items-center gap-1" role="tablist" aria-label="Streamed turns">
					{#each allStreamTurns as t (t.turn)}
						<button
							type="button"
							role="tab"
							aria-selected={activeStream.turn === t.turn}
							class="rounded-control px-2 py-0.5 text-meta {activeStream.turn === t.turn
								? 'bg-selected font-medium text-ink'
								: 'text-muted hover:text-ink'}"
							onclick={() => (selectedStreamTurn = t.turn)}
						>
							Turn {t.turn + 1}
						</button>
					{/each}
				</div>
			{/if}
		</div>
		<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre
			bind:this={streamPreEl}
			onscroll={handleStreamScroll}
			tabindex="0"
			role="region"
			aria-label="Streaming output"
			aria-live="polite"
			class="mt-2 max-h-60 overflow-auto rounded-control bg-tint p-3.5 font-sans text-support leading-relaxed break-words whitespace-pre-wrap text-ink">{activeStream.text ||
				'Waiting for model output…'}</pre>
	</div>
{/if}

{#if ai.validationErrors.length > 0}
	<div
		class="mt-5 rounded-control bg-failed-surface p-3 text-support text-failed-text"
		role="alert"
		data-testid="ai-step-validation-errors"
	>
		<h3 class="text-micro font-semibold tracking-eyebrow">VALIDATION ERRORS</h3>
		<ul class="mt-1.5 list-disc space-y-1 pl-4 text-meta">
			{#each ai.validationErrors as err, idx (idx)}
				<li>{err}</li>
			{/each}
		</ul>
	</div>
{/if}

{#if ai.followUp}
	<div class="mt-5" data-testid="ai-step-follow-up">
		<h3 class="text-micro font-semibold tracking-eyebrow text-muted">FOLLOW-UP / REPAIR PROMPT</h3>
		<p
			class="mt-2 rounded-control bg-tint p-3 text-support break-words whitespace-pre-wrap text-ink"
		>
			{ai.followUp}
		</p>
	</div>
{/if}

{#if ai.toolCalls.length > 0}
	<div class="mt-5" data-testid="ai-step-tool-calls">
		<h3 class="text-micro font-semibold tracking-eyebrow text-muted">
			TOOL CALLS · {ai.toolCalls.length}
		</h3>
		<ul class="mt-2 space-y-2">
			{#each ai.toolCalls as tc, i (tc.toolCallId ?? i)}
				{@const corr = correlations[i] ?? { childRun: null, dispatchStep: null }}
				{@const ds = corr.dispatchStep}
				{@const child = corr.childRun}
				{@const displayName =
					(ds ? toolDispatchLabel(ds) : null) ??
					(typeof (tc.arguments as Record<string, unknown> | null)?.tool_name === 'string'
						? ((tc.arguments as Record<string, unknown>).tool_name as string)
						: tc.name)}
				{@const dsStatus = ds ? stepStatusWords(ds.status) : null}
				{@const childStatus = child ? runStatusLabel(child.status) : null}
				{@const entries = argEntries(tc.arguments)}
				<li class="rounded-control bg-tint p-3.5 text-support" data-testid="ai-tool-call-card">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div class="flex min-w-0 flex-wrap items-center gap-2">
							<span
								class="size-1.5 shrink-0 rounded-full {dsStatus?.tone === 'failed' ||
								childStatus?.tone === 'failed'
									? 'bg-failed'
									: dsStatus?.tone === 'waiting' || childStatus?.tone === 'waiting'
										? 'bg-waiting'
										: dsStatus?.tone === 'running' || childStatus?.tone === 'running'
											? 'bg-running'
											: 'bg-ok'}"
								aria-hidden="true"
							></span>
							<span class="mono font-semibold text-ink">{displayName}</span>
							{#if ds?.connection?.title}
								<span class="text-meta text-muted">{ds.connection.title}</span>
							{:else if displayName !== tc.name}
								<span class="mono text-meta text-muted">{tc.name}</span>
							{/if}
						</div>
						<div class="flex items-center gap-3 text-meta text-muted tabular-nums">
							{#if ds?.durationMs !== null && ds?.durationMs !== undefined}
								<span class="mono">{duration(ds.durationMs)}</span>
							{:else if child?.durationMs !== null && child?.durationMs !== undefined}
								<span class="mono">{duration(child.durationMs)}</span>
							{/if}
							{#if child}
								<a
									class="font-medium link"
									href="/runs/{encodeURIComponent(child.id)}"
									data-testid="ai-tool-call-child-run"
								>
									Open run →
								</a>
							{/if}
						</div>
					</div>

					{#if child && child.status === 'suspended' && child.decisionId}
						<div
							class="mt-2 flex flex-wrap items-center justify-between gap-2 rounded-control bg-waiting-surface px-2.5 py-1.5 text-meta"
							data-testid="ai-tool-call-waiting-decision"
						>
							<Status tone="waiting" text="Waiting on a person" emphasis="medium" />
							<a
								class="font-medium text-waiting-strong hover:underline"
								href="/waiting?d={encodeURIComponent(child.decisionId)}"
							>
								Answer it →
							</a>
						</div>
					{/if}

					{#if entries.length > 0}
						<dl class="mt-2.5 grid grid-cols-kv-sm gap-x-4 gap-y-1 text-meta">
							{#each entries as [k, v] (k)}
								<dt class="truncate mono text-muted" title={k}>{k}</dt>
								<dd class="min-w-0 font-sans break-words text-ink">{formatArgValue(v)}</dd>
							{/each}
						</dl>
					{:else if tc.arguments !== null && tc.arguments !== undefined}
						<pre class="mt-2 overflow-auto mono text-meta text-ink">{formatArgValue(
								tc.arguments
							)}</pre>
					{/if}
				</li>
			{/each}
		</ul>
	</div>
{/if}

{#if ai.pendingToolResults.length > 0}
	<div class="mt-5" data-testid="ai-step-tool-results">
		<h3 class="text-micro font-semibold tracking-eyebrow text-muted">
			TOOL RESULTS · {ai.pendingToolResults.length}
		</h3>
		<ul class="mt-2 space-y-2">
			{#each ai.pendingToolResults as res, i (res.toolCallId ?? i)}
				<li
					class="rounded-control p-3 text-support {res.isError
						? 'bg-failed-surface text-failed-text'
						: 'bg-tint text-ink'}"
					data-testid="ai-tool-result-card"
					data-error={res.isError ? 'true' : 'false'}
				>
					<div class="flex flex-wrap items-center justify-between gap-2 text-meta">
						<span class="mono font-medium">
							{res.toolCallId ?? `Result ${i + 1}`}
						</span>
						{#if res.isError}
							<span class="font-semibold text-failed-text">Tool failed</span>
						{/if}
					</div>
					<pre
						class="mt-1.5 max-h-40 overflow-auto mono text-meta break-words whitespace-pre-wrap">{typeof res.content ===
						'string'
							? res.content
							: json(res.content)}</pre>
				</li>
			{/each}
		</ul>
	</div>
{/if}

{#if shownStatus === 'failed'}
	{#if errorBlock}
		{@render errorBlock(step)}
	{/if}
{:else if ai.hasStructuredOutput}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">STRUCTURED OUTPUT</h3>
	<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<pre
		tabindex="0"
		role="region"
		aria-label="Structured output"
		class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 mono"
		data-testid="ai-step-output">{json(ai.structuredOutput)}</pre>
{:else if ai.outputText}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">
		{ai.action === 'complete' ? 'FINAL RESPONSE' : 'ANSWER'}
	</h3>
	<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<pre
		tabindex="0"
		role="region"
		aria-label="Answer"
		class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3.5 font-sans text-support leading-relaxed break-words whitespace-pre-wrap text-ink"
		data-testid="ai-step-output">{ai.outputText}</pre>
{:else if hasFinalFallbackResponse}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">
		{finalTurnNumber ? `FINAL RESPONSE (TURN ${finalTurnNumber})` : 'FINAL RESPONSE'}
	</h3>
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<pre
		tabindex="0"
		role="region"
		aria-label="Final response"
		class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3.5 font-sans text-support leading-relaxed break-words whitespace-pre-wrap text-ink"
		data-testid="ai-step-final-response">{typeof finalResponse === 'string'
			? finalResponse
			: json(finalResponse)}</pre>
{/if}

{#if thinkingBlocks.length > 0}
	<details class="mt-4 text-support" data-testid="ai-step-thinking">
		<summary class="cursor-pointer text-meta text-muted hover:text-ink">
			Thinking / reasoning
		</summary>
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre
			tabindex="0"
			role="region"
			aria-label="Thinking"
			class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 text-meta break-words whitespace-pre-wrap text-secondary">{thinkingBlocks.join(
				'\n\n'
			)}</pre>
	</details>
{/if}

{#if ai.systemPrompt}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">SYSTEM PROMPT</h3>
	<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<pre
		tabindex="0"
		role="region"
		aria-label="System prompt"
		class="mt-2 max-h-40 overflow-auto rounded-control bg-tint p-3 text-support break-words whitespace-pre-wrap"
		data-testid="ai-step-system-prompt">{ai.systemPrompt}</pre>
{/if}

{#if ai.prompt}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">PROMPT</h3>
	<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<pre
		tabindex="0"
		role="region"
		aria-label="Prompt"
		class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 text-support break-words whitespace-pre-wrap"
		data-testid="ai-step-prompt">{ai.prompt}</pre>
{:else if ai.messages.length}
	<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">MESSAGES</h3>
	<ol
		class="mt-2 max-h-55 space-y-2 overflow-auto rounded-control bg-tint p-3 text-support"
		data-testid="ai-step-messages"
	>
		{#each ai.messages as msg, i (i)}
			<li class="border-t border-row pt-2 first:border-t-0 first:pt-0">
				<div class="text-micro font-semibold tracking-eyebrow text-muted uppercase">
					{msg.role}
				</div>
				{#if msg.parts?.length}
					<div class="mt-1 space-y-1.5">
						{#each msg.parts as part, pi (pi)}
							{#if part.kind === 'text'}
								<p class="break-words whitespace-pre-wrap text-ink">{part.text}</p>
							{:else if part.kind === 'thinking'}
								<details class="text-meta text-secondary">
									<summary class="cursor-pointer hover:text-ink">Thinking</summary>
									<p class="mt-1 break-words whitespace-pre-wrap">{part.text}</p>
								</details>
							{:else if part.kind === 'blob'}
								<BlobPreviewList blobs={[part.blob]} heading="" />
							{:else if part.kind === 'tool_use'}
								<div class="mono text-meta text-secondary">
									Called <strong class="text-ink">{part.name}</strong>
								</div>
							{:else if part.kind === 'tool_result'}
								<div
									class="rounded-control px-2.5 py-1.5 text-meta {part.isError
										? 'bg-failed-surface text-failed-text'
										: 'bg-white text-secondary'}"
								>
									{#if part.isError}
										<span class="font-semibold">Tool failed: </span>
									{/if}
									<span class="mono break-words">
										{typeof part.content === 'string' ? part.content : json(part.content)}
									</span>
								</div>
							{/if}
						{/each}
					</div>
				{:else}
					<p class="mt-1 break-words whitespace-pre-wrap text-ink">{msg.content}</p>
				{/if}
			</li>
		{/each}
	</ol>
{/if}

{#if ai.documents.length > 0}
	<BlobPreviewList blobs={ai.documents} heading="DOCUMENTS" />
{/if}

<div class="mt-4 flex flex-wrap items-center justify-between gap-3 text-support">
	<details class="min-w-0 flex-1">
		<summary class="cursor-pointer text-meta text-muted hover:text-ink">
			Raw input &amp; output JSON
		</summary>
		<h4 class="mt-3 text-micro font-semibold tracking-eyebrow text-muted">INPUT</h4>
		<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre
			tabindex="0"
			role="region"
			aria-label="Input"
			class="mt-1.5 max-h-55 overflow-auto rounded-control bg-tint p-3 mono">{stepInputs(step) ===
				null || stepInputs(step) === undefined
				? '—'
				: json(stepInputs(step))}</pre>
		{#if shownStatus !== 'failed'}
			<h4 class="mt-3 text-micro font-semibold tracking-eyebrow text-muted">OUTPUT</h4>
			<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<pre
				tabindex="0"
				role="region"
				aria-label="Output"
				class="mt-1.5 max-h-55 overflow-auto rounded-control bg-tint p-3 mono">{stepOutputs(
					step
				) === null || stepOutputs(step) === undefined
					? '—'
					: json(stepOutputs(step))}</pre>
		{/if}
	</details>
	{#if step.connection}
		<p class="text-meta text-secondary">
			Called through <strong class="font-semibold text-ink">{step.connection.title}</strong> · the key
			stayed sealed
		</p>
	{/if}
</div>
