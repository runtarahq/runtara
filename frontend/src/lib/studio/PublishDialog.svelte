<script lang="ts">
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import Status from '#lib/ui/Status.svelte';
	import { changeKindWords, type DraftChange } from './draft-diff';
	import type { UpgradeReport } from './types';
	import {
		notableUpgradeFindings,
		upgradeCompatibilityMeta,
		upgradeFindingSummary
	} from './upgrade-words';

	// Publish (spec 15, "Editing"): what changes for new runs, and that runs already going keep
	// the version they started with. Errors block it; warnings do not.
	let {
		open = $bindable(false),
		version,
		liveVersion,
		changes,
		upgradeReport = null,
		upgradeDiffLoading = false,
		errorCount = 0,
		error = null,
		publishing = false,
		parkedRunsCount = null,
		onUpgradeParkedRuns,
		onconfirm
	}: {
		open: boolean;
		/** The version that becomes live. */
		version: number;
		/** The version live now, when known. */
		liveVersion: number | null;
		/** Null when the changes cannot be worked out (the live version could not be read). */
		changes: DraftChange[] | null;
		/** Static compiler compatibility diff between live and draft for parked runs. */
		upgradeReport?: UpgradeReport | null;
		upgradeDiffLoading?: boolean;
		errorCount?: number;
		/** Why the last attempt failed, shown in the dialog. */
		error?: string | null;
		publishing?: boolean;
		/** Optional count of paused/waiting runs currently on older versions. */
		parkedRunsCount?: number | null;
		/** Optional handoff to open parked-run upgrade dialog. Return false to keep PublishDialog open. */
		onUpgradeParkedRuns?: () => void | boolean | Promise<boolean | void>;
		onconfirm: () => void;
	} = $props();

	let detailsOpen = $state(false);
	const compatMeta = $derived(
		upgradeReport ? upgradeCompatibilityMeta(upgradeReport.compatibility, liveVersion) : null
	);
	const findings = $derived(upgradeReport ? notableUpgradeFindings(upgradeReport) : []);
</script>

<Dialog bind:open title="Publish version {version}?" width={480}>
	<div class="mt-4 space-y-4 text-support" data-testid="studio-publish-dialog">
		{#if changes === null}
			<p class="text-secondary">New runs will use this draft.</p>
		{:else if changes.length === 0}
			<p class="text-secondary">
				Nothing changes for new runs: the draft is the same as the live version.
			</p>
		{:else}
			<p class="text-secondary">
				New runs will use {changes.length === 1 ? 'this change' : 'these changes'}:
			</p>
			<ul class="list-disc space-y-1 pl-5" data-testid="studio-publish-changes">
				{#each changes as change (`${change.target}:${change.id}`)}
					<li data-change-kind={change.kind}>
						<span class="font-medium text-ink">{change.name}</span>:
						<span class="text-secondary">{changeKindWords(change.kind)}</span>
					</li>
				{/each}
			</ul>
		{/if}
		<div class="space-y-2 rounded-control bg-tint px-3 py-2.5 text-secondary">
			<p>
				Runs already going keep the version they started with{liveVersion !== null
					? ` (version ${liveVersion})`
					: ''}.
			</p>
			{#if upgradeDiffLoading && !upgradeReport}
				<p class="text-meta text-muted" role="status">Checking parked-run compatibility…</p>
			{:else if compatMeta && upgradeReport}
				<div
					class="space-y-1.5 border-t border-hairline pt-2"
					data-testid="publish-upgrade-compatibility"
					data-compatibility={upgradeReport.compatibility}
				>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<Status tone={compatMeta.tone} text={compatMeta.badge} emphasis="medium" />
						{#if findings.length > 0}
							<button
								type="button"
								class="text-meta font-medium text-link hover:text-link-hover"
								aria-expanded={detailsOpen}
								onclick={() => (detailsOpen = !detailsOpen)}
								data-testid="publish-upgrade-details-toggle"
							>
								{detailsOpen ? 'Hide details' : `Details (${findings.length})`}
							</button>
						{/if}
					</div>
					<p class="text-meta text-secondary">{compatMeta.headline}</p>
					{#if detailsOpen && findings.length > 0}
						<ul
							class="space-y-1 rounded-control border border-hairline bg-white px-2.5 py-2 text-micro"
							data-testid="publish-upgrade-findings"
						>
							{#each findings as finding, fi (`${finding.kind}-${finding.stepId ?? fi}`)}
								<li
									class={finding.severity === 'breaking'
										? 'text-failed-text'
										: finding.severity === 'warning'
											? 'text-waiting-strong'
											: 'text-secondary'}
								>
									{upgradeFindingSummary(finding)}
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			{/if}
			{#if (parkedRunsCount && parkedRunsCount > 0) || (onUpgradeParkedRuns && liveVersion !== null)}
				<div class="flex flex-wrap items-center justify-between gap-2 pt-0.5 text-meta">
					{#if parkedRunsCount && parkedRunsCount > 0}
						<span>
							{parkedRunsCount}
							{parkedRunsCount === 1 ? 'parked run is' : 'parked runs are'} on an older version.
						</span>
					{:else}
						<span>Need existing paused runs on v{version}?</span>
					{/if}
					{#if onUpgradeParkedRuns}
						<button
							type="button"
							disabled={publishing || errorCount > 0}
							class="font-medium text-link hover:text-link-hover disabled:opacity-50"
							onclick={async () => {
								const res = await onUpgradeParkedRuns?.();
								if (res !== false) open = false;
							}}
							data-testid="publish-upgrade-parked-runs"
						>
							Upgrade parked runs →
						</button>
					{/if}
				</div>
			{/if}
		</div>
		{#if errorCount > 0}
			<p role="alert" class="text-failed-text">
				Fix {errorCount === 1 ? 'the problem' : `the ${errorCount} problems`} before publishing.
			</p>
		{:else if error && !publishing}
			<p role="alert" class="text-failed-text" data-testid="studio-publish-error">{error}</p>
		{/if}
		<div class="flex items-center justify-end gap-2 pt-1">
			<Button type="button" variant="secondary" onclick={() => (open = false)}>Cancel</Button>
			<Button
				type="button"
				variant="brand"
				disabled={publishing || errorCount > 0}
				aria-busy={publishing}
				onclick={onconfirm}
			>
				{publishing ? 'Publishing…' : `Publish v${version}`}
			</Button>
		</div>
	</div>
</Dialog>
