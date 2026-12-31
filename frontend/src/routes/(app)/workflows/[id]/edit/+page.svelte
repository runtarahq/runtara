<script lang="ts">
	import { untrack } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import { createStudioStore, LispStudioState } from '#lib/studio/studio.svelte.js';
	import StudioPhoneView from '#lib/studio/StudioPhoneView.svelte';
	import StudioWorkspace from '#lib/studio/StudioWorkspace.svelte';
	import type { FlowNode } from '#lib/studio/types.js';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';

	const store = createStudioStore(new LispStudioState());
	const id = $derived(page.params.id ?? '');
	const runParam = $derived(page.url.searchParams.get('run'));
	const stepParam = $derived(page.url.searchParams.get('step'));
	// ?step= names a step by its id, its runtime id, or (from a question) its action key.
	function isStep(n: FlowNode, requested: string): boolean {
		if (n.id === requested || n.runtimeStepId === requested) return true;
		if (n.detail.kind !== 'waitForSignal' || !n.detail.actionKey) return false;
		return n.detail.actionKey.replace(/^"|"$/g, '') === requested;
	}
	const readonly = $derived(!can('workflow:update'));
	// Below 768px editing does not fit: a phone reads the steps and runs instead (audit 10).
	const narrow = new MediaQuery('max-width: 767px');

	let loading = $state(true);
	let notFound = $state(false);
	let loadError = $state(false);
	let loadSeq = 0;
	let lastAppliedStepKey: string | null = null;

	function updateBreadcrumb() {
		// The workflow's page, then the editor (audit P0: the page comes first).
		const crumbs = [
			{ label: store.workflowName || 'Workflow', href: `/workflows/${encodeURIComponent(id)}` },
			{ label: 'Edit' }
		];
		const tree = spaceTree();
		if (store.spaceId && tree.get(store.spaceId)) {
			setPage({ scope: { spaceId: store.spaceId }, extra: crumbs });
		} else {
			setPage({ plain: crumbs });
		}
	}

	/**
	 * The workflow detail does not carry the workflow's space (its summary does): read it from
	 * the overview so the breadcrumb is scoped. Best effort; the breadcrumb stays plain without it.
	 */
	async function resolveSpace(targetId: string, seq: number) {
		const overview = await core.workflowOverview(targetId).catch(() => null);
		const spaceId = overview?.data.workflow.spaceId;
		if (spaceId && seq === loadSeq && store.workflowId === targetId && !store.spaceId) {
			store.spaceId = spaceId;
		}
	}

	async function loadWorkflow(targetId = id) {
		const seq = ++loadSeq;
		loading = true;
		notFound = false;
		loadError = false;
		lastAppliedStepKey = null;

		if (!targetId) {
			notFound = true;
			loading = false;
			setPage({ plain: [{ label: 'Workflow not found' }] });
			return;
		}

		try {
			await store.load(targetId, { live: readonly });
			if (seq !== loadSeq) return;
			if (!store.spaceId) void resolveSpace(targetId, seq);

			const requestedStep = untrack(() => stepParam);
			if (requestedStep && store.flowGraph) {
				const matched = store.flowGraph.nodes.find((n) => isStep(n, requestedStep));
				if (matched) {
					lastAppliedStepKey = `${targetId}:${requestedStep}`;
					store.selectedNodeId = matched.id;
				}
			}

			updateBreadcrumb();
		} catch (err) {
			if (seq !== loadSeq) return;
			if (err instanceof ApiRequestError && err.status === 404) {
				notFound = true;
				setPage({ plain: [{ label: 'Workflow not found' }] });
			} else {
				loadError = true;
			}
		} finally {
			if (seq === loadSeq) {
				loading = false;
			}
		}
	}

	$effect(() => {
		const targetId = id;
		void loadWorkflow(targetId);
	});

	$effect(() => {
		if (!loading && !notFound && !loadError && store.workflowId === id) {
			updateBreadcrumb();
		}
	});

	$effect(() => {
		const currentId = id;
		const requested = stepParam;
		const graph = store.flowGraph;
		if (!requested) {
			lastAppliedStepKey = null;
			return;
		}
		if (loading || !graph || store.workflowId !== currentId) return;
		const key = `${currentId}:${requested}`;
		if (lastAppliedStepKey === key) return;
		const matched = graph.nodes.find((n) => isStep(n, requested));
		if (matched) {
			lastAppliedStepKey = key;
			untrack(() => {
				store.selectedNodeId = matched.id;
			});
		}
	});

	function handleExitRun() {
		if (page.url.searchParams.has('run')) {
			const next = new URL(page.url.href);
			next.searchParams.delete('run');
			void goto(`${next.pathname}${next.search}`, {
				replaceState: true
			});
		}
	}

	function handleSelectRun(runId: string) {
		if (page.url.searchParams.get('run') === runId) return;
		const next = new URL(page.url.href);
		next.searchParams.set('run', runId);
		void goto(`${next.pathname}${next.search}`, { replaceState: true });
	}

	function handleWindowKeydown(e: KeyboardEvent) {
		if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
			if (loading || notFound || loadError || readonly || narrow.current) return;
			e.preventDefault();
			// The draft saves itself; Cmd/Ctrl+S saves it now instead of after the pause.
			void store.saveNow();
		}
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if loading}
	<div aria-busy="true" class="mx-auto max-w-section px-6 py-10" data-testid="studio-loading">
		<p class="text-body text-muted">Loading workflow studio…</p>
	</div>
{:else if notFound}
	<div class="mx-auto max-w-140 px-6 py-14" data-testid="studio-not-found">
		<h1 class="page-heading text-ink">Workflow not found</h1>
		<p class="mt-2 text-body text-secondary">This workflow may have been removed or moved.</p>
		<div class="mt-5">
			<Button href="/">Back to overview</Button>
		</div>
	</div>
{:else if loadError}
	<div class="mx-auto max-w-180 px-6 py-10">
		<LoadError what="This workflow" onretry={() => void loadWorkflow(id)} />
	</div>
{:else if narrow.current}
	{#key id}
		<StudioPhoneView {store} />
	{/key}
{:else}
	{#key id}
		<div class="flex h-editor-shell min-h-135 flex-col overflow-hidden bg-white">
			<StudioWorkspace
				{store}
				{readonly}
				runId={runParam}
				onExitRun={handleExitRun}
				onSelectRun={handleSelectRun}
			/>
		</div>
	{/key}
{/if}
