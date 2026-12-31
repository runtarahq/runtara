<script lang="ts">
	import type { RunDetail, RunStep, RunSummary } from '#lib/api/types.js';
	import { clockSeconds, duration } from '#lib/domain/format.js';
	import { permissionRefusal } from '#lib/domain/run-permissions.js';
	import {
		buildStepTree,
		toolDispatchLabel,
		type StepTreeIteration
	} from '#lib/domain/run-tree.js';
	import { errorEnvelope, stepKey, stepTitle } from '#lib/domain/run.js';

	let {
		steps,
		selectedKey,
		bars,
		run,
		children = [],
		tz,
		onSelect,
		onLoadScope
	}: {
		steps: RunStep[];
		selectedKey: string | null;
		bars: Map<string, { left: number; width: number }>;
		run: Pick<RunDetail, 'status' | 'error' | 'statusText'>;
		children?: RunSummary[];
		tz?: string;
		onSelect: (key: string) => void;
		onLoadScope?: (scopeId: string) => Promise<void> | void;
	} = $props();

	let showNotRun = $state(false);
	let collapsedLoops = $state<Record<string, boolean>>({});
	let expandedIters = $state<Record<string, boolean>>({});
	let loadingScopeId = $state<string | null>(null);

	$effect(() => {
		void run;
		// Keep showNotRun scoped per run view; reset only if all steps disappear.
		if (steps.length === 0) showNotRun = false;
	});

	function shownStatus(step: RunStep): RunStep['status'] | 'stopped' {
		return run.status === 'cancelled' && step.status === 'failed' && !step.error
			? 'stopped'
			: step.status;
	}

	function stepPermissionRefusal(step: RunStep) {
		const runs = errorEnvelope(run.error ?? run.statusText);
		const fallback =
			runs && (runs.stepId === step.stepId || /_error=true/.test(String(step.error)))
				? (run.error ?? run.statusText)
				: null;
		return permissionRefusal(step.error, fallback);
	}

	const notRunCount = $derived(steps.filter((s) => !s.scopeId && s.status === 'not_run').length);
	const rootCount = $derived(steps.filter((s) => !s.scopeId).length);
	const canCollapseNotRun = $derived(
		run.status === 'completed' && notRunCount > 0 && notRunCount < rootCount
	);

	const visibleInputSteps = $derived(
		canCollapseNotRun && !showNotRun
			? steps.filter((s) => s.scopeId || s.status !== 'not_run' || stepKey(s) === selectedKey)
			: steps
	);

	const tree = $derived(buildStepTree(visibleInputSteps));

	const waitingToolLabels = $derived(
		new Set(
			children
				.filter((c) => c.status === 'suspended' && Boolean(c.decisionId) && Boolean(c.runLabel))
				.map((c) => c.runLabel!)
		)
	);

	function isLoopExpanded(key: string): boolean {
		return !collapsedLoops[key];
	}

	function toggleLoop(key: string) {
		collapsedLoops = { ...collapsedLoops, [key]: !collapsedLoops[key] };
	}

	function isIterExpanded(iter: StepTreeIteration): boolean {
		if (expandedIters[iter.scopeId]) return true;
		if (iter.primaryKey && iter.primaryKey === selectedKey) return true;
		if (iter.toolSteps.some((ts) => stepKey(ts) === selectedKey)) return true;
		return iter.nodes.some((n) => n.key === selectedKey);
	}

	function toggleIter(scopeId: string) {
		expandedIters = { ...expandedIters, [scopeId]: !expandedIters[scopeId] };
	}

	async function loadNextScope(scopeId: string) {
		if (!onLoadScope || loadingScopeId) return;
		loadingScopeId = scopeId;
		try {
			await onLoadScope(scopeId);
		} finally {
			loadingScopeId = null;
		}
	}

	function dotClass(st: RunStep['status'] | 'stopped', hasRefusal: boolean): string {
		if (st === 'completed') return 'bg-ok';
		if (st === 'failed') return hasRefusal ? 'bg-waiting' : 'bg-failed';
		if (st === 'running') return 'bg-running';
		if (st === 'suspended') return 'bg-waiting';
		if (st === 'stopped') return 'bg-muted';
		return 'border border-border-focus';
	}

	function statusSrText(st: RunStep['status'] | 'stopped'): string {
		switch (st) {
			case 'not_run':
				return 'Not run yet';
			case 'completed':
				return 'Finished';
			case 'failed':
				return 'Failed';
			case 'running':
				return 'Running';
			case 'stopped':
				return 'Stopped';
			default:
				return 'Waiting';
		}
	}
</script>

{#snippet stepBarAndClock(s: RunStep, st: RunStep['status'] | 'stopped')}
	{@const bar = bars.get(stepKey(s))}
	<span class="relative hidden h-1.5 rounded-full bg-row-2 sm:block">
		{#if bar}<span
				class="absolute top-0 timeline-bar h-full rounded-full {st === 'failed'
					? 'bg-failed'
					: st === 'running'
						? 'bg-running'
						: 'bg-border-focus'}"
				style:--bar-left="{bar.left * 100}%"
				style:--bar-width="{bar.width * 100}%"
			></span>{/if}
	</span>
	<span class="text-right mono text-muted">
		{s.startedAt ? clockSeconds(s.startedAt, tz) : ''}
	</span>
{/snippet}

<div class="min-w-0 self-start">
	<ol class="rounded-container border border-hairline" aria-label="Steps" data-testid="steps">
		{#each tree.rootNodes as node (node.key)}
			{@const s = node.step}
			{@const st = shownStatus(s)}
			{@const refusal = st === 'failed' ? stepPermissionRefusal(s) : null}
			{@const iterTotal = s.iterationStats?.total ?? node.iterations.length}
			<li class="border-t border-row first:border-t-0">
				{#if node.isLoop && node.iterations.length > 0}
					<div
						class="grid w-full grid-cols-run-step items-center gap-3 px-4 py-2.5 text-support sm:grid-cols-run-step-wide {selectedKey ===
						node.key
							? 'bg-selected'
							: 'hover:bg-tint'}"
					>
						<button
							type="button"
							aria-label="{s.number}: {isLoopExpanded(node.key) ? 'Collapse' : 'Expand'} {stepTitle(
								s
							)}"
							aria-expanded={isLoopExpanded(node.key)}
							class="inline-flex h-6 w-6 items-center justify-start rounded-control mono text-muted hover:text-ink"
							onclick={() => toggleLoop(node.key)}
							data-testid="toggle-loop-{node.key}"
						>
							{s.number}
						</button>
						<button
							type="button"
							class="col-span-2 grid min-w-0 grid-cols-subgrid items-center text-left sm:col-span-3"
							aria-current={selectedKey === node.key ? 'step' : undefined}
							onclick={() => onSelect(node.key)}
							data-testid="step"
							data-status={st}
							data-number={s.number}
							data-permission-refusal={refusal ? 'true' : undefined}
						>
							<span class="flex min-w-0 items-center gap-2 {st === 'not_run' ? 'text-muted' : ''}">
								<span
									class="size-1.75 shrink-0 rounded-full {dotClass(st, Boolean(refusal))}"
									aria-hidden="true"
								></span>
								<span class="truncate font-medium">{stepTitle(s)}</span>
								{#if refusal}
									<span
										class="shrink-0 rounded-full border border-waiting-border bg-waiting-surface px-1.5 py-0.5 text-2xs font-medium text-waiting-strong"
										data-testid="step-blocked-badge"
									>
										Blocked
									</span>
								{/if}
								{#if s.fromVersion}
									<span class="shrink-0 mono text-2xs text-muted" title="Ran on v{s.fromVersion}">
										v{s.fromVersion}
									</span>
								{/if}
								<span class="hidden truncate text-muted sm:inline">
									{s.kindLabel}{#if iterTotal > 0}
										· {iterTotal} {iterTotal === 1 ? 'iteration' : 'iterations'}{/if}
								</span>
								<span class="sr-only">{statusSrText(st)}</span>
							</span>
							{@render stepBarAndClock(s, st)}
						</button>
					</div>
				{:else}
					<button
						type="button"
						class="grid w-full grid-cols-run-step items-center gap-3 px-4 py-2.5 text-left text-support sm:grid-cols-run-step-wide {selectedKey ===
						node.key
							? 'bg-selected'
							: 'hover:bg-tint'}"
						aria-current={selectedKey === node.key ? 'step' : undefined}
						onclick={() => onSelect(node.key)}
						data-testid="step"
						data-status={st}
						data-number={s.number}
						data-permission-refusal={refusal ? 'true' : undefined}
					>
						<span class="mono text-muted">{s.number}</span>
						<span class="flex min-w-0 items-center gap-2 {st === 'not_run' ? 'text-muted' : ''}">
							<span
								class="size-1.75 shrink-0 rounded-full {dotClass(st, Boolean(refusal))}"
								aria-hidden="true"
							></span>
							<span class="truncate font-medium">{stepTitle(s)}</span>
							{#if refusal}
								<span
									class="shrink-0 rounded-full border border-waiting-border bg-waiting-surface px-1.5 py-0.5 text-2xs font-medium text-waiting-strong"
									data-testid="step-blocked-badge"
								>
									Blocked
								</span>
							{/if}
							{#if s.fromVersion}
								<span class="shrink-0 mono text-2xs text-muted" title="Ran on v{s.fromVersion}">
									v{s.fromVersion}
								</span>
							{/if}
							<span class="hidden truncate text-muted sm:inline">{s.kindLabel}</span>
							<span class="sr-only">{statusSrText(st)}</span>
						</span>
						{@render stepBarAndClock(s, st)}
					</button>
				{/if}

				{#if node.isLoop && isLoopExpanded(node.key) && (node.iterations.length > 0 || node.unloadedScopeIds.length > 0)}
					<ol class="border-t border-row bg-white" data-testid="loop-iterations">
						{#each node.iterations as iter (iter.scopeId)}
							{#if iter.isAiTurn && iter.primaryStep && iter.primaryKey}
								{@const ts = iter.primaryStep}
								{@const tst = iter.status === 'suspended' ? 'suspended' : shownStatus(ts)}
								{@const tRefusal = tst === 'failed' ? stepPermissionRefusal(ts) : null}
								{@const showTools = isIterExpanded(iter)}
								<li class="border-t border-row first:border-t-0">
									{#if iter.toolSteps.length > 0}
										<div
											class="grid w-full grid-cols-run-step items-center gap-3 py-2 pr-4 pl-7 text-support sm:grid-cols-run-step-wide {selectedKey ===
											iter.primaryKey
												? 'bg-selected'
												: 'hover:bg-tint'}"
										>
											<button
												type="button"
												aria-label="{showTools ? 'Collapse' : 'Expand'} {iter.label} tool steps"
												aria-expanded={showTools}
												class="inline-flex h-5 w-5 items-center justify-end rounded-control px-0.5 mono text-2xs text-muted hover:text-ink"
												onclick={() => toggleIter(iter.scopeId)}
												data-testid="toggle-iter-{iter.scopeId}"
											>
												<span aria-hidden="true">{showTools ? '▾' : '▸'}</span>
											</button>
											<button
												type="button"
												class="col-span-2 grid min-w-0 grid-cols-subgrid items-center text-left sm:col-span-3"
												aria-current={selectedKey === iter.primaryKey ? 'step' : undefined}
												onclick={() => onSelect(iter.primaryKey!)}
												data-testid="step"
												data-scope={iter.scopeId}
												data-status={tst}
												data-number={ts.number}
											>
												<span class="flex min-w-0 items-center gap-2">
													<span
														class="size-1.75 shrink-0 rounded-full {dotClass(
															tst,
															Boolean(tRefusal)
														)}"
														aria-hidden="true"
													></span>
													<span class="shrink-0 font-medium text-ink">{iter.label}</span>
													{#if iter.subtitle}
														<span class="truncate text-muted">{iter.subtitle}</span>
													{/if}
													{#if ts.fromVersion}
														<span class="shrink-0 mono text-2xs text-muted">v{ts.fromVersion}</span>
													{/if}
													<span class="sr-only">{statusSrText(tst)}</span>
												</span>
												{@render stepBarAndClock(ts, tst)}
											</button>
										</div>
									{:else}
										<button
											type="button"
											class="grid w-full grid-cols-run-step items-center gap-3 py-2 pr-4 pl-7 text-left text-support sm:grid-cols-run-step-wide {selectedKey ===
											iter.primaryKey
												? 'bg-selected'
												: 'hover:bg-tint'}"
											aria-current={selectedKey === iter.primaryKey ? 'step' : undefined}
											onclick={() => onSelect(iter.primaryKey!)}
											data-testid="step"
											data-scope={iter.scopeId}
											data-status={tst}
											data-number={ts.number}
										>
											<span></span>
											<span class="flex min-w-0 items-center gap-2">
												<span
													class="size-1.75 shrink-0 rounded-full {dotClass(tst, Boolean(tRefusal))}"
													aria-hidden="true"
												></span>
												<span class="shrink-0 font-medium text-ink">{iter.label}</span>
												{#if iter.subtitle}
													<span class="truncate text-muted">{iter.subtitle}</span>
												{/if}
												{#if ts.fromVersion}
													<span class="shrink-0 mono text-2xs text-muted">v{ts.fromVersion}</span>
												{/if}
												<span class="sr-only">{statusSrText(tst)}</span>
											</span>
											{@render stepBarAndClock(ts, tst)}
										</button>
									{/if}

									{#if showTools && iter.toolSteps.length > 0}
										<ol class="border-t border-row bg-white" data-testid="turn-tool-steps">
											{#each iter.toolSteps as toolStep (stepKey(toolStep))}
												{@const toolKey = stepKey(toolStep)}
												{@const toolStatus = shownStatus(toolStep)}
												{@const toolName = toolDispatchLabel(toolStep)}
												{@const toolRunLabel =
													typeof (toolStep.inputs as Record<string, unknown> | null)?.runLabel ===
													'string'
														? ((toolStep.inputs as Record<string, unknown>).runLabel as string)
														: ''}
												{@const isWaitingChild = waitingToolLabels.has(toolRunLabel)}
												<li class="border-t border-row first:border-t-0">
													<button
														type="button"
														class="grid w-full grid-cols-run-step items-center gap-3 py-1.5 pr-4 pl-10 text-left text-meta sm:grid-cols-run-step-wide {selectedKey ===
														toolKey
															? 'bg-selected'
															: 'hover:bg-tint'}"
														aria-current={selectedKey === toolKey ? 'step' : undefined}
														onclick={() => onSelect(toolKey)}
														data-testid="step"
														data-scope={toolStep.scopeId ?? undefined}
														data-status={toolStatus}
														data-number={toolStep.number}
													>
														<span></span>
														<span class="flex min-w-0 items-center gap-2">
															<span
																class="size-1.5 shrink-0 rounded-full {dotClass(toolStatus, false)}"
																aria-hidden="true"
															></span>
															<span class="shrink-0 mono font-medium text-ink">
																{toolStep.stepId}
															</span>
															{#if toolName || toolStep.durationMs !== null}
																{@const toolMeta = [
																	toolName,
																	toolStep.durationMs !== null
																		? duration(toolStep.durationMs)
																		: null
																]
																	.filter(Boolean)
																	.join(' · ')}
																<span class="truncate text-muted">{toolMeta}</span>
															{/if}
															{#if isWaitingChild}
																<span class="shrink-0 text-2xs font-medium text-waiting-text">
																	Waiting
																</span>
															{/if}
															<span class="sr-only">{statusSrText(toolStatus)}</span>
														</span>
														{@render stepBarAndClock(toolStep, toolStatus)}
													</button>
												</li>
											{/each}
										</ol>
									{/if}
								</li>
							{:else}
								{#each iter.nodes as childNode (childNode.key)}
									{@const cs = childNode.step}
									{@const cst = shownStatus(cs)}
									<li class="border-t border-row first:border-t-0">
										<button
											type="button"
											class="grid w-full grid-cols-run-step items-center gap-3 py-2 pr-4 pl-7 text-left text-support sm:grid-cols-run-step-wide {selectedKey ===
											childNode.key
												? 'bg-selected'
												: 'hover:bg-tint'}"
											aria-current={selectedKey === childNode.key ? 'step' : undefined}
											onclick={() => onSelect(childNode.key)}
											data-testid="step"
											data-scope={cs.scopeId ?? undefined}
											data-status={cst}
											data-number={cs.number}
										>
											<span class="mono text-2xs text-muted">{iter.index + 1}</span>
											<span class="flex min-w-0 items-center gap-2">
												<span
													class="size-1.75 shrink-0 rounded-full {dotClass(cst, false)}"
													aria-hidden="true"
												></span>
												<span class="truncate font-medium">{stepTitle(cs)}</span>
												<span class="hidden truncate text-muted sm:inline">{cs.kindLabel}</span>
												<span class="sr-only">{statusSrText(cst)}</span>
											</span>
											{@render stepBarAndClock(cs, cst)}
										</button>
									</li>
								{/each}
							{/if}
						{/each}
						{#if node.unloadedScopeIds.length > 0 && onLoadScope}
							<li class="border-t border-row px-7 py-2">
								<button
									type="button"
									class="text-meta text-link hover:text-link-hover disabled:text-muted"
									disabled={loadingScopeId !== null}
									onclick={() => void loadNextScope(node.unloadedScopeIds[0])}
									data-testid="load-more-iterations"
								>
									{loadingScopeId === node.unloadedScopeIds[0]
										? 'Loading iteration…'
										: `Load iteration (${node.unloadedScopeIds.length} remaining)`}
								</button>
							</li>
						{/if}
					</ol>
				{/if}
			</li>
		{/each}
	</ol>

	{#if canCollapseNotRun}
		<button
			type="button"
			class="mt-2 px-1 text-meta text-muted hover:text-ink"
			onclick={() => (showNotRun = !showNotRun)}
			data-testid="toggle-not-run-steps"
		>
			{showNotRun
				? `Hide ${notRunCount} ${notRunCount === 1 ? 'step' : 'steps'} not taken`
				: `Show ${notRunCount} ${notRunCount === 1 ? 'step' : 'steps'} not taken`}
		</button>
	{/if}
</div>
