<script lang="ts">
	import RuntaraLogo from '#lib/ui/RuntaraLogo.svelte';
	import { goto } from '$app/navigation';
	import { tick } from 'svelte';
	import { ApiRequestError, core, management, onboarding } from '#lib/api/client.js';
	import type {
		AiTool,
		AiToolState,
		HelpArea,
		MemberRole,
		OrganisationSuggestion,
		Invitation,
		SetupPage,
		Structure
	} from '#lib/api/types.js';
	import { app, hasTree, reloadSpaces, spaceTree } from '#lib/app/app.svelte.js';
	import { session, sessionConfig } from '#lib/app/session.svelte.js';
	import { topics } from '#lib/domain/topics.js';
	import { useLive } from '#lib/live/use-live.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import {
		AREAS,
		INVITE_ROLES,
		STAGES,
		STRUCTURES,
		TOOLS,
		connectHow,
		inviteInitials,
		parseInviteTokens,
		roleName,
		toolName
	} from './copy.js';
	import Tile from './Tile.svelte';

	// Setup (04): goals, company, structure and spaces, team, AI tools. Page 2 (what every workflow
	// gets) was dropped: a setup saved on it opens on the company page.
	let { startPage, back }: { startPage: SetupPage | null; back: string | null } = $props();

	const setup = app.setup!;
	const initialPage = (() => startPage)();
	let page = $state<SetupPage>(((p) => (p === 2 ? 3 : p))(initialPage ?? setup.page));
	let areas = $state<HelpArea[]>([...setup.areas]);
	let somethingElse = $state(setup.somethingElse);
	let companyName = $state(setup.company?.name ?? '');
	let companyDescription = $state(setup.company?.description ?? '');
	let structure = $state<Structure | null>(setup.structure);
	let suggestion = $state<OrganisationSuggestion | null>(null);
	// The example is built from what is on the page now, so it never names a value
	// that was removed or renamed.
	const crossNote = $derived.by(() => {
		if (!suggestion) return null;
		const [a, b] = suggestion.dimensions;
		if (!b) {
			const n = suggestion.note;
			return n ? `${n.charAt(0).toUpperCase()}${n.slice(1)}.`.replace(/\.\.$/, '.') : null;
		}
		const x = a?.values[0];
		const y = b.values[0];
		return x && y ? `You can look at ${x} in ${y}, or all of ${y}.` : null;
	});
	let adding = $state<Record<string, string>>({});
	// The workspace's open invitations: each is sent at once, as Your team sends them.
	let invitations = $state<Invitation[]>([]);
	let peopleInvitationsSupported = $state<boolean | null>(null);
	let peopleAuthMode = $state<string | null>(null);
	const isLocalAuth = $derived(
		peopleAuthMode === 'local' ||
			session.me?.auth_provider === 'local' ||
			sessionConfig()?.authMode === 'local' ||
			session.me?.user_id === 'local'
	);
	const invitationsSupported = $derived(
		peopleInvitationsSupported ?? session.me?.invitations_supported ?? !isLocalAuth
	);
	let invitationsLoaded = false;
	$effect(() => {
		if (page !== 6 || invitationsLoaded) return;
		invitationsLoaded = true;
		void management.people().then(
			(p) => {
				if (typeof p.invitationsSupported === 'boolean') {
					peopleInvitationsSupported = p.invitationsSupported;
				}
				if (typeof p.authMode === 'string') {
					peopleAuthMode = p.authMode;
				}
				invitations = [
					...invitations.filter((i) => i.link),
					...p.invitations.filter((o) => !invitations.some((i) => i.id === o.id))
				];
			},
			() => {}
		);
	});
	let inviteEmails = $state('');
	let inviteRole = $state<MemberRole>('member');
	let inviteSpaceId = $state<string>('');
	let inviteErrors = $state<string[]>([]);
	let error = $state<string | null>(null);
	let busy = $state(false);
	let tool = $state<AiToolState | null>(null);
	let copied = $state(false);

	let headingEl = $state<HTMLHeadingElement | null>(null);
	let structureButtons = $state<(HTMLButtonElement | undefined)[]>([]);
	let toolButtons = $state<(HTMLButtonElement | undefined)[]>([]);

	function go(p: SetupPage, persist = true) {
		page = p;
		error = null;
		window.scrollTo(0, 0);
		if (persist && !setup.finished) {
			void onboarding
				.patchSetup({ page: p })
				.then((r) => {
					app.setup = r.data;
				})
				.catch(() => {});
		}
		void tick().then(() => headingEl?.focus({ preventScroll: true }));
	}

	// ---------------------------------------------------------------- page 1
	function toggle(a: HelpArea) {
		areas = areas.includes(a) ? areas.filter((x) => x !== a) : [...areas, a];
	}
	async function next1() {
		busy = true;
		error = null;
		try {
			const res = await onboarding.patchSetup({
				areas,
				somethingElse: areas.includes('other') ? somethingElse : ''
			});
			app.setup = res.data;
			go(3);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'Your choices could not be saved.';
		} finally {
			busy = false;
		}
	}

	// ---------------------------------------------------------------- page 3
	async function next3() {
		const trimmedName = companyName.trim();
		if (!trimmedName || busy) return;
		busy = true;
		error = null;
		try {
			const res = await onboarding.patchSetup({
				page: 4,
				company: { name: trimmedName, description: companyDescription.trim() }
			});
			app.setup = res.data;
			if (app.workspace) {
				app.workspace = {
					...app.workspace,
					name: res.data.company.name,
					description: res.data.company.description
				};
			}
			await reloadSpaces();
			go(4, false);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'Your company details could not be saved.';
		} finally {
			busy = false;
		}
	}

	// ---------------------------------------------------------------- page 4
	// Choosing a row only chooses it; Next makes it so. Once the workspace has dimensions its
	// structure is set, and step 5 adds to the spaces it has.
	const organised = $derived(hasTree() && spaceTree().dimensions.length > 0);
	const activeStructureIndex = $derived(
		Math.max(
			0,
			STRUCTURES.findIndex((s) => s.key === structure)
		)
	);
	function choose(s: Structure) {
		if (organised || busy) return;
		structure = s;
		error = null;
	}
	async function next4() {
		const s = structure;
		if (!s || busy) return;
		if (organised) {
			go(5);
			return;
		}
		error = null;
		busy = true;
		try {
			await onboarding.patchSetup({ structure: s });
			if (s === 'clean') {
				await onboarding.createOrganisation({ structure: 'clean', dimensions: [] });
				await reloadSpaces();
				go(6);
				return;
			}
			if (suggestion?.structure !== s) suggestion = (await onboarding.suggestion(s)).data;
			go(5);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The spaces could not be prepared.';
		} finally {
			busy = false;
		}
	}
	function onStructureKeyDown(e: KeyboardEvent, index: number) {
		let next: number | null = null;
		if (e.key === 'ArrowDown' || e.key === 'ArrowRight') next = (index + 1) % STRUCTURES.length;
		else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft')
			next = (index - 1 + STRUCTURES.length) % STRUCTURES.length;
		else if (e.key === 'Home') next = 0;
		else if (e.key === 'End') next = STRUCTURES.length - 1;
		if (next === null) return;
		e.preventDefault();
		choose(STRUCTURES[next].key);
		structureButtons[next]?.focus();
	}
	function onKey(e: KeyboardEvent) {
		if (page !== 4 || busy || e.metaKey || e.ctrlKey || e.altKey) return;
		const tag = (e.target as HTMLElement)?.tagName;
		if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
		const i = Number(e.key);
		if (i >= 1 && i <= STRUCTURES.length) {
			choose(STRUCTURES[i - 1].key);
			structureButtons[i - 1]?.focus();
		}
	}

	// ---------------------------------------------------------------- page 5
	let suggestionRetry = $state(0);
	$effect(() => {
		void suggestionRetry;
		if (page === 5 && !organised && !suggestion && structure && structure !== 'clean')
			void onboarding
				.suggestion(structure)
				.then((r) => {
					suggestion = r.data;
					error = null;
				})
				.catch(() => {
					error = 'Suggestions could not be loaded right now.';
				});
	});
	function remove(dim: number, value: string) {
		if (!suggestion) return;
		suggestion.dimensions[dim].values = suggestion.dimensions[dim].values.filter(
			(v) => v !== value
		);
	}
	function add(dim: number) {
		if (!suggestion) return;
		const key = suggestion.dimensions[dim].key;
		const v = (adding[key] ?? '').trim();
		if (!v) return;
		const values = suggestion.dimensions[dim].values;
		if (values.some((x) => x.toLowerCase() === v.toLowerCase())) {
			error = `${values.find((x) => x.toLowerCase() === v.toLowerCase())} is already here.`;
			return;
		}
		values.push(v);
		adding[key] = '';
		error = null;
	}
	// Once the spaces exist, step 5 shows them and creates only what is added here.
	const existing = $derived(
		organised
			? spaceTree()
					.dimensions.slice()
					.sort((a, b) => a.position - b.position)
					.map((d) => ({
						id: d.id,
						// Use the dimension's own plural name ("Teams", "Countries", "Regions").
						label: d.name || `${d.noun.charAt(0).toUpperCase()}${d.noun.slice(1)}s`,
						values: spaceTree()
							.spaces.filter((x) => x.dimensionId === d.id && x.parentId === spaceTree().top.id)
							.map((x) => x.name)
					}))
			: []
	);
	let added = $state<Record<string, string[]>>({});
	const addedCount = $derived(Object.values(added).reduce((n, v) => n + v.length, 0));
	function addExisting(dimId: string) {
		const v = (adding[dimId] ?? '').trim();
		if (!v) return;
		const d = existing.find((x) => x.id === dimId);
		const all = [...(d?.values ?? []), ...(added[dimId] ?? [])];
		const same = all.find((x) => x.toLowerCase() === v.toLowerCase());
		if (same) {
			error = `${same} is already here.`;
			return;
		}
		added[dimId] = [...(added[dimId] ?? []), v];
		adding[dimId] = '';
		error = null;
	}
	function removeAdded(dimId: string, v: string) {
		added[dimId] = (added[dimId] ?? []).filter((x) => x !== v);
	}
	async function saveAdded() {
		if (busy) return;
		if (addedCount === 0) {
			go(6);
			return;
		}
		busy = true;
		error = null;
		try {
			for (const [dimensionId, names] of Object.entries(added)) {
				for (const name of names) {
					await core.createSpace({ name, parentId: spaceTree().top.id, dimensionId });
					added[dimensionId] = (added[dimensionId] ?? []).filter((x) => x !== name);
				}
			}
			await reloadSpaces();
			go(6);
		} catch (e) {
			await reloadSpaces();
			error = e instanceof ApiRequestError ? e.message : 'The spaces could not be added.';
		} finally {
			busy = false;
		}
	}

	async function looksRight() {
		if (!suggestion) return;
		busy = true;
		error = null;
		try {
			await onboarding.createOrganisation({
				structure: suggestion.structure,
				dimensions: suggestion.dimensions.map(({ key, name, noun, noneLabel, values }) => ({
					key,
					name,
					noun,
					noneLabel,
					values
				}))
			});
			await reloadSpaces();
			go(6);
		} catch (e) {
			if (e instanceof ApiRequestError && e.code === 'already_organised') {
				// Set up meanwhile (another tab, another owner): show what exists, keep nothing quiet.
				await reloadSpaces();
				error = 'These spaces were already set up. Add to them here.';
			} else error = e instanceof ApiRequestError ? e.message : 'The spaces could not be created.';
		} finally {
			busy = false;
		}
	}

	// ---------------------------------------------------------------- page 6
	const availableSpaces = $derived(
		hasTree() ? spaceTree().spaces.filter((s) => s.parentId !== null) : []
	);
	const showWorksIn = $derived(structure !== 'clean' && availableSpaces.length > 0);
	const parsedEmails = $derived(parseInviteTokens(inviteEmails));

	async function addInvites() {
		if (parsedEmails.length === 0 || busy) return;
		const spaceId = showWorksIn && inviteSpaceId ? inviteSpaceId : null;
		busy = true;
		error = null;
		try {
			const r = await management.invite({ emails: parsedEmails, role: inviteRole, spaceId });
			invitations = [...r.invitations, ...invitations];
			inviteErrors = r.skipped.map((s) =>
				s.reason === 'member'
					? `${s.email} is already in.`
					: s.reason === 'invited'
						? `${s.email} is already invited.`
						: `${s.email} is not an email address.`
			);
			inviteEmails = r.skipped.map((s) => s.email).join(', ');
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The invitations could not be sent.';
		} finally {
			busy = false;
		}
	}

	async function removeInvite(invitation: Invitation) {
		if (busy) return;
		busy = true;
		error = null;
		try {
			await management.revokeInvitation(invitation.id);
			invitations = invitations.filter((inv) => inv.id !== invitation.id);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The invitation could not be withdrawn.';
		} finally {
			busy = false;
		}
	}

	const allowedInviteRoles = $derived(
		session.me === null || session.me.role === 'owner'
			? INVITE_ROLES
			: INVITE_ROLES.filter((r) => r.id !== 'owner')
	);

	let copiedInvite = $state<string | null>(null);
	async function copyInvite(invitation: Invitation) {
		if (!invitation.link || !navigator.clipboard?.writeText) {
			error = 'Could not copy automatically. Select and copy the link instead.';
			return;
		}
		try {
			await navigator.clipboard.writeText(invitation.link);
			copiedInvite = invitation.id;
		} catch {
			error = 'Could not copy automatically. Select and copy the link instead.';
		}
	}
	// A link is shown once. Renewing issues a fresh link atomically for the same invitation.
	async function newInviteLink(invitation: Invitation) {
		if (busy) return;
		busy = true;
		error = null;
		try {
			const next = await management.renewInvitation(invitation.id);
			invitations = [next, ...invitations.filter((i) => i.id !== invitation.id)];
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'A new link could not be made.';
		} finally {
			busy = false;
		}
	}
	// Links that were made here and not emailed: the only copy is on this page.
	const unsent = $derived(invitations.filter((i) => i.link && !i.emailed).length);

	function later6() {
		if (!busy) go(7);
	}

	function inviteSpaceLabel(spaceId: string | null): string {
		if (!spaceId || !hasTree()) return 'Whole company';
		return spaceTree().get(spaceId)?.name ?? 'Whole company';
	}

	// ---------------------------------------------------------------- page 7
	$effect(() => {
		if (page === 7 && !tool)
			void onboarding
				.aiTool()
				.then((r) => {
					tool = r.data;
				})
				.catch(() => {});
	});
	// Subscribed only while waiting for the tool's first request.
	const waitingForTool = $derived(page === 7 && tool?.status === 'waiting');
	const toolLive = useLive<AiToolState>(() => ({
		topics: [topics.aiTool()],
		active: waitingForTool,
		load: () => onboarding.aiTool(),
		apply: (d, e) => (e.type === 'onboarding.ai_tool.connected' ? e.data.state : d)
	}));
	$effect(() => {
		const t = toolLive.data;
		if (t && t.tool === tool?.tool && t.status !== tool?.status) tool = t;
	});
	const pickedTool = $derived(tool?.tool ?? null);
	const activeToolIndex = $derived(
		Math.max(
			0,
			TOOLS.findIndex((t) => t.key === pickedTool)
		)
	);
	async function chooseTool(t: AiTool) {
		error = null;
		try {
			tool = (await onboarding.setAiTool(t)).data;
			copied = false;
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'That AI tool could not be selected.';
		}
	}
	function onToolKeyDown(e: KeyboardEvent, index: number) {
		let next: number | null = null;
		if (e.key === 'ArrowRight' || e.key === 'ArrowDown') next = (index + 1) % TOOLS.length;
		else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp')
			next = (index - 1 + TOOLS.length) % TOOLS.length;
		else if (e.key === 'Home') next = 0;
		else if (e.key === 'End') next = TOOLS.length - 1;
		if (next === null) return;
		e.preventDefault();
		void chooseTool(TOOLS[next].key);
		toolButtons[next]?.focus();
	}
	const isLocalMcpAddress = $derived.by(() => {
		const addr = tool?.mcpAddress;
		if (!addr) return false;
		try {
			const host = new URL(addr).hostname.toLowerCase();
			return host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '0.0.0.0';
		} catch {
			return false;
		}
	});
	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
		} catch {
			copied = false;
		}
	}
	async function skipSetup() {
		if (busy) return;
		busy = true;
		error = null;
		try {
			app.setup = (await onboarding.skipSetup()).data;
			await reloadSpaces();
			await goto(back ?? '/');
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'Setup could not be skipped.';
		} finally {
			busy = false;
		}
	}

	async function finish() {
		busy = true;
		error = null;
		try {
			if (!setup.finished) {
				app.setup = (await onboarding.finishSetup()).data;
			}
			await reloadSpaces();
			await goto(back ?? '/');
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'Setup could not be finished.';
		} finally {
			busy = false;
		}
	}

	const stage = $derived(
		Math.max(
			0,
			STAGES.findIndex((s) => s.pages.includes(page))
		)
	);
</script>

<svelte:window onkeydown={onKey} />
<svelte:head>
	<title>{STAGES[stage]?.label ?? 'Setup'} · Runtara</title>
</svelte:head>

<div class="min-h-screen bg-white">
	<header class="flex h-13 items-center justify-between gap-3 px-3 sm:px-5">
		<RuntaraLogo size={22} />
		<!-- Reopened for one step (from Settings or Getting started), setup is not "in progress". -->
		{#if !back}<div
				class="flex min-w-0 flex-1 justify-center gap-1.5 sm:flex-none"
				role="progressbar"
				aria-label="Setup"
				aria-valuemin={1}
				aria-valuemax={STAGES.length}
				aria-valuenow={stage + 1}
				aria-valuetext="{STAGES[stage].label}, {stage + 1} of {STAGES.length}"
			>
				{#each STAGES as s, i (s.label)}
					<div
						class="flex min-w-0 flex-1 flex-col gap-1.5 sm:w-24 sm:flex-none"
						data-testid="setup-stage"
					>
						<span class="h-1 rounded-full {i <= stage ? 'bg-ink' : 'bg-row'}"></span>
						<span
							class="truncate text-support {i === stage
								? 'font-semibold text-ink'
								: 'text-muted'} max-sm:sr-only"
						>
							{s.label}
						</span>
					</div>
				{/each}
			</div>{/if}
		{#if !back && !setup.finished && !setup.skipped}
			<Button
				size="md"
				variant="text"
				onclick={() => void skipSetup()}
				disabled={busy}
				testid="setup-skip"
			>
				Skip for now
			</Button>
		{:else}
			<span class="size-5.5 shrink-0"></span>
		{/if}
	</header>

	<main class="mx-auto max-w-205 px-6 pt-16 pb-12" data-testid="setup-page" data-page={page}>
		{#if page === 1}
			<p class="text-body font-medium text-muted" data-testid="setup-intro">
				Runtara automates repeatable business workflows and routes exceptions to your team for
				approval.
			</p>
			<h1
				bind:this={headingEl}
				tabindex="-1"
				class="mt-2 flex min-h-two-lines items-end setup-heading"
			>
				What should Runtara help with?
			</h1>
			<p class="mt-3 text-intro text-secondary">Pick any. You'll see starters for these first.</p>
			<div class="mt-8 grid grid-cols-1 gap-2 sm:grid-cols-2">
				{#each AREAS as a (a.key)}
					<Tile
						icon={a.icon}
						name={a.name}
						line={a.line}
						row
						selectable
						selected={areas.includes(a.key)}
						onclick={() => toggle(a.key)}
						testid="area-{a.key}"
					/>
				{/each}
			</div>
			{#if areas.includes('other')}
				<label class="mt-5 flex flex-col gap-1.5">
					<span class="text-body font-medium">What should Runtara take care of?</span>
					<input
						class="h-11 rounded-container border border-hairline px-3 focus:border-border-focus"
						placeholder="e.g. Chase customers who haven't paid after 30 days"
						bind:value={somethingElse}
						data-testid="something-else"
					/>
				</label>
			{/if}
			{#if error}<p class="mt-4 text-support text-failed-text" role="alert">{error}</p>{/if}
			{@render actions(() => void next1(), 'Next', false, busy)}
		{:else if page === 3}
			<h1 bind:this={headingEl} tabindex="-1" class="flex min-h-two-lines items-end setup-heading">
				Tell us about your company.
			</h1>
			<p class="mt-3 text-intro text-secondary">
				Your workspace takes its name, and everyone in it can read what you do.
			</p>
			<form
				class="mt-8 flex flex-col gap-5"
				onsubmit={(e) => {
					e.preventDefault();
					void next3();
				}}
			>
				<label class="flex flex-col gap-1.5">
					<span class="text-body font-medium">Company name</span>
					<input
						class="h-11 rounded-container border border-hairline px-3 focus:border-border-focus"
						maxlength={60}
						placeholder="e.g. Acme"
						bind:value={companyName}
						data-testid="company-name"
					/>
					<span class="text-body text-muted">
						Everyone in the workspace sees it. Change it later in Settings.
					</span>
				</label>
				<label class="flex flex-col gap-1.5">
					<span class="text-body font-medium">
						What does {companyName.trim() || 'your company'} do?
					</span>
					<textarea
						rows={3}
						class="rounded-container border border-hairline px-3.5 py-2.5 focus:border-border-focus"
						placeholder="e.g. We sell outdoor gear online and in 12 stores across Germany and Austria."
						bind:value={companyDescription}
						data-testid="company-description"></textarea>
					<span class="text-body text-muted">One or two sentences is plenty.</span>
				</label>
				{#if error}<p class="text-body text-failed-text" role="alert">{error}</p>{/if}
				<div class="sticky bottom-0 -mx-6 mt-3 flex items-center gap-2 bg-white px-6 py-4">
					<Button
						size="lg"
						variant="primary"
						type="submit"
						disabled={!companyName.trim() || busy}
						testid="setup-primary"
					>
						{companyName.trim() ? 'Next' : 'Name your company'}
					</Button>
					<Button size="lg" variant="text" onclick={() => go(1)} testid="setup-back">Back</Button>
				</div>
			</form>
		{:else if page === 4}
			<h1 bind:this={headingEl} tabindex="-1" class="flex min-h-two-lines items-end setup-heading">
				How is your work organised?
			</h1>
			<p class="mt-3 text-intro text-secondary">
				We'll set up spaces to match. Everyone sees the whole company; spaces keep each team's work
				together.
			</p>
			<div
				class="mt-8 flex flex-col gap-2"
				role="radiogroup"
				aria-label="How is your work organised?"
			>
				{#each STRUCTURES as s, i (s.key)}
					<button
						bind:this={structureButtons[i]}
						type="button"
						role="radio"
						aria-checked={structure === s.key}
						tabindex={i === activeStructureIndex ? 0 : -1}
						disabled={busy || (organised && structure !== s.key)}
						class="flex w-full items-start gap-3.5 rounded-container border-tile px-5 py-4 text-left disabled:opacity-50 sm:items-center {structure ===
						s.key
							? 'border-brand bg-selected'
							: 'border-hairline hover:border-border-strong'}"
						onclick={() => choose(s.key)}
						onkeydown={(e) => onStructureKeyDown(e, i)}
						data-testid="structure-{s.key}"
					>
						<span
							class="mt-1 inline-flex size-4.5 shrink-0 items-center justify-center rounded-full border-tile sm:mt-0 {structure ===
							s.key
								? 'border-brand'
								: 'border-border-strong'}"
							aria-hidden="true"
						>
							{#if structure === s.key}<span class="size-2.5 rounded-full bg-brand"></span>{/if}
						</span>
						<!-- One column for names, one for examples; on a phone the example sits under its name. -->
						<span class="flex min-w-0 flex-1 flex-col gap-0.5 sm:flex-row sm:gap-3">
							<span class="text-comfort font-semibold sm:w-56 sm:shrink-0">{s.name}</span>
							<span class="min-w-0 flex-1 text-body text-muted">{s.line}</span>
						</span>
					</button>
				{/each}
			</div>
			{#if organised}<p class="mt-3 text-body text-secondary" data-testid="structure-set">
					Your spaces are set up this way. Add more in the next step, or later from any space.
				</p>{/if}
			{#if error}<p class="mt-3 text-body text-failed-text" role="alert">{error}</p>{/if}
			{@render actions(
				() => void next4(),
				structure ? 'Next' : 'Choose one',
				true,
				!structure || busy
			)}
		{:else if page === 5}
			<h1 bind:this={headingEl} tabindex="-1" class="flex min-h-two-lines items-end setup-heading">
				{organised ? 'Your spaces.' : "Here's a starting point."}
			</h1>
			<p class="mt-3 text-intro text-secondary">
				{organised
					? 'These exist already. What you add here is created; rename or remove them later from any space.'
					: 'Rename, nest or remove anything later. Spaces can sit inside each other.'}
			</p>
			{#if organised}
				<div class="mt-8 flex flex-col gap-5" data-testid="existing-spaces">
					{#each existing as d (d.id)}
						<div>
							<div class="text-body font-medium text-secondary">{d.label}</div>
							<div class="mt-2 flex flex-wrap gap-2">
								{#each d.values as v (v)}
									<span
										class="inline-flex h-10 items-center rounded-full border border-hairline px-3 text-body"
										data-testid="chip"
									>
										{v}
									</span>
								{/each}
								{#each added[d.id] ?? [] as v (v)}
									<span
										class="inline-flex h-10 items-center gap-1 rounded-full border border-brand bg-selected pr-1.5 pl-3 text-body"
										data-testid="chip-new"
									>
										{v}
										<button
											type="button"
											class="inline-flex size-6 items-center justify-center rounded-full text-muted hover:text-ink"
											aria-label="Remove {v}"
											onclick={() => removeAdded(d.id, v)}
										>
											<span aria-hidden="true">×</span>
										</button>
									</span>
								{/each}
								<form
									class="inline-flex"
									onsubmit={(e) => {
										e.preventDefault();
										addExisting(d.id);
									}}
								>
									<input
										class="h-10 w-36 rounded-full border border-dashed border-border-strong px-3 text-body placeholder:text-secondary focus:border-border-focus"
										placeholder="+ Add"
										aria-label="Add to {d.label}"
										bind:value={adding[d.id]}
										data-testid="add-existing"
									/>
								</form>
							</div>
						</div>
					{/each}
				</div>
				{#if error}<p class="mt-3 text-body text-failed-text" role="alert">{error}</p>{/if}
			{:else if suggestion}
				<div class="mt-8 flex flex-col gap-5">
					{#each suggestion.dimensions as d, di (d.key)}
						<div data-testid="dimension-{d.key}">
							<div class="text-body font-medium text-secondary">{d.label}</div>
							<div class="mt-2 flex flex-wrap gap-2">
								{#each d.values as v (v)}
									<span
										class="inline-flex h-10 items-center gap-1 rounded-full border border-hairline pr-1.5 pl-3 text-body"
										data-testid="chip"
									>
										{v}
										<button
											type="button"
											class="inline-flex size-6 items-center justify-center rounded-full text-muted hover:text-ink"
											aria-label="Remove {v}"
											onclick={() => remove(di, v)}
										>
											<span aria-hidden="true">×</span>
										</button>
									</span>
								{/each}
								<form
									class="inline-flex"
									onsubmit={(e) => {
										e.preventDefault();
										add(di);
									}}
								>
									<input
										class="h-10 w-36 rounded-full border border-dashed border-border-strong px-3 text-body placeholder:text-secondary focus:border-border-focus"
										placeholder="+ Add"
										aria-label="Add to {d.label}"
										bind:value={adding[d.key]}
										data-testid="add-{d.key}"
									/>
								</form>
							</div>
						</div>
					{/each}
				</div>
				{#if crossNote}<p class="mt-4 text-body text-secondary" data-testid="suggestion-note">
						{crossNote}
					</p>{/if}
				{#if error}<p class="mt-3 text-body text-failed-text" role="alert">{error}</p>{/if}
			{:else if error}
				<div class="mt-6 flex items-center gap-3">
					<p class="text-body text-failed-text" role="alert">{error}</p>
					<Button variant="secondary" onclick={() => (suggestionRetry += 1)}>Try again</Button>
				</div>
			{/if}
			{#if organised}
				{@render actions(
					() => void saveAdded(),
					addedCount ? `Add ${addedCount} ${addedCount === 1 ? 'space' : 'spaces'}` : 'Next',
					true,
					busy
				)}
			{:else}
				{@render actions(
					() => void looksRight(),
					'Looks right',
					true,
					busy || !suggestion || suggestion.dimensions.every((d) => d.values.length === 0)
				)}
			{/if}
		{:else if page === 6}
			<h1 bind:this={headingEl} tabindex="-1" class="flex min-h-two-lines items-end setup-heading">
				Invite your team.
			</h1>
			{#if !invitationsSupported}
				{#if isLocalAuth}
					<p
						class="mt-6 rounded-container border border-waiting-border bg-waiting-surface px-4 py-3 text-body text-waiting-text"
						role="status"
						data-testid="setup-invite-unavailable-local"
					>
						This workspace is running in local single-user sign-in mode, so email invitations aren't
						available here. Configure an identity provider (<code>AUTH_PROVIDER=oidc</code>)
						whenever you're ready to invite teammates.
					</p>
				{:else}
					<p
						class="mt-6 rounded-container border border-waiting-border bg-waiting-surface px-4 py-3 text-body text-waiting-text"
						role="status"
						data-testid="setup-invite-unavailable"
					>
						Email invitations are disabled in this auth configuration. Enable
						<code>OAUTH2_TRUST_JWT_EMAIL=true</code> if your proxy verifies email claims, or add
						members with <code>runtara-server members add</code>.
					</p>
				{/if}
				<div class="sticky bottom-0 -mx-6 mt-8 flex items-center gap-2 bg-white px-6 py-4">
					<Button
						size="lg"
						variant="primary"
						disabled={busy}
						onclick={() => go(7)}
						testid="setup-primary"
					>
						Next
					</Button>
					<Button
						size="lg"
						variant="text"
						onclick={() => go(structure === 'clean' ? 4 : 5)}
						testid="setup-back"
					>
						Back
					</Button>
				</div>
			{:else}
				<p class="mt-3 text-intro text-secondary">
					Each one gets a link that works for 7 days, for the email it was sent to.
				</p>
				<div class="mt-8 flex flex-col gap-3 rounded-container border border-hairline p-4">
					<label class="flex flex-col gap-1.5">
						<span class="text-body font-medium">Email addresses</span>
						<textarea
							rows={2}
							class="min-h-16 rounded-container border border-hairline px-3.5 py-2.5 text-comfort focus:border-border-focus"
							placeholder="name@company.com, another@company.com"
							bind:value={inviteEmails}
							data-testid="setup-invite-emails"></textarea>
						<span class="text-support text-muted">
							Separate them with commas, spaces or new lines.
						</span>
					</label>
					<div class="flex flex-wrap items-end gap-3">
						<label class="flex flex-col gap-1.5">
							<span class="text-body font-medium">Role</span>
							<select
								class="h-11 rounded-container border border-hairline bg-white px-2.5 text-comfort"
								bind:value={inviteRole}
								data-testid="setup-invite-role"
							>
								{#each allowedInviteRoles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
							</select>
						</label>
						{#if showWorksIn}
							<label class="flex flex-col gap-1.5">
								<span class="text-body font-medium">Works in</span>
								<select
									class="h-11 rounded-container border border-hairline bg-white px-2.5 text-comfort"
									bind:value={inviteSpaceId}
									data-testid="setup-invite-space"
								>
									<option value="">The whole company</option>
									{#each availableSpaces as s (s.id)}
										<option value={s.id}>{spaceTree().fullPath(s.id)}</option>
									{/each}
								</select>
							</label>
						{/if}
						<!-- As tall as the selects beside it; the full width on a phone. -->
						<Button
							size="lg"
							class="max-sm:w-full"
							variant="secondary"
							disabled={parsedEmails.length === 0 || busy}
							onclick={() => void addInvites()}
							testid="setup-invite-add"
						>
							{parsedEmails.length > 1 ? `Add ${parsedEmails.length}` : 'Add'}
						</Button>
					</div>
					<p class="text-body text-muted" data-testid="setup-invite-role-help">
						{INVITE_ROLES.find((r) => r.id === inviteRole)?.help}
					</p>
					{#if inviteErrors.length > 0}
						<div class="flex flex-col gap-1 text-body text-failed-text" role="alert">
							{#each inviteErrors as msg (msg)}
								<p>{msg}</p>
							{/each}
						</div>
					{/if}
					{#if error}<p class="text-body text-failed-text" role="alert">{error}</p>{/if}
				</div>

				{#if invitations.length > 0}
					<div class="mt-6" data-testid="ready-to-send">
						<h2 class="text-support font-semibold tracking-eyebrow text-muted uppercase">
							INVITATIONS · {invitations.length}
						</h2>
						<ul class="mt-2 rounded-container border border-hairline">
							{#each invitations as inv (inv.id)}
								<li
									class="flex items-center gap-3 border-t border-row px-3.5 py-2.5 text-body first:border-t-0"
									data-testid="setup-invite-row"
								>
									<span
										class="inline-flex size-9 shrink-0 items-center justify-center rounded-full bg-row-2 text-support font-semibold text-secondary"
										aria-hidden="true"
									>
										{inviteInitials(null, inv.email)}
									</span>
									<span class="flex min-w-0 flex-1 flex-col">
										<span class="truncate font-medium" title={inv.email}>{inv.email}</span>
										<span class="text-support text-muted" data-testid="setup-invite-status">
											{structure === 'clean'
												? roleName(inv.role)
												: `${roleName(inv.role)} · ${inviteSpaceLabel(inv.spaceId ?? null)}`}
											· {inv.link ? (inv.emailed ? 'Emailed' : 'Not emailed') : 'Waiting'}
										</span>
									</span>
									{#if inv.link}<Button
											size="lg"
											variant="text"
											onclick={() => void copyInvite(inv)}
											testid="setup-copy-link"
										>
											{copiedInvite === inv.id ? 'Copied' : 'Copy link'}
										</Button>{:else}<Button
											size="lg"
											variant="text"
											disabled={busy}
											onclick={() => void newInviteLink(inv)}
											testid="setup-new-link"
										>
											New link
										</Button>{/if}
									<button
										type="button"
										class="inline-flex size-6 items-center justify-center rounded-full text-muted hover:text-ink"
										aria-label="Withdraw the invitation to {inv.email}"
										onclick={() => void removeInvite(inv)}
									>
										<span aria-hidden="true">×</span>
									</button>
								</li>
							{/each}
						</ul>
						{#if unsent}<p
								class="mt-3 rounded-control border border-waiting-border bg-waiting-surface px-3 py-2 text-body text-waiting-text"
								role="status"
								data-testid="setup-unsent"
							>
								{unsent === 1 ? 'This invitation was' : `${unsent} invitations were`} not emailed: email
								isn't set up for this workspace. Copy {unsent === 1 ? 'the link' : 'each link'} now and
								send it yourself; it isn't shown again. You can make a new one from Your team.
							</p>{/if}
					</div>
				{/if}

				<p class="mt-4 text-body text-muted" data-testid="setup-invite-note">
					{#if structure === 'clean'}
						Everyone sees the whole company.
					{:else}
						Everyone sees the whole company; Works in is where they start, and whose questions reach
						them first.
					{/if}
				</p>

				<div class="sticky bottom-0 -mx-6 mt-8 flex items-center gap-2 bg-white px-6 py-4">
					<Button
						size="lg"
						variant="primary"
						disabled={invitations.length === 0 || busy}
						onclick={() => go(7)}
						testid="setup-primary"
					>
						{invitations.length === 0 ? 'Add someone first' : 'Next'}
					</Button>
					<Button
						size="lg"
						variant="text"
						onclick={() => void later6()}
						disabled={busy}
						testid="setup-later"
					>
						Later
					</Button>
					<Button
						size="lg"
						variant="text"
						onclick={() => go(structure === 'clean' ? 4 : 5)}
						testid="setup-back"
					>
						Back
					</Button>
				</div>
			{/if}
		{:else}
			<h1 bind:this={headingEl} tabindex="-1" class="flex min-h-two-lines items-end setup-heading">
				Connect your AI tools.
			</h1>
			<p class="mt-3 text-intro text-secondary">
				Optional. Connect an AI assistant to build, run and check workflows by asking in plain
				language.
			</p>
			<div
				class="mt-8 grid grid-cols-1 gap-2 sm:grid-cols-2"
				role="radiogroup"
				aria-label="AI tool"
			>
				{#each TOOLS as t, i (t.key)}
					<Tile
						bind:buttonEl={toolButtons[i]}
						icon={t.icon}
						name={t.name}
						line={t.maker}
						row
						selectable
						radio
						selected={pickedTool === t.key}
						tabindex={i === activeToolIndex ? 0 : -1}
						onclick={() => void chooseTool(t.key)}
						onkeydown={(e: KeyboardEvent) => onToolKeyDown(e, i)}
						testid="tool-{t.key}"
					/>
				{/each}
			</div>
			{#if tool && tool.tool}
				<div class="mt-8 rounded-container border border-hairline p-4" data-testid="connect-how">
					<p class="text-body text-secondary">{connectHow(tool.tool)}</p>
					<div class="mt-3 flex items-center gap-2">
						<code
							class="flex-1 truncate rounded-control bg-tint px-3 py-2 mono"
							data-testid="mcp-address"
						>
							{tool.mcpAddress}
						</code>
						<Button size="lg" onclick={() => copy(tool!.mcpAddress)}>
							{copied ? 'Copied' : 'Copy'}
						</Button>
					</div>
					<p class="mt-3 text-body text-muted">
						It asks you to sign in to Runtara once. Your AI tool never sees your app keys.
					</p>
					{#if isLocalMcpAddress}
						<p
							class="mt-3 rounded-control border border-waiting-border bg-waiting-surface px-3 py-2 text-body text-waiting-text"
							role="note"
							data-testid="mcp-local-notice"
						>
							This address points to a local server ({tool.mcpAddress}). Cloud assistants like
							Claude, ChatGPT, or Gemini need a public HTTPS address (or a tunnel) to reach it;
							desktop clients running on this machine can connect directly.
						</p>
					{/if}
				</div>
			{/if}
			{#if error}<p class="mt-3 text-body text-failed-text" role="alert">{error}</p>{/if}
			<!-- Finishing never waits for the tool; whether it has called yet rides in the action bar. -->
			<div
				class="sticky bottom-0 -mx-6 mt-8 flex flex-wrap items-center gap-x-2 gap-y-3 border-t border-row bg-white px-6 py-4"
			>
				{#if tool?.tool}
					<p
						class="flex w-full items-center gap-2 text-body sm:w-auto sm:flex-1"
						role="status"
						data-testid="tool-status"
					>
						{#if tool.status === 'connected'}
							<span class="size-1.75 shrink-0 rounded-full bg-ok" aria-hidden="true"></span>
							<span class="text-ok-text">{toolName(tool.tool)} is connected.</span>
						{:else}
							<span class="size-1.75 shrink-0 rounded-full bg-waiting" aria-hidden="true"></span>
							<span class="text-waiting-text">Waiting for {toolName(tool.tool)}…</span>
						{/if}
					</p>
				{/if}
				<Button size="lg" variant="primary" onclick={finish} disabled={busy} testid="setup-primary">
					{back ? 'Done' : 'Finish setup'}
				</Button>
				{#if !back}
					<Button size="lg" variant="text" onclick={() => go(6)} testid="setup-back">Back</Button>
				{:else}
					<Button size="lg" variant="text" href={back}>Back</Button>
				{/if}
			</div>
		{/if}
	</main>
</div>

{#snippet actions(
	primary: (() => void) | null,
	label: string,
	withBack: boolean,
	disabled: boolean
)}
	<div class="sticky bottom-0 -mx-6 mt-8 flex items-center gap-2 bg-white px-6 py-4">
		{#if primary}
			<Button size="lg" variant="primary" onclick={primary} {disabled} testid="setup-primary">
				{label}
			</Button>
		{/if}
		{#if withBack}
			<Button
				size="lg"
				variant="text"
				onclick={() => go((page - 1) as SetupPage)}
				testid="setup-back"
			>
				Back
			</Button>
		{/if}
	</div>
{/snippet}
