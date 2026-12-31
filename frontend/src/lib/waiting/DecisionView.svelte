<script lang="ts">
	import { untrack } from 'svelte';
	import { apiBase, core } from '#lib/api/client.js';
	import { can } from '#lib/app/session.svelte.js';
	import type { BlobPreviewUrlResponse, BlobRef, Decision } from '#lib/api/types.js';
	import { personName } from '#lib/app/people.svelte.js';
	import { answerWords, closedWords, factParts } from '#lib/domain/decision-words.js';
	import { ago } from '#lib/domain/format.js';
	import {
		buildFormPayload,
		deadlineLine,
		initialFormValues,
		validateFormValues,
		whenWords
	} from '#lib/domain/decisions.js';
	import BlobPreviewList from '#lib/blobs/BlobPreviewList.svelte';
	import {
		collectBlobRefs,
		formatBytes,
		isActiveMimeType,
		isInlinePreviewableMime,
		isSafeHttpPreviewUrl,
		resolvePreviewUrl,
		tryParseBlobRefString
	} from '#lib/domain/blob-ref.js';
	import Button from '#lib/ui/Button.svelte';
	import DecisionForm from './DecisionForm.svelte';

	let {
		decision,
		spaceHref = null,
		timeZone,
		preview = false,
		sending = false,
		error = null,
		onsubmit,
		onsidepreviewchange
	}: {
		decision: Decision;
		spaceHref?: string | null;
		timeZone?: string;
		preview?: boolean;
		sending?: boolean;
		error?: string | null;
		onsubmit?: (payload: Record<string, unknown>, note: string) => void | Promise<void>;
		onsidepreviewchange?: (active: boolean) => void;
	} = $props();

	let choice = $state<number | null>(null);
	let formValues = $state<Record<string, unknown>>({});
	let note = $state('');
	let showFormErrors = $state(false);
	let optionButtons = $state<(HTMLButtonElement | undefined)[]>([]);
	let selectedPreviewBlobId = $state<string | null>(null);
	let sidePreviewPreferred = $state(true);
	let wideViewport = $state(
		typeof window !== 'undefined' && typeof window.matchMedia === 'function'
			? window.matchMedia('(min-width: 1280px)').matches
			: false
	);

	$effect(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const mql = window.matchMedia('(min-width: 1280px)');
		wideViewport = mql.matches;
		const onChange = (e: MediaQueryListEvent) => {
			wideViewport = e.matches;
		};
		mql.addEventListener('change', onChange);
		return () => mql.removeEventListener('change', onChange);
	});

	let lastId: string | null = null;
	let lastKind: 'choice' | 'form' | null = null;
	let lastDefault: unknown = undefined;
	let lastSchemaSig: string | null = null;

	$effect.pre(() => {
		const ans = decision.answer;
		const schemaSig = ans.kind === 'form' ? JSON.stringify(ans.schema) : null;
		if (lastId !== decision.id) {
			lastId = decision.id;
			lastKind = ans.kind;
			lastDefault = ans.kind === 'choice' ? ans.default : undefined;
			lastSchemaSig = schemaSig;
			if (ans.kind === 'choice') {
				const def = ans.default;
				const idx =
					def !== null && def !== undefined ? ans.options.findIndex((o) => o.value === def) : -1;
				choice = idx !== -1 ? idx : null;
				formValues = {};
			} else {
				choice = null;
				formValues = initialFormValues(ans.schema);
			}
			note = '';
			showFormErrors = false;
			selectedPreviewBlobId = null;
			sidePreviewPreferred = true;
			return;
		}
		if (!preview) return;
		if (ans.kind === 'choice') {
			const defaultChanged = lastKind !== 'choice' || lastDefault !== ans.default;
			lastKind = 'choice';
			lastDefault = ans.default;
			lastSchemaSig = null;
			if (defaultChanged) {
				const def = ans.default;
				const idx =
					def !== null && def !== undefined ? ans.options.findIndex((o) => o.value === def) : -1;
				choice = idx !== -1 ? idx : null;
			} else {
				const currentChoice = untrack(() => choice);
				if (currentChoice !== null && currentChoice >= ans.options.length) {
					choice = null;
				}
			}
			formValues = {};
		} else {
			const schemaChanged = lastKind !== 'form' || lastSchemaSig !== schemaSig;
			lastKind = 'form';
			lastDefault = undefined;
			lastSchemaSig = schemaSig;
			if (schemaChanged) {
				choice = null;
				formValues = initialFormValues(ans.schema);
				showFormErrors = false;
			}
		}
	});

	const options = $derived(decision.answer.kind === 'choice' ? decision.answer.options : []);
	const picked = $derived(choice === null ? null : (options[choice] ?? null));
	const formErrors = $derived(
		decision.answer.kind === 'form' ? validateFormValues(decision.answer.schema, formValues) : {}
	);
	const payload = $derived.by((): Record<string, unknown> | null => {
		if (decision.answer.kind === 'choice') {
			return picked ? { [decision.answer.field]: picked.value } : null;
		}
		return buildFormPayload(decision.answer.schema, formValues);
	});
	// A deadline says its zone: "Friday 13:58 UTC".
	const deadline = $derived(
		deadlineLine(decision, (iso) => `${whenWords(iso, timeZone)}${timeZone ? ` ${timeZone}` : ''}`)
	);
	const mayAnswer = $derived(preview || can('workflow:execute'));
	const activeChoiceIndex = $derived(choice ?? 0);
	const factBlobs = $derived(collectBlobRefs(decision.facts.map((f) => f.value)));
	const previewableBlobs = $derived(
		factBlobs.filter(
			(b) => !isActiveMimeType(b.contentType) && isInlinePreviewableMime(b.contentType)
		)
	);
	const canSidePreview = $derived(!preview && wideViewport && previewableBlobs.length > 0);
	const showSidePreview = $derived(canSidePreview && sidePreviewPreferred);
	const activePreviewBlob = $derived(
		previewableBlobs.find((b) => b.$runtaraBlob === selectedPreviewBlobId) ??
			previewableBlobs[0] ??
			null
	);

	$effect(() => {
		onsidepreviewchange?.(showSidePreview);
	});

	interface ResolvedSidePreview {
		blob: BlobRef;
		info: BlobPreviewUrlResponse;
		url: string;
		inlineOk: boolean;
	}

	function previewOrigin(): string | null {
		if (typeof window !== 'undefined' && window.__RUNTARA_CONFIG__?.blobPreviewOrigin) {
			return window.__RUNTARA_CONFIG__.blobPreviewOrigin;
		}
		return (import.meta.env.VITE_BLOB_PREVIEW_ORIGIN as string | undefined) ?? null;
	}

	let sidePreviewState = $state<{
		blobId: string;
		loading: boolean;
		resolved: ResolvedSidePreview | null;
		error: string | null;
	}>({ blobId: '', loading: false, resolved: null, error: null });
	let previewSeq = 0;

	$effect(() => {
		const active = showSidePreview;
		const blob = activePreviewBlob;
		if (!active || !blob) {
			previewSeq++;
			sidePreviewState = { blobId: '', loading: false, resolved: null, error: null };
			return;
		}
		const seq = ++previewSeq;
		sidePreviewState = { blobId: blob.$runtaraBlob, loading: true, resolved: null, error: null };
		void core
			.getBlobPreviewUrl(blob.$runtaraBlob)
			.then((info) => {
				if (seq !== previewSeq) return;
				const url = resolvePreviewUrl(info.url, apiBase(), previewOrigin());
				if (!isSafeHttpPreviewUrl(url)) {
					sidePreviewState = {
						blobId: blob.$runtaraBlob,
						loading: false,
						resolved: null,
						error: 'Refused unsafe preview URL scheme.'
					};
					return;
				}
				const inlineOk = !info.activeMime && isInlinePreviewableMime(info.contentType);
				if (!inlineOk) {
					sidePreviewState = {
						blobId: blob.$runtaraBlob,
						loading: false,
						resolved: null,
						error: 'This file type cannot be previewed inline.'
					};
					return;
				}
				sidePreviewState = {
					blobId: blob.$runtaraBlob,
					loading: false,
					resolved: { blob, info, url, inlineOk },
					error: null
				};
			})
			.catch(() => {
				if (seq !== previewSeq) return;
				sidePreviewState = {
					blobId: blob.$runtaraBlob,
					loading: false,
					resolved: null,
					error: 'Could not load document preview.'
				};
			});
	});

	function selectSideBlob(blob: BlobRef) {
		selectedPreviewBlobId = blob.$runtaraBlob;
		sidePreviewPreferred = true;
	}

	function onOptionKeyDown(e: KeyboardEvent, index: number) {
		if (!options.length) return;
		let next: number | null = null;
		if (e.key === 'ArrowRight' || e.key === 'ArrowDown') next = (index + 1) % options.length;
		else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp')
			next = (index - 1 + options.length) % options.length;
		else if (e.key === 'Home') next = 0;
		else if (e.key === 'End') next = options.length - 1;
		if (next === null) return;
		e.preventDefault();
		choice = next;
		optionButtons[next]?.focus();
	}

	function handleSubmit() {
		if (preview) return;
		if (decision.answer.kind === 'form') {
			showFormErrors = true;
		}
		if (!payload || sending) {
			if (decision.answer.kind === 'form') {
				queueMicrotask(() => {
					document
						.querySelector<HTMLElement>('[data-testid="decision-form"] [aria-invalid="true"]')
						?.focus();
				});
			}
			return;
		}
		void onsubmit?.(payload, note);
	}
</script>

<div
	class={showSidePreview ? 'grid grid-cols-1 gap-6 xl:grid-cols-2' : ''}
	data-testid={showSidePreview ? 'decision-split' : undefined}
>
	<div class="min-w-0">
		<div class="flex flex-wrap items-center justify-between gap-2 text-support text-muted">
			<div class="min-w-0">
				{#if decision.spacePath}{#if !preview && spaceHref}<a
							class="hover:text-ink"
							href={spaceHref}
						>
							{decision.spacePath}
						</a>{:else}{decision.spacePath}{/if}
					·
				{/if}{#if !preview}<a class="link" href="/workflows/{decision.workflowId}">
						{decision.workflowName}
					</a>{:else}{decision.workflowName}{/if}
				·
				{#if !preview}<a class="mono link" href="/runs/{decision.runId}">
						{decision.runId}
					</a>{:else}<span class="mono">
						{decision.runId}
					</span>{/if}
			</div>
			{#if canSidePreview}
				<button
					type="button"
					class="shrink-0 text-meta font-medium text-link hover:text-link-hover"
					onclick={() => (sidePreviewPreferred = !sidePreviewPreferred)}
					data-testid="toggle-side-preview"
				>
					{showSidePreview ? 'Hide document' : 'Show document side by side'}
				</button>
			{/if}
		</div>
		<h2 class="mt-2 page-heading" data-testid="decision-question">{decision.question}</h2>
		{#if decision.runLabel}<p class="mt-1 text-secondary" data-testid="decision-label">
				About {decision.runLabel}
			</p>{/if}
		{#if decision.why}<p class="mt-3 text-secondary">{decision.why}</p>{/if}
		{#if decision.assignee?.kind === 'team'}<p class="mt-1 text-support text-muted">
				Waiting on {decision.assignee.teamName}
			</p>{/if}
		{#if decision.warning}
			<p
				class="mt-4 rounded-control border border-waiting-border bg-waiting-surface px-3 py-2 text-support text-waiting-text"
				data-testid="decision-warning"
			>
				{decision.warning}
			</p>
		{/if}
		{#if decision.facts.length}
			<h3 class="mt-6 text-micro font-semibold tracking-eyebrow text-muted">FACTS</h3>
			<dl class="mt-2 grid grid-cols-kv-sm gap-x-4 gap-y-1.5 text-support sm:grid-cols-kv-md">
				{#each decision.facts as f, i (i)}
					{@const blobFact = tryParseBlobRefString(f.value)}
					<dt class="text-muted">{f.label}</dt>
					<dd class="min-w-0 break-words">
						{#if blobFact}
							<span class="font-medium">{blobFact.filename || blobFact.$runtaraBlob}</span>
							<span class="mono text-meta text-muted">
								({blobFact.contentType} · {formatBytes(blobFact.sizeBytes)})
							</span>
						{:else}
							{#each factParts(f.value) as part, j (j)}{#if part.href}<a
										class="link"
										href={part.href}
										target="_blank"
										rel="noopener noreferrer"
									>
										{part.text}
									</a>{:else}{part.text}{/if}{/each}
						{/if}
					</dd>
				{/each}
			</dl>
			<BlobPreviewList
				blobs={factBlobs}
				heading="ATTACHMENTS"
				selectedBlobId={showSidePreview ? (activePreviewBlob?.$runtaraBlob ?? null) : null}
				onselectpreview={canSidePreview ? selectSideBlob : null}
			/>
		{/if}

		{#if error}
			<p class="mt-6 text-support text-failed-text" role="alert" data-testid="decision-error">
				{error}
			</p>
		{/if}

		{#if decision.status === 'answered' && decision.answered}
			{@const said = answerWords(decision.answered)}
			<div
				class="mt-6 rounded-container border border-ok-border bg-ok-surface p-4"
				role="status"
				data-testid="answered"
			>
				<p class="text-ok-text">
					<strong class="font-semibold" data-testid="answered-label">{said.label}.</strong> The run carried
					on from where it was waiting.
				</p>
				{#if said.note}<p class="mt-1.5 text-support text-ink" data-testid="answered-note">
						“{said.note}”
					</p>{/if}
				<p class="mt-1.5 text-meta text-secondary" data-testid="answered-by">
					{personName(decision.answered.by) ?? 'Someone'} · {ago(decision.answered.at)}
				</p>
				{#if !preview}
					<div class="mt-3"><Button href="/runs/{decision.runId}">Open the run</Button></div>
				{/if}
			</div>
		{:else if decision.status === 'closed'}
			<div
				class="mt-6 rounded-container border border-hairline bg-tint p-4"
				role="status"
				data-testid="closed"
			>
				<p class="text-ink">
					<strong class="font-semibold">Closed.</strong>
					<span data-testid="closed-reason">{closedWords(decision.closureReason)}</span>
				</p>
				{#if !preview}
					<div class="mt-3"><Button href="/runs/{decision.runId}">Open the run</Button></div>
				{/if}
			</div>
		{:else if !mayAnswer}
			<p class="mt-8 text-support text-secondary" data-testid="read-only">
				You can see this question but not answer it.
			</p>
			{#each deadline as line (line)}<p class="mt-3 text-support text-muted">{line}</p>{/each}
		{:else}
			<h3 class="mt-6 text-micro font-semibold tracking-eyebrow text-muted">
				{options.some((o) => o.effect) ? 'WHAT HAPPENS NEXT' : 'YOUR ANSWER'}
			</h3>
			{#if decision.answer.kind === 'choice'}
				<div
					class="mt-2 grid grid-cols-1 gap-2.5 sm:grid-cols-dynamic"
					style:--cols={Math.min(3, Math.max(1, options.length))}
					role="radiogroup"
					aria-label="Answers"
				>
					{#each options as o, i (i)}
						{@const isDefault =
							decision.answer.default !== null && o.value === decision.answer.default}
						<button
							bind:this={optionButtons[i]}
							type="button"
							role="radio"
							aria-checked={choice === i}
							tabindex={i === activeChoiceIndex ? 0 : -1}
							class="flex flex-col items-start justify-start rounded-container p-4 text-left {isDefault
								? 'border-2'
								: 'border'} {choice === i
								? 'border-ink bg-tint'
								: 'border-hairline hover:border-border-strong'}"
							onclick={() => (choice = i)}
							onkeydown={(e) => onOptionKeyDown(e, i)}
							data-testid="option"
						>
							<span class="block font-semibold">{o.label}</span>
							{#if o.effect}<span class="mt-1 block text-support text-secondary">
									{o.effect}
								</span>{/if}
						</button>
					{/each}
				</div>
			{:else}
				<DecisionForm
					schema={decision.answer.schema}
					bind:values={formValues}
					errors={formErrors}
					showErrors={showFormErrors}
					disabled={sending}
				/>
			{/if}
			<label class="mt-5 flex flex-col gap-1.5">
				<span class="text-support font-medium">
					Note <span class="font-normal text-muted">(optional, kept with the run)</span>
				</span>
				<textarea
					maxlength={2000}
					disabled={sending}
					class="min-h-16 rounded-control border border-hairline px-3 py-2 text-support"
					bind:value={note}></textarea>
			</label>
			{#each deadline as line (line)}<p class="mt-3 text-support text-muted" data-testid="deadline">
					{line}
				</p>{/each}
			<div class="mt-5">
				<Button
					variant="primary"
					onclick={handleSubmit}
					disabled={sending || (decision.answer.kind === 'choice' && !payload)}
					testid="send-answer"
				>
					{decision.answer.kind === 'form'
						? 'Send the answer'
						: (picked?.label ?? 'Pick an answer')}
				</Button>
			</div>
		{/if}
	</div>

	{#if showSidePreview && activePreviewBlob}
		<aside
			class="min-w-0 xl:sticky xl:top-6 xl:self-start"
			aria-label="Document preview"
			data-testid="hitl-side-preview"
		>
			<div class="overflow-hidden rounded-container border border-hairline bg-white">
				<div
					class="flex flex-wrap items-center justify-between gap-2 border-b border-hairline bg-tint px-4 py-2.5 text-meta"
				>
					<div class="flex min-w-0 flex-1 items-center gap-2">
						{#if previewableBlobs.length > 1}
							<select
								aria-label="Select attachment to preview"
								value={activePreviewBlob.$runtaraBlob}
								onchange={(e) => (selectedPreviewBlobId = e.currentTarget.value)}
								class="h-7 max-w-full min-w-0 truncate rounded-control border border-hairline bg-white px-2 mono text-meta font-medium text-ink"
								data-testid="hitl-preview-switcher"
							>
								{#each previewableBlobs as b, idx (b.$runtaraBlob)}
									<option value={b.$runtaraBlob}>
										{b.filename || `Attachment ${idx + 1}`}
									</option>
								{/each}
							</select>
						{:else}
							<span class="truncate mono font-medium text-ink">
								{activePreviewBlob.filename || activePreviewBlob.$runtaraBlob}
							</span>
						{/if}
					</div>
					<div class="flex shrink-0 items-center gap-3">
						<span class="text-muted tabular-nums">
							{formatBytes(activePreviewBlob.sizeBytes)}
						</span>
						{#if sidePreviewState.resolved}
							<a
								class="link"
								href={sidePreviewState.resolved.url}
								target="_blank"
								rel="noopener noreferrer"
								data-testid="hitl-side-preview-open-tab"
							>
								Open tab
							</a>
						{/if}
						<button
							type="button"
							class="text-secondary hover:text-ink"
							onclick={() => (sidePreviewPreferred = false)}
							data-testid="hide-side-preview"
						>
							Hide
						</button>
					</div>
				</div>

				{#if sidePreviewState.loading}
					<div
						class="flex h-140 items-center justify-center bg-tint/40 text-support text-muted"
						data-testid="hitl-side-preview-loading"
					>
						Loading document preview…
					</div>
				{:else if sidePreviewState.error}
					<div class="p-4" role="alert" data-testid="hitl-side-preview-error">
						<p class="text-support text-failed-text">{sidePreviewState.error}</p>
					</div>
				{:else if sidePreviewState.resolved}
					<div class="bg-tint/40 p-3">
						<!-- Sandboxed iframe on RUNTARA_BLOB_PREVIEW_ORIGIN (never inline HTML or data: URI) -->
						<iframe
							title={activePreviewBlob.filename || activePreviewBlob.$runtaraBlob}
							src={sidePreviewState.resolved.url}
							sandbox=""
							referrerpolicy="no-referrer"
							class="h-155 w-full rounded-control border border-hairline bg-white"
							data-testid="hitl-side-preview-iframe"
						></iframe>
					</div>
				{/if}
			</div>
		</aside>
	{/if}
</div>
