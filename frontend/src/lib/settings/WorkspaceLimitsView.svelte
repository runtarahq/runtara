<script lang="ts">
	import { management } from '#lib/api/client.js';
	import type { WorkspaceLimitsResponse } from '#lib/api/types.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import LoadError from '#lib/ui/LoadError.svelte';

	setPage({ plain: [{ label: 'Settings', href: '/settings' }, { label: 'Limits & usage' }] });

	let data = $state<WorkspaceLimitsResponse | null>(null);
	let loadError = $state(false);

	function load() {
		loadError = false;
		management.workspaceLimits().then(
			(res) => (data = res),
			() => (loadError = true)
		);
	}
	load();

	function fmtLimit(n: number | null, unit = ''): string {
		if (n === null || n === undefined) return 'Unlimited';
		return unit ? `${n.toLocaleString()} ${unit}` : n.toLocaleString();
	}
</script>

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="settings-limits">
	<h1 class="page-heading">Limits & usage</h1>
	<p class="mt-2 text-secondary">
		Current workspace consumption and configured operational guardrails.
	</p>

	{#if loadError}
		<LoadError what="Workspace limits" onretry={load} />
	{:else if data}
		<section class="mt-8" aria-label="Resource usage">
			<SectionHead title="CURRENT USAGE" />
			<div class="mt-2 grid grid-cols-1 gap-3 sm:grid-cols-3">
				<div class="rounded-container border border-hairline p-4" data-testid="usage-workflows">
					<div class="text-meta text-muted">Workflows</div>
					<div class="mt-1 text-2xl font-semibold">
						{data.usage.workflows.toLocaleString()}
						<span class="text-support font-normal text-muted">
							/ {fmtLimit(data.limits.maxWorkflows)}
						</span>
					</div>
				</div>
				<div class="rounded-container border border-hairline p-4" data-testid="usage-active-runs">
					<div class="text-meta text-muted">Active runs</div>
					<div class="mt-1 text-2xl font-semibold">
						{data.usage.activeExecutions.toLocaleString()}
						<span class="text-support font-normal text-muted">
							/ {fmtLimit(data.limits.maxConcurrentExecutions)}
						</span>
					</div>
				</div>
				<div class="rounded-container border border-hairline p-4" data-testid="usage-api-keys">
					<div class="text-meta text-muted">Active API keys</div>
					<div class="mt-1 text-2xl font-semibold">
						{data.usage.apiKeys.toLocaleString()}
						<span class="text-support font-normal text-muted">
							/ {fmtLimit(data.limits.maxApiKeys)}
						</span>
					</div>
				</div>
			</div>
		</section>

		<section class="mt-8" aria-label="Rate limits">
			<SectionHead title="RATE LIMITS" />
			<dl class="mt-2 divide-y divide-row rounded-container border border-hairline text-support">
				<div class="flex items-center justify-between gap-4 px-4 py-3">
					<dt class="text-secondary">API requests</dt>
					<dd class="font-medium">{fmtLimit(data.limits.apiRequestsPerMinute, '/ min')}</dd>
				</div>
				<div class="flex items-center justify-between gap-4 px-4 py-3">
					<dt class="text-secondary">Workflow calls</dt>
					<dd class="font-medium">{fmtLimit(data.limits.workflowCallsPerMinute, '/ min')}</dd>
				</div>
				<div class="flex items-center justify-between gap-4 px-4 py-3">
					<dt class="text-secondary">Compilations</dt>
					<dd class="font-medium">{fmtLimit(data.limits.compilationsPerHour, '/ hour')}</dd>
				</div>
			</dl>
			<p class="mt-3 text-meta text-muted">
				Managed by <span class="mono">{data.managedBy}</span>. Workspace limits are adjusted by your
				platform administrator via <code>runtara-server tenants set</code>.
			</p>
		</section>
	{/if}
</div>
