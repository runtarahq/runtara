<script lang="ts">
	import X from '@lucide/svelte/icons/x';
	import Status from '#lib/ui/Status.svelte';
	import { diagnosticHeadline } from '../diagnostic-words';
	import type { DiagnosticView, HorizonPlan } from '../types';

	type Tab = 'advisories' | 'waves' | 'optimizations';

	let {
		plan = null,
		diagnostics = [],
		loading = false,
		error = null,
		onJumpToDiagnostic,
		onSelectStep,
		onClose
	}: {
		plan: HorizonPlan | null;
		diagnostics: DiagnosticView[];
		loading?: boolean;
		error?: string | null;
		onJumpToDiagnostic?: (diag: DiagnosticView) => void;
		onSelectStep?: (stepId: string) => void;
		onClose: () => void;
	} = $props();

	let tab = $state<Tab>('advisories');

	const elidedCount = $derived(plan ? plan.eachBuffers.filter((b) => b.elided).length : 0);
	const narrowedCount = $derived(plan ? plan.narrowedBindings.length : 0);
	const allSuspensions = $derived.by(() => {
		if (!plan) return [];
		return plan.branches.flatMap((b) =>
			b.suspensionPoints
				.filter((sp) => sp.kind !== 'post-effect-checkpoint')
				.map((sp) => ({ branch: b.id, branchStep: b.stepId, ...sp }))
		);
	});
</script>

<section
	aria-label="Snapshots and waves inspector"
	data-testid="horizon-drawer"
	class="flex max-h-64 flex-col border-t border-hairline bg-white text-support"
>
	<header
		class="flex flex-wrap items-center justify-between gap-2 border-b border-hairline px-3 py-1.5"
	>
		<div class="flex flex-wrap items-center gap-3">
			<div role="tablist" aria-label="Snapshot inspection tabs" class="flex items-center gap-1">
				<button
					type="button"
					role="tab"
					aria-selected={tab === 'advisories'}
					onclick={() => (tab = 'advisories')}
					class="rounded-control px-2 py-0.5 text-micro font-medium {tab === 'advisories'
						? 'bg-selected text-ink'
						: 'text-secondary hover:bg-tint hover:text-ink'}"
				>
					Advisories ({diagnostics.length})
				</button>
				<button
					type="button"
					role="tab"
					aria-selected={tab === 'waves'}
					onclick={() => (tab = 'waves')}
					class="rounded-control px-2 py-0.5 text-micro font-medium {tab === 'waves'
						? 'bg-selected text-ink'
						: 'text-secondary hover:bg-tint hover:text-ink'}"
				>
					Waves ({plan?.waves.length ?? 0})
				</button>
				<button
					type="button"
					role="tab"
					aria-selected={tab === 'optimizations'}
					onclick={() => (tab = 'optimizations')}
					class="rounded-control px-2 py-0.5 text-micro font-medium {tab === 'optimizations'
						? 'bg-selected text-ink'
						: 'text-secondary hover:bg-tint hover:text-ink'}"
				>
					Snapshots &amp; optimizations ({narrowedCount + elidedCount})
				</button>
			</div>

			{#if plan}
				<div
					class="flex flex-wrap items-center gap-2 text-2xs text-secondary"
					data-testid="horizon-budget-strip"
				>
					<span
						class="rounded-full border border-hairline px-2 py-0.5 {plan.budget.maxLiveSlots >=
						plan.budget.highLiveSlotThreshold
							? 'border-waiting-border bg-waiting-surface text-waiting-strong'
							: 'bg-tint text-ink'}"
					>
						Peak slots: {plan.budget.maxLiveSlots}/{plan.budget.highLiveSlotThreshold}
					</span>
					<span
						class="rounded-full border border-hairline px-2 py-0.5 {plan.budget.nestedBufferSites
							.length > 0
							? 'border-waiting-border bg-waiting-surface text-waiting-strong'
							: 'bg-tint text-ink'}"
					>
						Max buffers: {plan.budget.maxLiveBuffers}
					</span>
					<span class="rounded-full border border-hairline bg-tint px-2 py-0.5 text-ink">
						Auto-narrowed: {narrowedCount}
					</span>
					<span class="rounded-full border border-hairline bg-tint px-2 py-0.5 text-ink">
						Elided lists: {elidedCount}
					</span>
				</div>
			{/if}
		</div>

		<button
			type="button"
			aria-label="Close snapshots inspector"
			onclick={onClose}
			class="inline-flex size-6 items-center justify-center rounded-control text-secondary hover:bg-tint hover:text-ink"
		>
			<X class="size-3.5" strokeWidth={1.5} aria-hidden="true" />
		</button>
	</header>

	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div tabindex="0" class="min-h-0 flex-1 overflow-y-auto px-3 py-2">
		{#if loading && !plan && diagnostics.length === 0}
			<p class="text-meta text-muted" role="status">Analyzing snapshots and waves…</p>
		{:else if error && !plan && diagnostics.length === 0}
			<p class="text-meta text-secondary">
				Snapshot plan is unavailable until errors are fixed ({error}).
			</p>
		{:else if tab === 'advisories'}
			{#if diagnostics.length === 0}
				<p class="text-meta text-secondary" data-testid="horizon-clean">
					No snapshot growth or parallelism issues found.
				</p>
			{:else}
				<ul class="space-y-1.5" data-testid="horizon-advisories-list">
					{#each diagnostics as diag, i (`${diag.code}-${diag.span.start}-${i}`)}
						<li class="rounded-control border border-hairline bg-tint/60 px-2.5 py-1.5">
							<button
								type="button"
								class="flex w-full flex-col gap-0.5 text-left hover:text-link"
								onclick={() => onJumpToDiagnostic?.(diag)}
							>
								<div class="flex items-center gap-2">
									<span class="mono text-2xs font-semibold text-waiting-strong">{diag.code}</span>
									<span class="text-micro font-medium text-ink">{diagnosticHeadline(diag)}</span>
								</div>
								{#if diag.hint}
									<span class="text-2xs text-secondary">{diag.hint}</span>
								{/if}
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		{:else if tab === 'waves'}
			{#if !plan || plan.waves.length === 0}
				<p class="text-meta text-secondary">
					No parallel `future` or `pmap` wave groups in this workflow.
				</p>
			{:else}
				<ul class="space-y-1.5" data-testid="horizon-waves-list">
					{#each plan.waves as wave, wi (`${wave.branch}-${wave.pc}-${wi}`)}
						<li
							class="flex flex-wrap items-center justify-between gap-2 rounded-control border border-hairline bg-tint/60 px-2.5 py-1.5 text-micro"
						>
							<div class="flex min-w-0 items-center gap-2">
								<Status
									tone={wave.overlaps ? 'ok' : 'waiting'}
									text={wave.overlaps ? 'Overlaps' : 'Sequential'}
								/>
								{#if wave.stepId}
									<button
										type="button"
										class="font-medium text-ink hover:text-link hover:underline"
										onclick={() => onSelectStep?.(wave.stepId!)}
									>
										{wave.stepId}
									</button>
								{:else}
									<span class="font-medium text-ink">{wave.kind}</span>
								{/if}
								<span class="text-2xs text-muted">
									{wave.kind === 'each'
										? wave.concurrencyLimit
											? `limit ${wave.concurrencyLimit}`
											: 'unlimited'
										: `${wave.childBranches.length} branches`}
								</span>
							</div>
							{#if !wave.overlaps && wave.blockingEffects.length > 0}
								<span class="mono text-2xs text-secondary">
									Blocking: {wave.blockingEffects.join(', ')}
								</span>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		{:else if plan}
			<div class="space-y-2.5 text-micro" data-testid="horizon-optimizations-list">
				{#if plan.narrowedBindings.length > 0}
					<div>
						<h4 class="mb-1 text-2xs font-semibold tracking-eyebrow text-muted">
							AUTO-NARROWED BINDINGS
						</h4>
						<ul class="space-y-1">
							{#each plan.narrowedBindings as nb, ni (`${nb.branch}-${nb.binding}-${ni}`)}
								<li
									class="flex items-center justify-between gap-2 rounded-control bg-tint px-2.5 py-1"
								>
									<span class="mono text-ink">
										{nb.binding} → {nb.fields.map((f) => `:${f}`).join(', ')}
									</span>
									<span class="text-2xs text-secondary">
										dropped full value across {nb.eliminatedSites}
										{nb.eliminatedSites === 1 ? 'pause' : 'pauses'}
									</span>
								</li>
							{/each}
						</ul>
					</div>
				{/if}

				{#if plan.eachBuffers.length > 0}
					<div>
						<h4 class="mb-1 text-2xs font-semibold tracking-eyebrow text-muted">
							SEQUENTIAL LISTS
						</h4>
						<ul class="space-y-1">
							{#each plan.eachBuffers as eb, ei (`${eb.branch}-${eb.pc}-${ei}`)}
								<li
									class="flex items-center justify-between gap-2 rounded-control bg-tint px-2.5 py-1"
								>
									<span class="font-medium text-ink">{eb.stepId ?? `list@${eb.pc}`}</span>
									<Status
										tone={eb.elided ? 'ok' : 'muted'}
										text={eb.elided ? 'Result buffer elided (O(1))' : 'Results kept in snapshot'}
									/>
								</li>
							{/each}
						</ul>
					</div>
				{/if}

				{#if allSuspensions.length > 0}
					<div>
						<h4 class="mb-1 text-2xs font-semibold tracking-eyebrow text-muted">PAUSE POINTS</h4>
						<ul class="space-y-1">
							{#each allSuspensions as sp, si (`${sp.branch}-${sp.pc}-${si}`)}
								<li
									class="flex flex-wrap items-center justify-between gap-2 rounded-control bg-tint px-2.5 py-1"
								>
									<div class="flex items-center gap-2">
										{#if sp.stepId}
											<button
												type="button"
												class="font-medium text-ink hover:text-link hover:underline"
												onclick={() => onSelectStep?.(sp.stepId!)}
											>
												{sp.stepId}
											</button>
										{:else}
											<span class="mono text-ink">pc {sp.pc}</span>
										{/if}
										{#if sp.effect}
											<span class="mono text-2xs text-muted">{sp.effect}</span>
										{/if}
									</div>
									<span class="text-2xs text-secondary">
										{sp.liveSlotCount}
										{sp.liveSlotCount === 1 ? 'slot' : 'slots'}
										{#if sp.liveSlots.length > 0}
											· <span class="mono">
												{sp.liveSlots.slice(0, 4).join(', ')}{sp.liveSlots.length > 4 ? ', …' : ''}
											</span>
										{/if}
									</span>
								</li>
							{/each}
						</ul>
					</div>
				{/if}
			</div>
		{/if}
	</div>
</section>
