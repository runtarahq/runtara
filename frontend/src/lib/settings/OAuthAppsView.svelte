<script lang="ts">
	import { management } from '#lib/api/client.js';
	import type { PlatformOAuthAppsResponse } from '#lib/api/types.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import LoadError from '#lib/ui/LoadError.svelte';

	setPage({ plain: [{ label: 'Settings', href: '/settings' }, { label: 'OAuth apps' }] });

	let data = $state<PlatformOAuthAppsResponse | null>(null);
	let loadError = $state(false);

	function load() {
		loadError = false;
		management.platformOAuthApps().then(
			(res) => (data = res),
			() => (loadError = true)
		);
	}
	load();
</script>

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="settings-oauth">
	<h1 class="page-heading">OAuth apps</h1>
	<p class="mt-2 text-secondary">
		Platform OAuth applications available when team members connect external apps.
	</p>

	{#if loadError}
		<LoadError what="OAuth apps" onretry={load} />
	{:else if data}
		<section class="mt-8" aria-label="Configured OAuth apps">
			<SectionHead title="CONFIGURED APPS · {data.apps.length}" />
			{#if data.apps.length === 0}
				<p
					class="mt-2 rounded-container border border-hairline px-4 py-4 text-support text-secondary"
					data-testid="oauth-apps-empty"
				>
					No platform OAuth apps are configured for this workspace yet. Team members can still use
					API tokens or enter their own OAuth credentials when adding a connection.
				</p>
			{:else}
				<ul class="mt-2 divide-y divide-row rounded-container border border-hairline">
					{#each data.apps as app (app.id)}
						<li class="flex flex-col gap-1 px-4 py-3 text-support" data-testid="oauth-app-row">
							<div class="flex flex-wrap items-center justify-between gap-2">
								<span class="font-medium">{app.displayName}</span>
								<span class="mono text-meta text-muted">{app.integrationId}</span>
							</div>
							{#if app.scopes}
								<div class="text-meta text-muted">
									Scopes: <span class="mono">{app.scopes}</span>
								</div>
							{/if}
							{#if app.requiredScopes?.trim()}
								<div class="text-meta text-muted" data-testid="oauth-app-required-scopes">
									Required scopes: <span class="mono">{app.requiredScopes}</span>
								</div>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="mt-8" aria-label="Managing OAuth apps">
			<SectionHead title="HOW TO ADD OR ROTATE AN OAUTH APP" />
			<div class="mt-2 rounded-container border border-hairline p-4 text-support text-secondary">
				<p>
					OAuth client secrets are sealed on entry and never exposed over the web API. A server
					administrator registers or updates a platform OAuth app directly on the host:
				</p>
				<pre
					class="mt-3 overflow-x-auto rounded-control bg-tint px-3 py-2 mono text-meta">runtara-server oauth-apps put &lt;integration-id&gt; --client-id &lt;id&gt; --client-secret-stdin</pre>
				<p class="mt-2 text-meta text-muted">
					Managed by <span class="mono">{data.managedBy}</span>.
				</p>
			</div>
		</section>
	{/if}
</div>
