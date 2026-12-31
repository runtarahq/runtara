<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { beforeNavigate, goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiRequestError, core, onboarding } from '#lib/api/client.js';
	import type {
		Id,
		PendingStart,
		StarterTemplate,
		StartSource,
		Suggestion,
		SuggestionsResponse
	} from '#lib/api/types.js';
	import { effectiveTimeZone, spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import { cronWords } from '#lib/domain/schedule.js';
	import { topics } from '#lib/domain/topics.js';
	import { liveState, useLive } from '#lib/live/use-live.svelte.js';
	import { toolName } from '#lib/setup/copy.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import ScheduleFields from '#lib/items/ScheduleFields.svelte';
	import { validCron } from '#lib/items/starts.js';
	import { defaultLispTemplate } from '#lib/studio/studio.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import StarterTemplatesPicker from './StarterTemplatesPicker.svelte';

	// New workflow (06): where it starts → its address (live) → received.
	let {
		spaceId: initialSpace,
		cut,
		startId: startIdProp = null
	}: { spaceId: Id | null; cut: Id | null; startId?: Id | null } = $props();
	const tree = $derived(spaceTree());
	const first = untrack(() => initialSpace);
	let spaceId = $state<Id>(first && spaceTree().get(first) ? first : spaceTree().top.id);
	let suggestions = $state<SuggestionsResponse | null>(null);
	let templates = $state<StarterTemplate[]>([]);
	let selectedPattern = $state<{
		template: StarterTemplate | null;
		name: string;
		slug: string;
		isBlank: boolean;
	} | null>(null);
	let start = $state<PendingStart | null>(null);
	let busy = $state(false);
	let sampling = $state(false);
	let error = $state<string | null>(null);
	let copied = $state(false);
	let editingSchedule = $state(false);
	let cronInput = $state('');
	let scheduleTimeZone = $state('UTC');
	let scheduleError = $state<string | null>(null);
	let editedScheduleValue = $state<string | null>(null);
	let workflowName = $state('');
	let lastNamedStartId = $state<string | null>(null);
	const canCreateTrigger = $derived(can('trigger:create'));
	let cancelled = false;
	onDestroy(() => {
		cancelled = true;
	});
	// Leaving while a start still listens for its first payload takes it away, unless the
	// person is off to connect its app and comes back (?start= brings it back).
	beforeNavigate((nav) => {
		const s = start;
		if (!s || s.status !== 'listening' || cancelled || !nav.to) return;
		if (nav.to.url.pathname.startsWith('/connect')) return;
		if (nav.to.url.pathname === page.url.pathname) return;
		void core.cancelStart(s.id).catch(() => {});
	});
	setPage({ plain: [{ label: 'New workflow' }] });

	const requestedStartId = $derived(startIdProp ?? page.url.searchParams.get('start'));

	$effect(() => {
		void onboarding
			.suggestions()
			.then((r) => (suggestions = r.data))
			.catch(() => undefined);
	});

	$effect(() => {
		void core
			.templates()
			.then((r) => (templates = r.templates ?? []))
			.catch(() => {
				templates = [];
			});
	});

	$effect(() => {
		const sid = requestedStartId;
		if (!sid || start?.id === sid) return;
		void core.pendingStart(sid).then(
			(r) => {
				start = r.data;
				spaceId = r.data.spaceId;
				error = null;
			},
			(e) => {
				error =
					e instanceof ApiRequestError ? e.message : 'That pending start could not be loaded.';
			}
		);
	});

	const spaceOptions = $derived(
		tree.spaces.filter(
			(s) => s.parentId === null || s.dimensionId === (tree.firstDimension()?.id ?? s.dimensionId)
		)
	);
	const label = (id: Id) => {
		const s = tree.get(id)!;
		return s.parentId === null
			? s.name
			: [...s.path.slice(1).map((p) => p.name), s.name].join(' › ');
	};

	// "Another app" asks which app first: a start is never made for an app nobody picked.
	let pickingApp = $state(false);
	let appTypes = $state<{ id: string; name: string }[] | null>(null);
	let appChoice = $state('');
	function chooseApp() {
		pickingApp = true;
		if (appTypes) return;
		void core
			.connectionTypes()
			.then(
				(r) =>
					(appTypes = r.connectionTypes
						.map((t) => ({ id: t.integrationId, name: t.displayName }))
						.sort((a, b) => a.name.localeCompare(b.name)))
			)
			.catch(() => (appTypes = []));
	}
	function pick(source: StartSource) {
		if (!canCreateTrigger) return;
		if (source === 'app') chooseApp();
		else void issue(source);
	}

	async function issue(source: StartSource, suggestion?: Suggestion, app?: string) {
		busy = true;
		error = null;
		editingSchedule = false;
		scheduleError = null;
		editedScheduleValue = null;
		cron = null;
		try {
			start = (
				await core.issueStart({
					spaceId,
					tags: cut ? [cut] : undefined,
					source,
					name: suggestion?.name,
					app: app ?? suggestion?.app ?? undefined,
					suggestionId: suggestion?.id
				})
			).data;
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The start could not be set up.';
		} finally {
			busy = false;
		}
	}

	// Listening: subscribed to this start only until its first payload arrives.
	const startId = $derived(start?.id ?? '');
	const listening = $derived(start?.status === 'listening');
	const live = useLive<PendingStart>(() => {
		const id = startId;
		return {
			topics: [topics.start(id)],
			active: listening && !!id,
			load: () => core.pendingStart(id),
			apply: (d, e) => (e.type === 'start.received' ? e.data.start : d)
		};
	});
	$effect(() => {
		const s = live.data;
		const cur = untrack(() => start);
		const scheduleVal = untrack(() => editedScheduleValue);
		if (s && s.status === 'received' && cur && s.id === cur.id && cur.status === 'listening') {
			start = scheduleVal ? { ...s, value: scheduleVal } : s;
			error = null;
		}
	});
	$effect(() => {
		if (start?.status === 'received' && lastNamedStartId !== start.id) {
			lastNamedStartId = start.id;
			// A start's own name ("HTTP request start") is no name for a workflow: leave it to
			// the person, with an example.
			workflowName = /\bstart$/i.test(start.name.trim()) ? '' : start.name;
		}
	});

	const connectHref = $derived.by(() => {
		if (!start) return '/connect';
		const appName = start.value.split(' · ')[0];
		const ret = new URL('/new', 'https://runtara.invalid');
		ret.searchParams.set('space', start.spaceId);
		if (cut) ret.searchParams.set('cut', cut);
		ret.searchParams.set('start', start.id);
		const u = new URL('/connect', 'https://runtara.invalid');
		u.searchParams.set('app', appName);
		u.searchParams.set('space', start.spaceId);
		u.searchParams.set('return', `${ret.pathname}${ret.search}`);
		return `${u.pathname}${u.search}`;
	});

	// The schedule as written (cron): what the person edits; the page shows it in words.
	let cron = $state<string | null>(null);

	function openScheduleEdit() {
		if (!start) return;
		const configExpr = start.configuration?.expression?.trim().replace(/\s+/g, ' ') ?? '';
		const [first] = start.value.split(' · ');
		const valueCandidate = first.trim().replace(/\s+/g, ' ');
		cronInput = cron ?? (configExpr || (validCron(valueCandidate) ? valueCandidate : '0 9 * * *'));
		const configTz = start.configuration?.timezone?.trim() || '';
		const isFreshDefaultUtc = !cron && configTz === 'UTC' && configExpr === '0 9 * * *';
		scheduleTimeZone = (!isFreshDefaultUtc && configTz) || effectiveTimeZone() || configTz || 'UTC';
		scheduleError = null;
		editingSchedule = true;
	}

	let savingSchedule = $state(false);
	async function saveSchedule() {
		if (!start || savingSchedule) return;
		const trimmed = cronInput.trim().replace(/\s+/g, ' ');
		if (!validCron(trimmed)) {
			scheduleError = 'Enter a 5- or 6-part cron schedule, e.g. 0 6 * * *.';
			return;
		}
		const timeZone = scheduleTimeZone || effectiveTimeZone() || 'UTC';
		savingSchedule = true;
		try {
			// The start keeps the schedule: what is saved here is what will run.
			await core.updateStart(start.id, {
				configuration: { expression: trimmed, timezone: timeZone }
			});
		} catch (e) {
			scheduleError =
				e instanceof ApiRequestError ? e.message : 'The schedule could not be saved. Try again.';
			return;
		} finally {
			savingSchedule = false;
		}
		cron = trimmed;
		const nextVal = cronWords(trimmed, timeZone) ?? `${trimmed} · ${timeZone}`;
		editedScheduleValue = nextVal;
		start = {
			...start,
			value: nextVal,
			configuration: { expression: trimmed, timezone: timeZone }
		};
		scheduleError = null;
		editingSchedule = false;
	}

	async function sample() {
		if (!start || sampling || busy) return;
		const id = start.id;
		sampling = true;
		error = null;
		try {
			await core.sendSample(id);
			if (cancelled) return;
			const initialDelay = liveState.connection === 'live' ? 600 : 150;
			await new Promise((r) => setTimeout(r, initialDelay));
			let received = false;
			for (let attempt = 0; attempt < 15; attempt++) {
				if (cancelled || !start || start.id !== id || start.status !== 'listening') {
					received = start?.id === id && start?.status === 'received';
					break;
				}
				try {
					const res = await core.pendingStart(id);
					if (cancelled) return;
					if (res.data.status !== 'listening') {
						start = editedScheduleValue ? { ...res.data, value: editedScheduleValue } : res.data;
						received = true;
						break;
					}
				} catch {
					// Continue polling briefly until timeout if transient.
				}
				if (attempt < 14) {
					await new Promise((r) => setTimeout(r, 300));
				}
			}
			if (!cancelled && !received && start?.id === id && start.status === 'listening') {
				error = 'Timed out waiting for the sample event. Check your connection and try again.';
			}
		} catch (e) {
			if (!cancelled) {
				error = e instanceof ApiRequestError ? e.message : 'The sample could not be sent.';
			}
		} finally {
			sampling = false;
		}
	}
	/** The server names the workflow (`/workflows/{id}`); its editor lives at `…/edit`. */
	function editorHref(url: string): string {
		return /^\/workflows\/[^/?#]+$/.test(url) ? `${url}/edit` : url;
	}

	async function save(open: boolean) {
		if (!start || busy) return;
		busy = true;
		error = null;
		try {
			const res = await core.createFromStart(start.id, {
				name: workflowName.trim() || undefined,
				open,
				suggestionId: start.suggestionId ?? undefined
			});
			await goto(
				open && res.data.editorUrl
					? editorHref(res.data.editorUrl)
					: spaceHref(res.data.workflow.spaceId)
			);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The workflow could not be saved.';
			busy = false;
		}
	}
	async function cancel() {
		cancelled = true;
		if (start) await core.cancelStart(start.id).catch(() => {});
		if (history.length > 1) history.back();
		else await goto('/');
	}
	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
		} catch {
			copied = false;
		}
	}
	function openPattern(template: StarterTemplate | null) {
		error = null;
		selectedPattern = {
			template,
			name: template ? template.name : '',
			slug: '',
			isBlank: template === null
		};
	}

	const SLUG_RE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
	const patternSlugTrimmed = $derived(selectedPattern?.slug.trim() ?? '');
	const patternSlugError = $derived(
		patternSlugTrimmed && (patternSlugTrimmed.length > 64 || !SLUG_RE.test(patternSlugTrimmed))
			? 'Use lowercase letters, numbers, and hyphens only (max 64 characters).'
			: null
	);

	async function createFromPattern(e: SubmitEvent) {
		e.preventDefault();
		if (!selectedPattern || busy) return;
		const finalName =
			selectedPattern.name.trim() ||
			(selectedPattern.isBlank ? 'Untitled workflow' : selectedPattern.template!.name);
		if (patternSlugError) return;
		busy = true;
		error = null;
		try {
			const wf = await core.createWorkflow({
				name: finalName,
				description: selectedPattern.template?.description || undefined,
				spaceId,
				tags: cut ? [cut] : undefined,
				slug: patternSlugTrimmed || undefined,
				lispSource: selectedPattern.isBlank
					? defaultLispTemplate(finalName)
					: selectedPattern.template!.lispSource
			});
			await goto(`/workflows/${encodeURIComponent(wf.id)}/edit`);
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'The workflow could not be created.';
			busy = false;
		}
	}

	function onKey(e: KeyboardEvent) {
		if (
			!canCreateTrigger ||
			start ||
			selectedPattern ||
			busy ||
			pickingApp ||
			e.metaKey ||
			e.ctrlKey ||
			e.altKey
		)
			return;
		const tag = (e.target as HTMLElement)?.tagName;
		if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
		if (document.querySelector('dialog[open]')) return;
		const map: Record<string, StartSource> = {
			'1': 'request',
			'2': 'schedule',
			'3': 'email',
			'4': 'app'
		};
		if (map[e.key]) pick(map[e.key]);
	}
	const sources: { key: StartSource; label: string }[] = [
		{ key: 'request', label: 'A request' },
		{ key: 'schedule', label: 'A schedule' },
		{ key: 'email', label: 'An email' },
		{ key: 'app', label: 'Another app' }
	];
	const spaceName = $derived(tree.get(spaceId)?.name ?? '');
</script>

<svelte:window onkeydown={onKey} />

<div
	class="mx-auto max-w-155 px-4 pt-12 pb-16 sm:px-6"
	data-testid="new-workflow-page"
	data-step={!start ? (selectedPattern ? 'pattern' : 'where') : start.status}
>
	{#if !start && selectedPattern}
		<div class="flex items-start justify-between gap-4">
			<div>
				<h1 class="page-heading">
					{selectedPattern.isBlank ? 'Blank callable workflow' : selectedPattern.template!.name}
				</h1>
				<p class="mt-2.5 text-secondary">
					{selectedPattern.isBlank
						? 'Start from a clean Runtara Lisp workflow and add steps in the editor.'
						: selectedPattern.template!.description}
				</p>
			</div>
			<Button
				variant="text"
				onclick={() => {
					selectedPattern = null;
					error = null;
				}}
			>
				Back
			</Button>
		</div>

		<form
			class="mt-6 flex flex-col gap-4"
			onsubmit={createFromPattern}
			data-testid="template-create-form"
		>
			<div class="flex flex-wrap items-center gap-2 text-body">
				<span>Lives in</span>
				<select
					class="h-8 rounded-control border border-hairline bg-white px-2.5 font-semibold"
					bind:value={spaceId}
					data-testid="template-lives-in"
				>
					{#each spaceOptions as s (s.id)}<option value={s.id}>{label(s.id)}</option>{/each}
				</select>
				{#if cut}<span class="text-muted">· tagged {tree.get(cut)?.name}</span>{/if}
			</div>

			<label class="flex flex-col gap-1.5 text-support">
				<span class="font-medium text-ink">Workflow name</span>
				<input
					class="h-9 w-full rounded-control border border-hairline bg-white px-3 text-body focus:border-border-focus"
					bind:value={selectedPattern.name}
					maxlength={100}
					placeholder={selectedPattern.isBlank
						? 'e.g. Route incoming orders'
						: selectedPattern.template!.name}
					data-testid="template-workflow-name"
				/>
			</label>

			<label class="flex flex-col gap-1.5 text-support">
				<span class="font-medium text-ink">
					Agent slug <span class="font-normal text-muted">· optional</span>
				</span>
				<input
					class="h-9 w-full rounded-control border border-hairline bg-white px-3 mono text-body focus:border-border-focus"
					bind:value={selectedPattern.slug}
					maxlength={64}
					placeholder={selectedPattern.template?.id ?? 'e.g. my-agent'}
					aria-invalid={patternSlugError ? 'true' : undefined}
					data-testid="template-workflow-slug"
				/>
				{#if patternSlugError}
					<span class="text-meta text-failed-text" role="alert">{patternSlugError}</span>
				{:else}
					<span class="text-meta text-muted">
						Optional — set a slug to publish as a reusable agent.
					</span>
				{/if}
			</label>

			{#if selectedPattern.template?.id === 'ai-agent' || selectedPattern.template?.category === 'ai-agent'}
				<div
					class="rounded-control bg-tint px-3.5 py-2.5 text-support text-secondary"
					data-testid="ai-agent-onboarding-hint"
				>
					If you enable persistent conversation memory, create a Postgres table named
					<code class="mono text-ink">ai_agent_memory</code> first. You can publish this workflow as a
					reusable agent from Settings once configured.
				</div>
			{/if}

			{#if error}
				<p class="text-support text-failed-text" role="alert">{error}</p>
			{/if}

			<div class="flex items-center gap-2 pt-2">
				<Button
					variant="primary"
					type="submit"
					disabled={busy || !!patternSlugError}
					testid="create-from-template"
				>
					{busy ? 'Creating…' : 'Open in the editor'}
				</Button>
				<Button
					variant="text"
					disabled={busy}
					onclick={() => {
						selectedPattern = null;
						error = null;
					}}
				>
					Cancel
				</Button>
			</div>
		</form>
	{:else if !start}
		<div class="flex items-start justify-between gap-4">
			<div>
				<h1 class="page-heading">New workflow</h1>
				<p class="mt-2.5 text-secondary">
					Start with where the work comes from. You add the steps next, in the editor.
				</p>
			</div>
			<Button variant="text" onclick={cancel}>Cancel</Button>
		</div>
		<label class="mt-6 flex items-center gap-2 text-body">
			<span>Lives in</span>
			<select
				class="h-8 rounded-control border border-hairline bg-white px-2.5 font-semibold"
				bind:value={spaceId}
				data-testid="lives-in"
			>
				{#each spaceOptions as s (s.id)}<option value={s.id}>{label(s.id)}</option>{/each}
			</select>
			{#if cut}<span class="text-muted">· tagged {tree.get(cut)?.name}</span>{/if}
		</label>

		<StarterTemplatesPicker
			{templates}
			suggestions={canCreateTrigger ? (suggestions?.suggestions ?? []) : []}
			{busy}
			onselectTemplate={openPattern}
			onselectSuggestion={(s: Suggestion) => issue(s.source, s)}
		/>

		<h2 class="mt-8 text-micro font-semibold tracking-eyebrow text-muted">OR START FROM</h2>
		<div class="mt-2 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
			{#each sources as s, i (s.key)}
				<button
					type="button"
					class="flex items-center gap-2 rounded-container border border-hairline px-3 py-3 text-left hover:border-border-strong disabled:cursor-not-allowed disabled:opacity-50"
					disabled={busy || !canCreateTrigger}
					onclick={() => pick(s.key)}
					data-testid="source-{s.key}"
				>
					<kbd
						class="inline-flex size-5 items-center justify-center rounded-control border border-hairline mono text-micro text-muted"
					>
						{i + 1}
					</kbd>
					<span class="text-support font-medium">{s.label}</span>
				</button>
			{/each}
		</div>
		{#if !canCreateTrigger}
			<p class="mt-2 text-meta text-muted" data-testid="trigger-create-restricted">
				Your role does not allow adding automatic starts. You can still create a blank workflow or
				start from a pattern above.
			</p>
		{/if}
		{#if pickingApp}
			<form
				class="mt-3 flex flex-wrap items-center gap-2"
				data-testid="app-picker"
				onsubmit={(e) => {
					e.preventDefault();
					if (appChoice) void issue('app', undefined, appChoice);
				}}
			>
				<label class="flex items-center gap-2 text-support">
					<span>Which app?</span>
					<select
						class="h-8 rounded-control border border-hairline bg-white px-2.5"
						bind:value={appChoice}
						data-testid="app-choice"
					>
						<option value="" disabled>{appTypes === null ? 'Loading…' : 'Pick an app'}</option>
						{#each appTypes ?? [] as t (t.id)}<option value={t.name}>{t.name}</option>{/each}
					</select>
				</label>
				<Button variant="primary" type="submit" disabled={!appChoice || busy} testid="app-go">
					Use this app
				</Button>
				<Button variant="text" onclick={() => (pickingApp = false)}>Cancel</Button>
			</form>
		{/if}
		{#if suggestions?.aiTool}
			<p class="mt-6 text-support text-secondary" data-testid="ask-tool">
				Or ask {toolName(suggestions.aiTool)}: “Build a workflow in {spaceName} that …” It appears here
				when it's ready.
			</p>
		{/if}
		{#if error}<p class="mt-4 text-support text-failed-text" role="alert">{error}</p>{/if}
	{:else if start.status === 'listening'}
		<div class="flex items-start justify-between gap-4">
			<h1 class="page-heading">{start.heading}</h1>
			<Button variant="text" onclick={cancel}>Cancel</Button>
		</div>
		<p class="mt-2.5 text-secondary">{start.name} · lives in {label(start.spaceId)}</p>
		<div class="mt-6 flex items-center gap-2">
			<code
				class="min-w-0 flex-1 truncate rounded-control bg-tint px-3 py-2 mono"
				data-testid="start-value"
			>
				{start.value}
			</code>
			{#if start.valueAction === 'copy'}
				<Button onclick={() => copy(start!.value)}>{copied ? 'Copied' : 'Copy'}</Button>
			{:else if start.valueAction === 'edit'}
				<Button onclick={openScheduleEdit} testid="edit-schedule">Edit</Button>
			{:else}
				<Button href={connectHref} testid="connect-app-start">Connect</Button>
			{/if}
		</div>
		{#if editingSchedule}
			<div
				class="mt-3 rounded-container border border-hairline bg-white p-4"
				data-testid="schedule-editor"
			>
				<ScheduleFields
					bind:expression={cronInput}
					bind:timezone={scheduleTimeZone}
					cronTestId="schedule-cron-input"
				/>
				{#if scheduleError}
					<p class="mt-3 text-support text-failed-text" role="alert">{scheduleError}</p>
				{/if}
				<div class="mt-4 flex flex-wrap items-center gap-2">
					<Button
						variant="primary"
						onclick={() => void saveSchedule()}
						disabled={savingSchedule}
						testid="save-schedule"
					>
						Save
					</Button>
					<Button
						variant="text"
						onclick={() => {
							editingSchedule = false;
							scheduleError = null;
						}}
					>
						Cancel
					</Button>
				</div>
			</div>
		{/if}
		<p class="mt-5 flex items-center gap-2 text-support" role="status" data-testid="listening">
			<span class="size-1.75 animate-pulse rounded-full bg-waiting" aria-hidden="true"></span>
			<span class="text-waiting-text">{start.waitingLine}</span>
		</p>
		{#if error}<p class="mt-4 text-support text-failed-text" role="alert">{error}</p>{/if}
		<div class="mt-6">
			<Button onclick={sample} disabled={busy || sampling} testid="send-sample">
				{sampling ? 'Sending sample…' : start.secondaryAction}
			</Button>
		</div>
		<p class="mt-3 text-support text-muted">
			The real event, when it arrives, advances exactly like the sample.
		</p>
	{:else}
		<h1 class="page-heading" data-testid="received">Received</h1>
		<p class="mt-2.5 text-secondary">
			{workflowName.trim() || 'The new workflow'} starts with exactly this data, so you build its steps
			against something real.
		</p>
		<label class="mt-5 flex flex-col gap-1.5 text-support">
			<span class="font-medium">Workflow name</span>
			<input
				class="h-9 w-full rounded-control border border-hairline px-3 text-body focus:border-border-focus"
				bind:value={workflowName}
				maxlength={100}
				placeholder="e.g. Route incoming orders"
				data-testid="workflow-name"
			/>
		</label>
		<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre
			tabindex="0"
			role="region"
			aria-label="The first payload"
			class="mt-6 max-h-90 overflow-auto rounded-container border border-hairline bg-tint p-4 mono"
			data-testid="payload">{JSON.stringify(start.payload, null, 2)}</pre>
		{#if error}<p class="mt-4 text-support text-failed-text" role="alert">{error}</p>{/if}
		<div class="mt-6 flex gap-2">
			<Button variant="primary" onclick={() => save(true)} disabled={busy} testid="open-editor">
				Open in the editor
			</Button>
			<Button variant="text" onclick={() => save(false)} disabled={busy} testid="save-later">
				Save and add steps later
			</Button>
		</div>
	{/if}
</div>
